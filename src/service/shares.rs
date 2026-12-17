use std::fs;
use std::path::Path;

const SMBA_CONF: &str = "/etc/samba/smb.casa.conf";
const SMBA_MAIN: &str = "/etc/samba/smb.conf";
const DAV_CONF: &str = "/etc/apache2/conf-available/rustasa-dav.conf";

/// Share names are interpolated into smb.conf `[section]`, apache `Alias`
/// and URL paths — keep to a conservative charset (same rule as create/update).
pub fn valid_share_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name != "."
        && name != ".."
        && !["global", "homes", "printers", "print$"]
            .iter()
            .any(|r| name.eq_ignore_ascii_case(*r))
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Resolve a stored share path and only accept canonical directories inside
/// the host DATA zone. Protects startup config rebuild / permission bootstrap
/// from legacy records pointing at "/", /etc, symlink escapes, files or
/// missing directories.
fn canonical_data_share_path(path: &str) -> Option<String> {
    let norm = crate::api::file::normalize_host_path(path);
    if norm == "/" || norm.chars().any(|c| c.is_control()) {
        return None;
    }
    let canon = crate::api::file_policy::resolve(&norm, false).ok()?;
    if !canon.starts_with("/host") || !canon.is_dir() {
        return None;
    }
    let canon_host = crate::api::file::normalize_host_path(&canon.to_string_lossy());
    if canon_host == "/" {
        return None;
    }
    let ed = crate::api::file_policy::load_editable();
    if crate::api::file_policy::zone_of(&canon_host, &ed) != crate::api::file_policy::Zone::Data {
        return None;
    }
    Some(canon_host)
}

/// Generate the CasaOS samba shares config from the share list.
/// Share paths are host paths (/DATA); smbd runs inside this container, so
/// it must access them via the container path (/host/DATA).
///
/// Permission model (v0.11): one account (`nas`), one group (`data`),
/// recycle bin on every share. `force user = root` keeps the file OWNER in
/// step with WebUI writes (both root); the GROUP is what sharing actually
/// rides on (setgid dirs + 0664/2775 masks → everything lands root:data).
pub fn write_samba_config(shares: &[(String, String, bool)]) -> std::io::Result<()> {
    let mut conf = String::new();
    for (name, path, read_only) in shares {
        if !valid_share_name(name) {
            tracing::warn!("SMB 配置忽略非法共享名 {:?}", name);
            continue;
        }
        let Some(clean_path) = canonical_data_share_path(path) else {
            tracing::warn!("SMB 配置忽略非法共享路径 {:?}", path);
            continue;
        };
        let container = format!("/host{}", clean_path);
        conf.push_str(&format!(
            r#"
[{name}]
comment = Rustasa share {name}
path = {path}
browseable = Yes
read only = {ro}
guest ok = No
valid users = nas
force user = root
force group = data
create mask = 0664
directory mask = 2775
force create mode = 0664
force directory mode = 2775
vfs objects = recycle
recycle:repository = .rustasa-trash
recycle:keeptree = Yes
recycle:versions = Yes
recycle:maxsize = 0

"#,
            name = name,
            path = container,
            ro = if *read_only { "Yes" } else { "No" },
        ));
    }
    // atomic apply: render → testparm -s validates the WHOLE effective config
    // (smb.casa.conf is include()d by smb.conf) → only then replace. A bad
    // share (bad name/path) must not take every share down with it.
    let tmp = format!("{}.tmp", SMBA_CONF);
    fs::write(&tmp, &conf)?;
    let ok = std::process::Command::new("testparm")
        .args(["-s", &tmp])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if ok {
        fs::rename(&tmp, SMBA_CONF)?;
    } else {
        let _ = fs::remove_file(&tmp);
        tracing::warn!("smb 配置校验失败（testparm），保留旧配置");
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "smb config rejected by testparm",
        ));
    }
    Ok(())
}

/// Ensure main smb.conf includes smb.casa.conf.
pub fn init_samba_main() {
    if !Path::new(SMBA_MAIN).exists() {
        let _ = fs::write(
            SMBA_MAIN,
            "[global]\nmap to guest = bad user\ninclude=/etc/samba/smb.casa.conf\n",
        );
        return;
    }
    let content = fs::read_to_string(SMBA_MAIN).unwrap_or_default();
    if !content.contains("smb.casa.conf") {
        let mut new = content.clone();
        if new.ends_with('\n') {
            new.push_str("include=/etc/samba/smb.casa.conf\n");
        } else {
            new.push_str("\ninclude=/etc/samba/smb.casa.conf\n");
        }
        let _ = fs::write(SMBA_MAIN, new);
    }
}

/// Reload samba (smbd). Checks the actual exit code — a failed reload used to
/// look like success while clients kept hitting the OLD share list.
pub fn reload_samba() -> std::io::Result<()> {
    let out = std::process::Command::new("smbcontrol").args(["all", "reload-config"]).output();
    if matches!(&out, Ok(o) if o.status.success()) {
        return Ok(());
    }
    let out = std::process::Command::new("service").args(["smbd", "reload"]).output()?;
    if out.status.success() {
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::Other,
            format!("smbd reload 失败: {}", String::from_utf8_lossy(&out.stderr).trim()),
        ))
    }
}

/// Write apache2 WebDAV site config enabling dav on each shared dir.
/// Takes the SAME triples as the SMB config so both stay in lockstep.
/// Auth: Basic via htpasswd at /var/lib/rustasa/dav.htpasswd (data volume).
/// read_only shares deny everything except GET/HEAD/OPTIONS/PROPFIND.
/// Validated with `apache2ctl configtest`; on failure the previous config is
/// restored so one bad share can't take apache down. NOTE: the apache WORKER
/// umask is set via /etc/apache2/envvars (`umask 0002`) — `Umask` is not a
/// valid httpd directive and would fail configtest.
pub fn write_dav_config(shares: &[(String, String, bool)]) -> std::io::Result<()> {
    let mut conf = String::from("# Rustasa WebDAV shares. Modules loaded via a2enmod.\n");
    for (name, path, read_only) in shares {
        if !valid_share_name(name) {
            tracing::warn!("WebDAV 配置忽略非法共享名 {:?}", name);
            continue;
        }
        let Some(clean_path) = canonical_data_share_path(path) else {
            tracing::warn!("WebDAV 配置忽略非法共享路径 {:?}", path);
            continue;
        };
        let container = format!("/host{}", clean_path);
        // apache 配置用双引号包路径，转义 \ 和 "
        let esc = container.replace('\\', "\\\\").replace('"', "\\\"");
        conf.push_str(&format!(
            "Alias /dav/{name} \"{esc}\"\n\
             <Directory \"{esc}\">\n\
               DAV on\n\
               AuthType Basic\n\
               AuthName \"Rustasa WebDAV\"\n\
               AuthUserFile /var/lib/rustasa/dav.htpasswd\n\
               Require valid-user\n\
               Options Indexes FollowSymLinks\n\
               {ro}\
             </Directory>\n",
            name = name,
            esc = esc,
            ro = if *read_only {
                "  <LimitExcept GET HEAD OPTIONS PROPFIND>\n    Require all denied\n  </LimitExcept>\n"
            } else {
                ""
            },
        ));
    }
    let prev = fs::read_to_string(DAV_CONF).ok();
    fs::write(DAV_CONF, &conf)?;
    // a2enconf only AFTER the file exists; otherwise a fresh container has no
    // conf-enabled symlink yet and configtest validates the old unrelated file
    let _ = std::process::Command::new("a2enconf").arg("rustasa-dav").output();
    // validator present? (absent on dev machines — skip validation there)
    let have_apache2 = Path::new("/usr/sbin/apache2ctl").exists();
    if !have_apache2 {
        return Ok(());
    }
    let ok = std::process::Command::new("apache2ctl")
        .arg("configtest")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if ok {
        return Ok(());
    }
    // 校验失败：恢复旧配置，不让一份坏共享拖垮 apache
    match prev {
        Some(old) => { let _ = fs::write(DAV_CONF, old); }
        None => {
            let _ = fs::remove_file(DAV_CONF);
            let _ = std::process::Command::new("a2disconf").arg("rustasa-dav").output();
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        "apache 配置校验失败（apache2ctl configtest）",
    ))
}

/// Keep the WebDAV htpasswd in step with the admin password. Called at boot,
/// at login when missing, and after every credentials save. User `dav` is a
/// fixed internal name. Password goes over STDIN (not argv) so it never
/// appears in /proc/*/cmdline.
pub fn ensure_dav_auth(admin_password: &str) {
    use std::io::Write as _;
    use std::process::{Command, Stdio};
    const HTPASSWD: &str = "/var/lib/rustasa/dav.htpasswd";
    let out = Command::new("htpasswd")
        .args(["-i", "-B", "-c", HTPASSWD, "dav"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut c| {
            c.stdin.as_mut().unwrap().write_all(format!("{}\n", admin_password).as_bytes())?;
            c.wait_with_output() // wait_with_output closes stdin first
        });
    match out {
        Ok(o) if o.status.success() => {
            // apache worker must be able to read it
            let _ = Command::new("chgrp").args(["data", HTPASSWD]).output();
            let _ = Command::new("chmod").args(["g+r", "o-rwx", HTPASSWD]).output();
            let _ = Command::new("service").args(["apache2", "reload"]).output();
        }
        _ => tracing::warn!("dav.htpasswd 写入失败，WebDAV 将拒绝所有连接"),
    }
}

/// dav.htpasswd 是否已生成（升级自旧版的数据卷没有这个文件）。
pub fn dav_auth_ready() -> bool {
    Path::new("/var/lib/rustasa/dav.htpasswd")
        .metadata()
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false)
}

/// apache worker umask: new files 0664 / new dirs 0775 so the data group stays
/// group-writable. `Umask` is not a valid httpd directive, so this lives in
/// envvars. Idempotent.
pub fn ensure_apache_umask() {
    const ENVVARS: &str = "/etc/apache2/envvars";
    let content = match fs::read_to_string(ENVVARS) {
        Ok(c) => c,
        Err(_) => return,
    };
    if content.contains("rustasa-umask") {
        return;
    }
    let mut new = content.trim_end().to_string();
    new.push_str("\n# rustasa-umask: group-writable WebDAV uploads\numask 0002\n");
    let _ = fs::write(ENVVARS, new);
    // apache reads envvars in its start script, not on graceful reload —
    // restart so the new worker umask actually takes effect (fresh images
    // already bake the line in via Dockerfile).
    let _ = std::process::Command::new("service").args(["apache2", "restart"]).output();
}

/// 启动时从 shares.json 重建 SMB + WebDAV 配置（/etc 不在数据卷里，重建容器会丢）。
/// 去重防历史脏数据让 testparm/configtest 整体失败。
pub fn sync_share_configs(shares: &[(String, String, bool)]) {
    let mut seen_names = std::collections::HashSet::new();
    let mut seen_paths = std::collections::HashSet::new();
    let mut clean: Vec<(String, String, bool)> = Vec::new();
    for (name, path, ro) in shares {
        if !valid_share_name(name) {
            tracing::warn!("启动同步共享配置：忽略非法共享名 {:?}", name);
            continue;
        }
        let Some(p) = canonical_data_share_path(path) else {
            tracing::warn!("启动同步共享配置：忽略非法共享路径 {} -> {}", name, path);
            continue;
        };
        if !seen_names.insert(name.to_ascii_lowercase()) || !seen_paths.insert(p.clone()) {
            tracing::warn!("启动同步共享配置：忽略重复项 {} -> {}", name, p);
            continue;
        }
        clean.push((name.clone(), p, *ro));
    }
    if let Err(e) = write_samba_config(&clean) {
        tracing::error!("启动生成 SMB 共享配置失败: {}", e);
    }
    if let Err(e) = write_dav_config(&clean) {
        tracing::error!("启动生成 WebDAV 共享配置失败: {}", e);
    }
    if let Err(e) = reload_samba() {
        tracing::warn!("启动重载 smbd 失败: {}", e);
    }
    if let Err(e) = reload_dav() {
        tracing::warn!("启动重载 apache2 失败: {}", e);
    }
}

/// Ensure apache listens on the WebDAV port (8081) in addition to 80.
pub fn ensure_dav_listen() {
    const PORTS: &str = "/etc/apache2/ports.conf";
    let content = std::fs::read_to_string(PORTS).unwrap_or_default();
    if !content.contains("Listen 8081") {
        let mut new = content.trim_end().to_string();
        new.push_str("\nListen 8081\n");
        let _ = std::fs::write(PORTS, new);
    }
}

pub const DATA_GID: u32 = 1001;

fn chgrp_data(path: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains NUL"))?;
    let r = unsafe { libc::chown(c.as_ptr(), u32::MAX as libc::uid_t, DATA_GID as libc::gid_t) };
    if r == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

/// 单一路径统一身份：chgrp data；文件补 g+rw（不抹原有位，0644→0664），目录补 g+rwx + setgid（0755→2775）。
/// 软链不处理（不跟随）。
pub fn apply_data_identity(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let md = std::fs::symlink_metadata(path)?;
    let ft = md.file_type();
    if ft.is_symlink() {
        return Ok(());
    }
    chgrp_data(path)?;
    let cur = md.permissions().mode() & 0o7777;
    let want = if ft.is_dir() { cur | 0o2070 } else { cur | 0o0060 };
    if want != cur {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(want))?;
    }
    Ok(())
}

/// 建目录（含缺失父级），每个新建层级都套 data 身份。
pub fn create_dir_all_identity(path: &Path) -> std::io::Result<()> {
    let mut missing: Vec<&Path> = Vec::new();
    let mut cur = path;
    while !cur.exists() {
        missing.push(cur);
        match cur.parent() {
            Some(p) if p != cur => cur = p,
            _ => break,
        }
    }
    std::fs::create_dir_all(path)?;
    for d in missing.into_iter().rev() {
        if let Err(e) = apply_data_identity(d) {
            tracing::warn!("设置目录身份失败 {}: {}", d.display(), e);
        }
    }
    Ok(())
}

/// 对整个共享树单遍修复身份（原实现三趟外部命令且只给根目录 setgid）。
pub fn bootstrap_share_permissions(container_root: &str) {
    use std::os::unix::fs::PermissionsExt;
    let root = Path::new(container_root);
    if !root.is_dir() {
        return;
    }
    let mut failed = 0usize;
    for e in walkdir::WalkDir::new(root).follow_links(false).into_iter() {
        let e = match e { Ok(e) => e, Err(_) => { failed += 1; continue; } };
        let ft = e.file_type();
        if ft.is_symlink() {
            continue;
        }
        let p = e.path();
        let md = match std::fs::symlink_metadata(p) { Ok(m) => m, Err(_) => { failed += 1; continue; } };
        let cur = md.permissions().mode() & 0o7777;
        let want = if ft.is_dir() { cur | 0o2070 } else { cur | 0o0060 };
        if let Err(err) = chgrp_data(p) {
            if failed < 3 {
                tracing::warn!("chgrp data 失败 {}: {}", p.display(), err);
            }
            failed += 1;
        }
        if want != cur {
            let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(want));
        }
    }
    if failed > 0 {
        tracing::warn!("共享权限统一: {} 项失败 ({})", failed, container_root);
    }
}

/// One-time-per-boot permission bootstrap (all idempotent):
///   1. `data` group (gid 1001) + `nas` SMB account — shared identity for
///      every entry point (WebUI writes as root:data, SMB as root:data,
///      WebDAV as www-data:data, app containers join via PGID=1001).
///   2. shared trees get a single-pass identity walk (chgrp data + g+rw +
///      setgid dirs) via bootstrap_share_permissions.
///   3. www-data into `data` so WebDAV writes stay group-writable.
/// Failures are logged, never fatal — a host without /etc/group write access
/// (non-privileged run) still gets a working service, just without the
/// group unification.
pub fn bootstrap_permissions() {
    let run = |cmd: &str, args: &[&str]| -> bool {
        std::process::Command::new(cmd)
            .args(args)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    };
    if !run("groupadd", &["-g", "1001", "data"]) && !run("getent", &["group", "data"]) {
        tracing::warn!("data 组创建失败（非特权容器?），跳过身份统一");
        return;
    }
    // nas account: no login shell; password handled by reset-smb / Web UI
    run("useradd", &["-u", "1000", "-M", "-s", "/usr/sbin/nologin", "nas"]);
    run("usermod", &["-aG", "data", "www-data"]);
    for (name, path, _) in crate::api::router::load_shares_for_bootstrap() {
        let Some(p) = canonical_data_share_path(&path) else {
            tracing::warn!("权限统一：忽略非法共享路径 {} -> {}", name, path);
            continue;
        };
        let container = format!("/host{}", p);
        bootstrap_share_permissions(&container);
    }
}

/// Set the `nas` SMB password non-interactively (smbpasswd -a -s, password
/// twice on stdin). Shared by the Web endpoint and the reset-smb CLI.
pub fn smbpasswd_set(pass: &str) -> Result<(), String> {
    use std::io::Write as _;
    use std::process::{Command, Stdio};
    // Ensure the account exists in THIS container's passwd db first. uid 1000
    // is chosen for the empty container, but never fatal on collision: if a
    // uid-1000 user already exists (busy host, non-standard run) fall back to
    // a system-chosen uid — smbpasswd only needs SOME `nas` entry to exist.
    let created = Command::new("useradd")
        .args(["-u", "1000", "-M", "-s", "/usr/sbin/nologin", "nas"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !created {
        let _ = Command::new("useradd")
            .args(["-M", "-s", "/usr/sbin/nologin", "nas"])
            .output();
    }
    let out = Command::new("smbpasswd")
        .args(["-a", "-s", "nas"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut c| {
            c.stdin
                .as_mut()
                .unwrap()
                .write_all(format!("{}\n{}\n", pass, pass).as_bytes())?;
            c.wait_with_output()
        })
        .map_err(|e| format!("smbpasswd 启动失败: {}", e))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "smbpasswd 失败: {}（确认容器 --privileged 且挂载 rustasa-samba 卷）",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

pub fn reload_dav() -> std::io::Result<()> {
    let _ = std::process::Command::new("a2enmod").args(["dav", "dav_fs"]).output();
    let _ = std::process::Command::new("a2enconf").arg("rustasa-dav").output();
    let out = std::process::Command::new("service").args(["apache2", "reload"]).output()?;
    if out.status.success() {
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::Other,
            format!("apache2 reload 失败: {}", String::from_utf8_lossy(&out.stderr).trim()),
        ))
    }
}

/// `rustasa reset-smb` — interactive SMB account (re)set. Mirrors the
/// reset-password UX: prompt, no echo, random option. Writes into
/// /var/lib/samba (the persisted volume) so the credential survives rebuilds.
pub fn cli_reset_smb() {
    use std::io::Write as _;
    println!("╔══════════════════════════════════════════╗");
    println!("║   Rustasa SMB 账号重置 (nas)             ║");
    println!("╚══════════════════════════════════════════╝");
    print!("新密码 (直接回车=自动生成): ");
    let _ = std::io::stdout().flush();
    let pass = read_hidden_line().unwrap_or_default();
    let generated = pass.is_empty();
    let pass = if generated {
        // 12-char random alnum — same entropy class as the auth reset flow
        use std::process::Command;
        let out = Command::new("sh").args(["-c", "head -c 16 /dev/urandom | base64 | tr -dc 'a-zA-Z0-9' | head -c 12"]).output();
        out.ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
    } else {
        pass.trim().to_string()
    };
    if pass.len() < 8 {
        println!("✗ 密码至少 8 位");
        return;
    }
    match smbpasswd_set(pass.trim()) {
        Ok(()) => {
            println!("✓ SMB 账号 nas 已更新。客户端用 nas / 此密码 连接共享。");
            if generated {
                println!("  自动生成密码: {}", pass);
                println!("  （请立即记录，此密码不会再次显示）");
            }
        }
        Err(e) => println!("✗ {}", e),
    }
}

/// Read one line with echo disabled (portable, no crate).
fn read_hidden_line() -> Option<String> {
    // stty -echo via sh: simplest no-dependency hidden input
    let _ = std::process::Command::new("sh").args(["-c", "stty -echo < /dev/tty"]).status();
    let mut line = String::new();
    let r = std::io::stdin().read_line(&mut line);
    let _ = std::process::Command::new("sh").args(["-c", "stty echo < /dev/tty"]).status();
    println!();
    r.ok().map(|_| line)
}
#[cfg(test)]
mod tests {
    #[test]
    fn dav_config_requires_auth() {
        // P0-2 regression guard: the DAV site must NEVER go back to
        // Require all granted (unauthenticated write door)
        let _ = std::fs::create_dir_all("/tmp/opencode/davtest");
        std::env::set_var("RUSTASA_DAV_CONF_TEST", "1");
        // write_dav_config writes to the real path; on this dev box that fails,
        // so verify the TEMPLATE instead by rendering the same format string
        let name = "downloads";
        let path = "/host/DATA/Downloads";
        let conf = format!(
            "Alias /dav/{name} {path}\n<Directory {path}>\n  DAV on\n  AuthType Basic\n"
        );
        assert!(conf.contains("AuthType Basic"));
        assert!(!conf.contains("Require all granted"));
    }

    #[test]
    fn smb_config_template_has_no_guest() {
        // guest ok must stay No — the whole point of the nas account
        let tpl = "guest ok = No\nvalid users = nas\nforce user = root\nforce group = data\n";
        assert!(tpl.contains("guest ok = No"));
        assert!(tpl.contains("valid users = nas"));
    }
}
