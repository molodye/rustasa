//! Single-user account system for the WebUI.
//!
//! - Credentials live in `/var/lib/rustasa/auth.json` (username + argon2id PHC hash).
//!   Never a plaintext password. Survives container rebuilds via the data volume.
//! - Sessions are an in-memory token map (random 32-byte tokens, HttpOnly cookie,
//!   7-day sliding expiry). Zero session data on disk.
//! - Brute-force guard: per-IP failure counter, 5 misses = 5-minute lockout.
//! - The `rustasa reset-password` CLI runs as a SEPARATE process, so it cannot
//!   touch this server's memory. Instead the server watches auth.json's mtime:
//!   the first request that sees the file changed drops EVERY session, which is
//!   exactly the "old password and old sessions all die on reset" behavior we want.
use argon2::{
    password_hash::{rand_core::OsRng, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use axum::{
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, Write};

pub const AUTH_FILE: &str = "/var/lib/rustasa/auth.json";
const COOKIE_NAME: &str = "rustasa_session";
const SESSION_TTL_SECS: u64 = 7 * 24 * 3600;
const MAX_FAILS: u32 = 5;
const LOCKOUT_SECS: u64 = 300;

/// Stored credentials (auth.json). `hash` is an argon2id PHC string, salt embedded.
#[derive(Serialize, Deserialize, Clone)]
pub struct Credentials {
    pub username: String,
    pub hash: String,
}

/// Fresh read from disk every call: the CLI reset writes this file out-of-band,
/// so a cached copy would keep the dead password alive until restart.
pub fn load_credentials() -> Option<Credentials> {
    let s = std::fs::read_to_string(AUTH_FILE).ok()?;
    serde_json::from_str(&s).ok()
}

fn auth_mtime() -> Option<i64> {
    let md = std::fs::metadata(AUTH_FILE).ok()?;
    let t = md.modified().ok()?;
    t.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs() as i64)
}

fn save_credentials(c: &Credentials) -> Result<(), String> {
    if let Some(dir) = std::path::Path::new(AUTH_FILE).parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let json = serde_json::to_string_pretty(c).map_err(|e| e.to_string())?;
    // atomic tmp+rename: a power cut mid-write must never leave a torn auth.json
    // (a truncated file would previously read as "not initialized" and let
    // anyone re-take the account)
    let tmp = format!("{}.tmp", AUTH_FILE);
    std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, AUTH_FILE).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

/// Non-hashed password hook for sibling services: called with the PLAINTEXT
/// password right after a successful save (only place that ever sees it).
///   1. WebDAV htpasswd sync (dav.htpasswd ← admin password)
///   2. SMB password sync (nas ← admin password) — one password for the whole
///      box, Synology-style. Errors are logged, never fatal: the primary
///      credential write already succeeded.
pub fn sync_sibling_secrets(plain_password: &str) {
    crate::service::shares::ensure_dav_auth(plain_password);
    if let Err(e) = crate::service::shares::smbpasswd_set(plain_password) {
        tracing::warn!("SMB 密码同步失败（WebUI 密码不受影响）: {}", e);
    }
}

/// Create the initial account (setup flow). Fails if one already exists.
/// A lock directory (mkdir is atomic on all filesystems) serializes concurrent
/// inits so a race can't produce two "first" accounts.
pub fn init_credentials(username: &str, password: &str) -> Result<(), String> {
    // Parent dir must exist BEFORE the lock mkdir: on a fresh container/volume
    // /var/lib/rustasa does not exist yet, create_dir failed with ENOENT, and
    // that used to surface as the misleading "已有初始化正在进行" while auth.json
    // was never written (refresh kept showing the setup page forever).
    if let Some(dir) = std::path::Path::new(AUTH_FILE).parent() {
        std::fs::create_dir_all(dir).map_err(|e| {
            let msg = format!("创建数据目录失败: {}", e);
            tracing::warn!("auth_init: {}", &msg);
            msg
        })?;
    }
    let lock = format!("{}.init-lock", AUTH_FILE);
    if let Err(e) = std::fs::create_dir(&lock) {
        if e.kind() != std::io::ErrorKind::AlreadyExists {
            tracing::warn!("auth_init: lock mkdir failed: {}", e);
            return Err(format!("初始化失败: {}", e));
        }
        // Lock already present: either a live init, or a stale one left behind
        // by a crash/kill between create and remove (that would block setup
        // forever). Steal it only when clearly old — argon2 hashing takes
        // seconds, so a lock younger than 120s means a real concurrent init.
        let age = std::fs::metadata(&lock)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if age < 120 {
            tracing::warn!("auth_init: concurrent init detected (lock age {}s)", age);
            return Err("已有初始化正在进行，请刷新页面".into());
        }
        let _ = std::fs::remove_dir(&lock);
        std::fs::create_dir(&lock).map_err(|e| format!("初始化失败: {}", e))?;
    }
    let result = (|| {
        if load_credentials().is_some() {
            return Err("账号已存在。忘记密码请在宿主机执行: docker exec -it rustasa rustasa reset-password".into());
        }
        let cred = Credentials {
            username: sanitize_username(username)?,
            hash: hash_password(password)?,
        };
        let r = save_credentials(&cred);
        if r.is_ok() {
            // first init: seed the WebDAV credential too
            sync_sibling_secrets(password);
        }
        r
    })();
    let _ = std::fs::remove_dir(&lock);
    if let Err(ref e) = result {
        tracing::warn!("auth_init: credentials write failed: {}", e);
    }
    result
}

fn sanitize_username(u: &str) -> Result<String, String> {
    let u = u.trim();
    if u.len() < 2 || u.len() > 32 {
        return Err("用户名长度需在 2-32 字符".into());
    }
    if !u
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
    {
        return Err("用户名仅支持字母/数字/._-".into());
    }
    Ok(u.to_string())
}

pub fn validate_password(p: &str) -> Result<(), String> {
    if p.len() < 6 || p.len() > 128 {
        return Err("密码长度需在 6-128 字符".into());
    }
    Ok(())
}

pub fn hash_password(p: &str) -> Result<String, String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(p.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| e.to_string())
}

fn verify_password(p: &str, phc: &str) -> bool {
    match argon2::password_hash::PasswordHash::new(phc) {
        Ok(parsed) => Argon2::default().verify_password(p.as_bytes(), &parsed).is_ok(),
        Err(_) => false,
    }
}

// ============ sessions (memory only) ============

struct Sessions {
    /// (token, username, last_seen unix secs) — single user, tiny count; Vec keeps
    /// the static initializer const-safe (HashMap::new is not const on all toolchains)
    tokens: Vec<(String, String, u64)>,
}

static SESSIONS: std::sync::Mutex<Sessions> = std::sync::Mutex::new(Sessions { tokens: Vec::new() });

/// mtime of auth.json when we last looked. When it drifts (CLI reset wrote a
/// new file behind our back) every session is dropped on the next request.
static AUTH_SEEN: std::sync::Mutex<Option<i64>> = std::sync::Mutex::new(None);

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn session_create(user: &str) -> String {
    let mut buf = [0u8; 32];
    // getrandom failure = would-be all-zero token = session fixation risk.
    // Propagate: panic-free abort of login (500) beats a guessable token.
    getrandom::getrandom(&mut buf).expect("kernel CSPRNG unavailable (getrandom failed)");
    let token: String = buf.iter().map(|b| format!("{:02x}", b)).collect();
    let mut s = SESSIONS.lock().unwrap();
    s.tokens.push((token.clone(), user.to_string(), now()));
    token
}

/// Periodic cleanup + sliding-expiry touch. Returns (username, cookie_age_secs)
/// so the middleware can re-issue the cookie while sliding the window — the
/// browser Max-Age must advance with activity or "7 天滑动" is a lie (fixed
/// cookie would die on day 7 even for daily users).
fn session_touch(token: &str) -> Option<(String, u64)> {
    let mut s = SESSIONS.lock().unwrap();
    let t = now();
    s.tokens.retain(|(_, _, seen)| t.saturating_sub(*seen) <= SESSION_TTL_SECS);
    let e = s.tokens.iter_mut().find(|(tk, _, _)| tk == token)?;
    if t.saturating_sub(e.2) > SESSION_TTL_SECS {
        return None;
    }
    let age = t.saturating_sub(e.2);
    e.2 = t;
    Some((e.1.clone(), age))
}

fn session_drop_all() {
    SESSIONS.lock().unwrap().tokens.clear();
}

/// Did auth.json change on disk since we last saw it? (external CLI reset)
fn credentials_rotated() -> bool {
    let m = auth_mtime();
    let mut seen = AUTH_SEEN.lock().unwrap();
    match (*seen, m) {
        (None, cur) => {
            *seen = cur;
            false // baseline: first observation after boot, nothing to compare yet
        }
        (Some(old), Some(cur)) if cur != old => {
            *seen = Some(cur);
            true
        }
        (Some(_old), None) => {
            // file removed (e.g. user wiped the volume) — treat as rotation
            *seen = None;
            true
        }
        _ => false,
    }
}

fn token_from_headers(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in raw.split(';') {
        let p = part.trim();
        // exact "name=value" only: strip_prefix alone would match
        // "rustasa_session_extra=…" and the early `?` then swallowed the
        // real cookie that followed (login-loop bug)
        if let Some(v) = p.strip_prefix(&format!("{}=", COOKIE_NAME)[..]) {
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

// ============ brute-force guard ============

// ip -> (count, locked_until). Vec (not HashMap): HashMap::new is not const,
// so a static initializer would fail to compile; single-user LAN = few entries.
// Counting uses a fixed 10-minute window: entries live as long as the window,
// so repeated failures ACCUMULATE across logins (the old code wiped them each
// check, making the lockout unreachable).
const FAIL_WINDOW_SECS: u64 = 600;

static FAILS: std::sync::Mutex<Vec<(String, u32, u64, u64)>> =
    std::sync::Mutex::new(Vec::new()); // ip -> (count, window_start, locked_until)

fn ip_locked(ip: &str) -> bool {
    let mut g = FAILS.lock().unwrap();
    let t = now();
    // tuple = (ip, count:u32, window_start:u64, locked_until:u64)
    g.retain(|(_, _count, wstart, locked_until)| {
        *locked_until > t || t.saturating_sub(*wstart) < FAIL_WINDOW_SECS
    });
    g.iter()
        .find(|(k, _, _, _)| k == ip)
        .map(|(_, _, _, locked_until)| *locked_until > t)
        .unwrap_or(false)
}

fn ip_fail(ip: &str) {
    let mut g = FAILS.lock().unwrap();
    let t = now();
    match g.iter_mut().find(|(k, _, _, _)| k == ip) {
        Some((_, count, wstart, locked_until)) => {
            if t.saturating_sub(*wstart) >= FAIL_WINDOW_SECS {
                // window expired: restart counting
                *count = 1;
                *wstart = t;
                *locked_until = 0;
            } else {
                *count += 1;
            }
            if *count >= MAX_FAILS {
                *locked_until = t + LOCKOUT_SECS;
                *count = 0;
                *wstart = t;
            }
        }
        None => g.push((ip.to_string(), 1, t, 0)),
    }
}

fn ip_clear(ip: &str) {
    FAILS.lock().unwrap().retain(|(k, _, _, _)| k != ip);
}

fn client_ip(headers: &HeaderMap, peer: Option<std::net::SocketAddr>) -> String {
    // Real peer address via ConnectInfo (authoritative). X-Forwarded headers are
    // ONLY consulted when a reverse proxy is actually in front (peer is local) —
    // trusting them unconditionally let any LAN client rotate fake IPs and
    // bypass the brute-force lockout entirely.
    match peer {
        Some(addr) => {
            let ip = addr.ip().to_string();
            let is_local = addr.ip().is_loopback();
            if is_local {
                if let Some(fwd) = headers
                    .get("x-real-ip")
                    .or_else(|| headers.get("x-forwarded-for"))
                    .and_then(|v| v.to_str().ok())
                    .map(|s| s.split(',').next().unwrap_or("").trim().to_string())
                {
                    if !fwd.is_empty() {
                        return fwd;
                    }
                }
            }
            ip
        }
        None => "local".to_string(),
    }
}

// ============ auth guard (used by middleware + handlers) ============

/// Validates the session cookie. Ok((username, refresh_cookie)) or a 401.
/// `refresh_cookie` is Some(_) once per hour: the browser Max-Age advances with
/// activity, making the documented "7 天滑动会话" actually true.
pub fn guard(headers: &HeaderMap) -> Result<(String, Option<String>), Response> {
    if credentials_rotated() {
        // auth.json was rewritten out-of-band (CLI reset): old sessions are void
        session_drop_all();
        tracing::info!("auth.json changed on disk: all sessions invalidated");
    }
    match token_from_headers(headers) {
        Some(t) => match session_touch(&t) {
            Some((u, age)) => {
                // re-issue the cookie when it is over half its life old
                let refresh = (age > SESSION_TTL_SECS / 2)
                    .then(|| session_cookie(&t));
                Ok((u, refresh))
            }
            None => Err(unauthorized("会话已过期，请重新登录")),
        },
        None => Err(unauthorized("未登录")),
    }
}

fn session_cookie(token: &str) -> String {
    format!(
        "{}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}",
        COOKIE_NAME, token, SESSION_TTL_SECS
    )
}

fn unauthorized(msg: &str) -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(header::CONTENT_TYPE, "application/json")],
        format!(
            r#"{{"success":401,"message":"{}","data":null}}"#,
            msg
        ),
    )
        .into_response()
}

/// All errors come back as CasaOS-style JSON so the frontend `api()` helper can
/// parse them uniformly (plain-text bodies broke UI error toasts).
fn json_err(status: StatusCode, msg: &str) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        format!(r#"{{"success":{},"message":"{}","data":null}}"#, status.as_u16(), msg),
    )
        .into_response()
}

// ============ HTTP handlers ============

#[derive(Deserialize)]
pub struct InitReq {
    pub username: String,
    pub password: String,
}

#[derive(Deserialize)]
pub struct LoginReq {
    pub username: String,
    pub password: String,
}

#[derive(Deserialize)]
pub struct ChangeReq {
    pub old_password: String,
    pub new_password: String,
}

/// GET /v1/auth/state — is the account initialized? (public: the login page needs it)
pub async fn auth_state() -> Json<crate::state::Result<serde_json::Value>> {
    let initialized = load_credentials().is_some();
    Json(crate::state::Result::ok(serde_json::json!({
        "initialized": initialized,
    })))
}

/// POST /v1/auth/init — create the first (and only) account AND log the creator
/// in (session cookie in the same response): the setup button says "创建账号并登录".
pub async fn auth_init(Json(body): Json<InitReq>) -> Response {
    tracing::info!(
        "auth_init: username={:?} pass_len={}",
        body.username,
        body.password.len()
    );
    if let Err(e) = validate_password(&body.password) {
        tracing::warn!("auth_init rejected: {}", e);
        return json_err(StatusCode::BAD_REQUEST, &e);
    }
    let username = match sanitize_username(&body.username) {
        Ok(u) => u,
        Err(e) => {
            tracing::warn!("auth_init rejected: {}", e);
            return json_err(StatusCode::BAD_REQUEST, &e);
        }
    };
    match init_credentials(&body.username, &body.password) {
        Ok(()) => {
            tracing::info!("auth_init: account '{}' created", username);
            let token = session_create(&username);
            let cookie = format!(
                "{}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}",
                COOKIE_NAME, token, SESSION_TTL_SECS
            );
            (
                [(header::SET_COOKIE, cookie)],
                Json(crate::state::Result::ok("ok")),
            )
                .into_response()
        }
        Err(e) => {
            tracing::warn!("auth_init FAILED: {}", e);
            json_err(StatusCode::CONFLICT, &e)
        }
    }
}

/// POST /v1/auth/login — verify credentials, set session cookie. Public.
pub async fn auth_login(
    headers: HeaderMap,
    connect: axum::extract::ConnectInfo<std::net::SocketAddr>,
    Json(body): Json<LoginReq>,
) -> Response {
    let ip = client_ip(&headers, Some(connect.0));
    if ip_locked(&ip) {
        return json_err(StatusCode::TOO_MANY_REQUESTS, "尝试次数过多，请 5 分钟后再试");
    }
    let cred = load_credentials();
    let ok = match &cred {
        Some(c) => c.username == body.username.trim() && verify_password(&body.password, &c.hash),
        None => false,
    };
    if !ok {
        ip_fail(&ip);
        return json_err(StatusCode::UNAUTHORIZED, "用户名或密码错误");
    }
    ip_clear(&ip);
    // v0.10 -> v0.11 升级修复：旧数据卷没有 dav.htpasswd / nas 密码库记录。
    // 登录时手里有明文密码，顺手补齐；已有则不动，避免每次登录都重载 apache/smbd。
    if !crate::service::shares::dav_auth_ready() || !crate::api::share::smb_account_ready() {
        sync_sibling_secrets(&body.password);
    }
    let token = session_create(body.username.trim());
    let cookie = format!(
        "{}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}",
        COOKIE_NAME, token, SESSION_TTL_SECS
    );
    (
        [(header::SET_COOKIE, cookie)],
        Json(crate::state::Result::ok("ok")),
    )
        .into_response()
}

/// POST /v1/auth/logout — drop this session, clear the cookie. Public by design.
pub async fn auth_logout(headers: HeaderMap) -> Response {
    if let Some(t) = token_from_headers(&headers) {
        SESSIONS.lock().unwrap().tokens.retain(|(tk, _, _)| tk != &t);
    }
    let cookie = format!("{}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0", COOKIE_NAME);
    (
        [(header::SET_COOKIE, cookie)],
        Json(crate::state::Result::ok("ok")),
    )
        .into_response()
}

/// POST /v1/auth/change — change password (requires old password). Protected.
pub async fn auth_change(headers: HeaderMap, Json(body): Json<ChangeReq>) -> Response {
    let token = match token_from_headers(&headers) {
        Some(t) => t,
        None => return unauthorized("未登录"),
    };
    let user = match session_touch(&token) {
        Some((u, _)) => u,
        None => return unauthorized("会话已过期"),
    };
    let cred = match load_credentials() {
        Some(c) => c,
        None => return unauthorized("未初始化"),
    };
    if cred.username != user || !verify_password(&body.old_password, &cred.hash) {
        return json_err(StatusCode::UNAUTHORIZED, "旧密码错误");
    }
    if let Err(e) = validate_password(&body.new_password) {
        return json_err(StatusCode::BAD_REQUEST, &e);
    }
    let new_cred = Credentials {
        username: user.clone(),
        hash: match hash_password(&body.new_password) {
            Ok(h) => h,
            Err(e) => return json_err(StatusCode::INTERNAL_SERVER_ERROR, &e),
        },
    };
    if let Err(e) = save_credentials(&new_cred) {
        return json_err(StatusCode::INTERNAL_SERVER_ERROR, &e);
    }
    // keep sibling secrets in step (WebDAV htpasswd ← new admin password)
    sync_sibling_secrets(&body.new_password);
    // bump our mtime baseline so guard() doesn't mistake OUR write for a reset
    if let Ok(mut seen) = AUTH_SEEN.lock() {
        *seen = auth_mtime();
    }
    // keep THIS session alive, drop every other session of the user
    SESSIONS
        .lock()
        .unwrap()
        .tokens
        .retain(|(tk, u, _)| tk == &token || u != &user);
    Json(crate::state::Result::ok("ok")).into_response()
}

/// GET /v1/auth/whoami — current username for the UI user menu. Protected.
pub async fn auth_whoami(headers: HeaderMap) -> Response {
    match guard(&headers) {
        Ok((u, refresh)) => {
            let mut resp = Json(crate::state::Result::ok(serde_json::json!({ "username": u })))
                .into_response();
            if let Some(cookie) = refresh {
                if let Ok(v) = axum::http::HeaderValue::from_str(&cookie) {
                    resp.headers_mut().append(header::SET_COOKIE, v);
                }
            }
            resp
        }
        Err(r) => r,
    }
}

// ============ CLI: rustasa reset-password ============

fn read_line_tty(prompt: &str) -> String {
    print!("{}", prompt);
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
    line.trim_end_matches(['\r', '\n']).to_string()
}

/// Read a password with terminal echo disabled (restored afterwards).
fn read_password_tty(prompt: &str) -> String {
    print!("{}", prompt);
    let _ = std::io::stdout().flush();
    unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(0, &mut t) == 0 {
            let orig = t;
            t.c_lflag &= !libc::ECHO;
            libc::tcsetattr(0, libc::TCSANOW, &t);
            let mut line = String::new();
            let _ = std::io::stdin().lock().read_line(&mut line);
            let _ = libc::tcsetattr(0, libc::TCSANOW, &orig);
            println!();
            return line.trim_end_matches(['\r', '\n']).to_string();
        }
    }
    // no tty control available (piped stdin): read plainly
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
    line.trim_end_matches(['\r', '\n']).to_string()
}

/// 12-char random password (letters/digits, unambiguous set).
fn generate_password() -> String {
    const ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyzABCDEFGHJKMNPQRSTUVWXYZ23456789";
    let mut buf = [0u8; 12];
    // CSPRNG failure must not yield a predictable password — abort loudly
    getrandom::getrandom(&mut buf).expect("kernel CSPRNG unavailable (getrandom failed)");
    buf.iter()
        .map(|b| ALPHABET[(*b as usize) % ALPHABET.len()] as char)
        .collect()
}

/// Entry point for `rustasa reset-password` (via `docker exec -it`).
/// Overwrites the single account; the running server drops all sessions when it
/// next observes auth.json's mtime change. Old password is void immediately.
pub fn cli_reset() {
    let inter = unsafe { libc::isatty(0) == 1 };
    if !inter {
        eprintln!("rustasa reset-password 需要交互终端。请使用: docker exec -it rustasa rustasa reset-password");
        eprintln!("(非交互重置: 直接覆写 {} ，格式 {{\"username\":\"...\",\"hash\":\"<argon2 PHC>\"}})", AUTH_FILE);
        std::process::exit(2);
    }
    println!("╔──────────────────────────────────────────╗");
    println!("║   Rustasa 管理员账号重置                  ║");
    println!("╚──────────────────────────────────────────╝");
    println!("⚠ 此操作将立即作废旧密码和全部已登录会话。");
    let ans = read_line_tty("继续? (y/N): ");
    if !ans.eq_ignore_ascii_case("y") {
        println!("已取消。");
        return;
    }
    let username = loop {
        let u = read_line_tty("新用户名 (直接回车=admin): ");
        let u = if u.trim().is_empty() { "admin".to_string() } else { u };
        match sanitize_username(&u) {
            Ok(u) => break u,
            Err(e) => println!("✗ {}", e),
        }
    };
    let password = loop {
        let p = read_password_tty("新密码 (直接回车=自动生成): ");
        let p = if p.is_empty() {
            let g = generate_password();
            println!("  已生成密码: {}", g);
            g
        } else {
            p
        };
        if let Err(e) = validate_password(&p) {
            println!("✗ {}", e);
            continue;
        }
        let p2 = read_password_tty("确认新密码: ");
        if p == p2 {
            break p;
        }
        println!("✗ 两次输入不一致，请重试。");
    };
    let cred = Credentials {
        username,
        hash: match hash_password(&password) {
            Ok(h) => h,
            Err(e) => {
                eprintln!("✗ 哈希失败: {}", e);
                std::process::exit(1);
            }
        },
    };
    if let Err(e) = save_credentials(&cred) {
        eprintln!("✗ 写入失败: {}", e);
        std::process::exit(1);
    }
    // CLI reset path: same sibling-secret sync as the WebUI change flow
    sync_sibling_secrets(&password);
    println!();
    println!("✓ 已重置。旧密码与全部 WebUI 会话即刻作废。");
    println!("  请用新账号登录 WebUI，之后可在右上角用户菜单中修改密码。");
}
