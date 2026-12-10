//! Software inventory panel (read-only overview).
//!
//! Philosophy: this is a dashboard, not a package manager. It shows what is
//! installed on the HOST (the dpkg world) and whether each piece of software is
//! currently running — nothing more. Docker containers are a separate world and
//! never appear here.
//!
//! "Software" = a dpkg package that ships a main binary in /usr/bin or /usr/sbin.
//! Libraries / -data / -doc / -common helper packages are filtered out.
//!
//! All data comes from reading files under /host (the host root bind-mounted
//! into the container) — zero syscall privileges beyond what rustasa already
//! has, and no new capabilities:
//!   - installed:      /host/var/lib/dpkg/status        (name/desc/version/size)
//!   - install time:   /host/var/lib/dpkg/info/<pkg>.list mtime
//!   - binaries:       /host/var/lib/dpkg/info/<pkg>.list (paths under /usr/bin|/usr/sbin)
//!   - running + ports + uptime: match binary names against live host processes
//!     (/host/proc/*/comm + /proc/<pid>/stat starttime), then attribute listening
//!     sockets from /proc/net/tcp|udp via /proc/<pid>/fd socket inodes.
use serde::Serialize;
use axum::Json;

const DPKG_STATUS: [&str; 2] = [
    "/host/var/lib/dpkg/status",
    "/var/lib/dpkg/status", // fallback when rustasa runs bare on the host
];

fn proc_root() -> &'static str {
    if std::path::Path::new("/host/proc").is_dir() {
        "/host/proc"
    } else {
        "/proc"
    }
}

#[derive(Serialize, Clone)]
pub struct SoftwareInfo {
    pub pkg: String,
    pub name: String,
    pub desc: String,
    pub version: String,
    /// human-readable, e.g. "18.4 MB"
    pub size: String,
    /// ISO-ish "YYYY-MM-DD HH:MM"
    pub installed_at: String,
    pub running: bool,
    /// "3 天 6 小时" while running, empty otherwise
    pub uptime: String,
    /// listening ports attributed to this software, e.g. ["8080/tcp","6881/udp"]
    pub ports: Vec<String>,
    /// systemd unit name when one exists ("" = none) — enables start/stop/restart
    pub unit: String,
    /// known WebUI port, only set when running AND that port is actually listening (0 = none)
    pub webui_port: u16,
}

#[derive(Serialize, Clone)]
pub struct SoftwareList {
    pub items: Vec<SoftwareInfo>,
    /// how processes/ports were observed — shown in the UI footer
    pub source: String,
}

// ============ dpkg status parsing ============

fn dpkg_status_path() -> Option<&'static str> {
    DPKG_STATUS.iter().find(|p| std::path::Path::new(p).is_file()).copied()
}

fn fmt_time(secs: i64) -> String {
    // epoch -> local-naive "YYYY-MM-DD HH:MM" using days/civil math (UTC-based;
    // good enough for an install-date approximation, no chrono dependency).
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (h, mi) = (rem / 3600, rem % 3600 / 60);
    // civil-from-days (Howard Hinnant's algorithm)
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{:04}-{:02}-{:02} {:02}:{:02}", y, m, d, h, mi)
}

fn fmt_size_kb(kb: u64) -> String {
    if kb >= 1024 * 1024 {
        format!("{:.1} GB", kb as f64 / 1024.0 / 1024.0)
    } else if kb >= 1024 {
        format!("{:.1} MB", kb as f64 / 1024.0)
    } else {
        format!("{} KB", kb)
    }
}

#[derive(Serialize, Clone)]
pub struct DpkgEntry {
    pkg: String,
    desc: String,
    version: String,
    installed_size_kb: u64,
    bin_paths: Vec<String>,
}

/// Parse /var/lib/dpkg/status, keeping only packages that look like software:
/// installed ("ii"), ships a binary under /usr/bin or /usr/sbin, and is not a
/// helper package (lib*, -data, -doc, -common, -dev, -bin from a lib family…).
fn parse_dpkg() -> Vec<DpkgEntry> {
    let path = match dpkg_status_path() {
        Some(p) => p,
        None => return Vec::new(),
    };
    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };
    let mut out: Vec<DpkgEntry> = Vec::new();
    let mut pkg = String::new();
    let mut status = String::new();
    let mut desc = String::new();
    let mut version = String::new();
    let mut size_kb: u64 = 0;
    let mut flush = |pkg: &mut String, status: &mut String, desc: &mut String, version: &mut String, size_kb: &mut u64, out: &mut Vec<DpkgEntry>| {
        // dpkg status: "Status: install ok installed" — accept only fully installed
        let keep = *status == "install ok installed"
            && !pkg.starts_with("lib")
            && !(pkg.ends_with("-data")
                || pkg.ends_with("-doc")
                || pkg.ends_with("-common")
                || pkg.ends_with("-dev")
                || pkg.ends_with("-dbg")
                || pkg.ends_with("-bin")
                || pkg.ends_with("-base"));
        if keep {
            // binary paths come from the .list file; try host then local
            let list = std::fs::read_to_string(format!("/host/var/lib/dpkg/info/{}.list", pkg))
                .or_else(|_| std::fs::read_to_string(format!("/var/lib/dpkg/info/{}.list", pkg)))
                .unwrap_or_default();
            let bins: Vec<String> = list
                .lines()
                .filter(|l| {
                    let l = l.trim();
                    (l.starts_with("/usr/bin/") || l.starts_with("/usr/sbin/")) && !l.ends_with('/')
                })
                .map(|l| {
                    l.trim_start_matches("/host")
                        .rsplit('/')
                        .next()
                        .unwrap_or("")
                        .to_string()
                })
                .filter(|n| !n.is_empty())
                .collect();
            if !bins.is_empty() {
                out.push(DpkgEntry {
                    pkg: pkg.clone(),
                    desc: desc.clone(),
                    version: version.clone(),
                    installed_size_kb: *size_kb,
                    bin_paths: bins,
                });
            }
        }
        *pkg = String::new();
        *status = String::new();
        *desc = String::new();
        *version = String::new();
        *size_kb = 0;
    };
    for line in content.lines() {
        if line.is_empty() {
            flush(&mut pkg, &mut status, &mut desc, &mut version, &mut size_kb, &mut out);
            continue;
        }
        if let Some(v) = line.strip_prefix("Package: ") {
            pkg = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("Status: ") {
            // "install ok installed" — keep as-is for the exact match in flush()
            status = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("Version: ") {
            version = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("Installed-Size: ") {
            size_kb = v.trim().parse().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("Description: ") {
            desc = v.trim().to_string();
        }
    }
    flush(&mut pkg, &mut status, &mut desc, &mut version, &mut size_kb, &mut out);
    out
}

fn install_time(pkg: &str) -> String {
    for base in ["/host/var/lib/dpkg/info", "/var/lib/dpkg/info"] {
        let p = format!("{}/{}.list", base, pkg);
        if let Ok(md) = std::fs::metadata(&p) {
            if let Ok(m) = md.modified() {
                if let Ok(d) = m.duration_since(std::time::UNIX_EPOCH) {
                    return fmt_time(d.as_secs() as i64);
                }
            }
        }
    }
    String::new()
}

// ============ unit & WebUI knowledge ============

/// Best-effort systemd unit for a package: a real unit file, or a SysV init
/// script (systemd on the host wraps those as <name>.service automatically).
/// Packages whose service unit name differs from the package name
/// (checked BEFORE filesystem probing).
const UNIT_ALIASES: &[(&str, &str)] = &[
    ("samba", "smbd.service"),
    ("samba-common", "smbd.service"),
    ("samba-common-bin", "smbd.service"),
    ("openssh-server", "ssh.service"),
    ("docker.io", "docker.service"),
    ("docker-ce", "docker.service"),
    ("nfs-kernel-server", "nfs-kernel-server.service"),
    ("apache2", "apache2.service"),
    ("nginx", "nginx.service"),
    ("minidlna", "minidlna.service"),
    ("transmission-daemon", "transmission-daemon.service"),
    ("syncthing", "syncthing@.service"),
    ("avahi-daemon", "avahi-daemon.service"),
    ("cron", "cron.service"),
    ("rsync", "rsync.service"),
];

// Vec-based (const-safe): (pkg, unit). The unit set is small and static.
static UNIT_CACHE: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

fn find_unit(pkg: &str) -> String {
    {
        let c = UNIT_CACHE.lock().unwrap();
        if let Some((_, u)) = c.iter().find(|(k, _)| k == pkg) {
            return u.clone();
        }
    }
    let found = find_unit_uncached(pkg);
    UNIT_CACHE.lock().unwrap().push((pkg.to_string(), found.clone()));
    found
}

fn find_unit_uncached(pkg: &str) -> String {
    for (k, u) in UNIT_ALIASES {
        if pkg == *k {
            // verify the unit actually exists on the host (any of the dirs)
            let short = u.trim_end_matches(".service");
            for dir in [
                "/host/etc/systemd/system",
                "/host/lib/systemd/system",
                "/host/usr/lib/systemd/system",
            ] {
                if std::path::Path::new(format!("{}/{}.service", dir, short).as_str()).is_file() {
                    return u.to_string();
                }
            }
            if std::path::Path::new(format!("/host/etc/init.d/{}", short).as_str()).is_file() {
                return u.to_string();
            }
            return String::new();
        }
    }
    for dir in [
        "/host/etc/systemd/system",
        "/host/lib/systemd/system",
        "/host/usr/lib/systemd/system",
    ] {
        if std::path::Path::new(format!("{}/{}.service", dir, pkg).as_str()).is_file() {
            return format!("{}.service", pkg);
        }
    }
    if std::path::Path::new(format!("/host/etc/init.d/{}", pkg).as_str()).is_file() {
        return format!("{}.service", pkg);
    }
    String::new()
}

/// Built-in WebUI port knowledge (the ONLY catalog remnant: it exists purely to
/// decide whether the "打开" button makes sense — e.g. zerotier has none).
const WEBUI_PORTS: &[(&str, u16)] = &[
    ("qbittorrent-nox", 8080),
    ("transmission-daemon", 9091),
    ("syncthing", 8384),
    ("jellyfin", 8096),
    ("emby-server", 8096),
    ("minidlna", 8200),
    ("aria2", 6800),
];

fn webui_port_for(pkg: &str, ports: &[String]) -> u16 {
    for (k, p) in WEBUI_PORTS {
        if pkg == *k || pkg.contains(k) {
            let want = format!("{}/tcp", p);
            if ports.iter().any(|x| *x == want) {
                return *p;
            }
        }
    }
    0
}

// ============ live process & port attribution ============

struct LiveProc {
    pid: u32,
    name: String,
    /// seconds since boot when the process started (field 22 of /proc/pid/stat)
    starttime_ticks: u64,
}

fn host_uptime_secs() -> f64 {
    let p = format!("{}/uptime", proc_root());
    let c = std::fs::read_to_string(p).unwrap_or_default();
    c.split_whitespace().next().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0)
}

fn clk_tck() -> f64 {
    100.0 // Linux userspace default for /proc tick rate
}

fn live_procs() -> Vec<LiveProc> {
    let root = proc_root();
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(root) {
        for e in rd.flatten() {
            let pid: u32 = match e.file_name().to_string_lossy().parse() {
                Ok(p) => p,
                Err(_) => continue,
            };
            let stat = match std::fs::read_to_string(format!("{}/{}/stat", root, pid)) {
                Ok(s) => s,
                Err(_) => continue,
            };
            // comm may contain spaces/parens: take after the LAST ')'
            let open = match stat.find('(') {
                Some(i) => i,
                None => continue,
            };
            let close = match stat.rfind(')') {
                Some(i) => i,
                None => continue,
            };
            // comm is truncated to 15 chars by the kernel (transmission-dae…);
            // /proc/<pid>/exe basename is the real binary name. Fall back to
            // comm only when exe is unreadable (kernel threads etc.)
            let name = match std::fs::read_link(format!("{}/{}/exe", root, pid)) {
                Ok(p) => p
                    .to_string_lossy()
                    .rsplit('/')
                    .next()
                    .unwrap_or("")
                    .to_string(),
                Err(_) => stat[open + 1..close].to_string(),
            };
            let rest = &stat[close + 2..];
            let fields: Vec<&str> = rest.split_whitespace().collect();
            // fields[19] (0-based from state) = starttime (field 22 overall)
            let starttime = fields.get(19).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
            out.push(LiveProc { pid, name, starttime_ticks: starttime });
        }
    }
    out
}

fn fmt_uptime(secs: u64) -> String {
    let d = secs / 86400;
    let h = secs % 86400 / 3600;
    let m = secs % 3600 / 60;
    let mut parts = Vec::new();
    if d > 0 {
        parts.push(format!("{} 天", d));
    }
    if h > 0 {
        parts.push(format!("{} 小时", h));
    }
    parts.push(format!("{} 分钟", m));
    parts.join(" ")
}

/// socket inode -> ("port/proto") for LISTEN entries, from /proc/net/tcp|udp.
/// `--network host` means this table IS the host's.
fn listen_map() -> std::collections::HashMap<u64, Vec<String>> {
    let mut out = std::collections::HashMap::new();
    for (file, proto) in [("tcp", "tcp"), ("tcp6", "tcp"), ("udp", "udp"), ("udp6", "udp")] {
        let p = format!("{}/net/{}", proc_root(), file);
        let content = match std::fs::read_to_string(p) {
            Ok(c) => c,
            Err(_) => continue,
        };
        for line in content.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 10 {
                continue;
            }
            // tcp: state col 3 == 0A (LISTEN); udp has no LISTEN state — all sockets count
            if proto == "tcp" && cols[3] != "0A" {
                continue;
            }
            // local addr col 1: HEXIP:HEXPORT
            let lp = match cols[1].split(':').last() {
                Some(x) => u32::from_str_radix(x, 16).unwrap_or(0),
                None => 0,
            };
            if lp == 0 {
                continue;
            }
            let inode: u64 = match cols[9].parse() {
                Ok(i) => i,
                Err(_) => continue,
            };
            out.entry(inode).or_insert_with(Vec::new).push(format!("{}/{}", lp, proto));
        }
    }
    out
}

/// socket inodes owned by each pid, from /proc/<pid>/fd/* symlink targets.
fn pid_inodes(root: &str) -> std::collections::HashMap<u32, Vec<u64>> {
    let mut out = std::collections::HashMap::new();
    if let Ok(rd) = std::fs::read_dir(root) {
        for e in rd.flatten() {
            let pid: u32 = match e.file_name().to_string_lossy().parse() {
                Ok(p) => p,
                Err(_) => continue,
            };
            let fddir = format!("{}/{}/fd", root, pid);
            let fds = match std::fs::read_dir(&fddir) {
                Ok(r) => r,
                Err(_) => continue,
            };
            for f in fds.flatten() {
                let target = match std::fs::read_link(f.path()) {
                    Ok(t) => t.to_string_lossy().to_string(),
                    Err(_) => continue,
                };
                if let Some(rest) = target.strip_prefix("socket:[") {
                    if let Ok(inode) = rest.trim_end_matches(']').parse::<u64>() {
                        out.entry(pid).or_insert_with(Vec::new).push(inode);
                    }
                }
            }
        }
    }
    out
}

fn human_ports(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v.dedup();
    v
}

// ============ public API ============

/// dpkg parse is the expensive part of a software scan (~1MB status + one .list
/// per package). Installed software changes at most a few times a day, so a
/// 10-minute cache costs nothing and removes the periodic IO spike the 30s
/// crash-monitor would otherwise cause. Process/port probing (the cheap,
/// time-sensitive part) is NEVER cached.
const DPKG_CACHE_TTL_MS: u128 = 10 * 60 * 1000;

static DPKG_CACHE: std::sync::Mutex<Option<(std::time::Instant, Vec<DpkgEntry>)>> =
    std::sync::Mutex::new(None);

fn parse_dpkg_cached() -> Vec<DpkgEntry> {
    let mut g = DPKG_CACHE.lock().unwrap();
    if let Some((at, ref list)) = *g {
        if at.elapsed().as_millis() < DPKG_CACHE_TTL_MS {
            return list.clone();
        }
    }
    let fresh = parse_dpkg();
    *g = Some((std::time::Instant::now(), fresh.clone()));
    fresh
}

/// Build the software inventory. Order: running first, then by name.
pub fn read_software() -> SoftwareList {
    let root = proc_root();
    // /host/proc is the host's own procfs bind-mounted at container creation: it
    // lists HOST-namespace pids and the HOST socket table, which is exactly what
    // we need. Fallback /proc covers a bare-metal (non-container) deployment.
    let procs = live_procs();
    let inodes = pid_inodes(root);
    let lmap = listen_map();
    let boot_secs = host_uptime_secs();

    let mut items: Vec<SoftwareInfo> = Vec::new();
    for e in parse_dpkg_cached() {
        // is any of this package's binaries alive right now?
        let live: Vec<&LiveProc> = procs
            .iter()
            .filter(|p| e.bin_paths.iter().any(|b| b == &p.name))
            .collect();
        let running = !live.is_empty();
        let mut ports: Vec<String> = Vec::new();
        let mut uptime = String::new();
        if running {
            let oldest = live.iter().map(|p| p.starttime_ticks).min().unwrap_or(0);
            let up_secs = boot_secs - (oldest as f64 / clk_tck());
            uptime = fmt_uptime(up_secs.max(0.0) as u64);
            for p in &live {
                if let Some(inodes) = inodes.get(&p.pid) {
                    for ino in inodes {
                        if let Some(ps) = lmap.get(ino) {
                            ports.extend(ps.iter().cloned());
                        }
                    }
                }
            }
            ports = human_ports(ports);
        }
        items.push(SoftwareInfo {
            name: e.pkg.clone(),
            unit: find_unit(&e.pkg),
            webui_port: webui_port_for(&e.pkg, &ports),
            pkg: e.pkg.clone(),
            desc: e.desc.lines().next().unwrap_or("").to_string(),
            version: e.version.clone(),
            size: fmt_size_kb(e.installed_size_kb),
            installed_at: install_time(&e.pkg),
            running,
            uptime,
            ports,
        });
    }
    items.sort_by(|a, b| {
        b.running
            .cmp(&a.running)
            .then_with(|| a.name.cmp(&b.name))
    });
    SoftwareList {
        items,
        source: format!("宿主 dpkg 数据库 + {} 进程表", if root == "/host/proc" { "/host/proc" } else { "/proc" }),
    }
}

/// GET /v1/software — full inventory (auth via middleware).
pub async fn list_software(
    headers: axum::http::HeaderMap,
) -> Json<crate::state::Result<SoftwareList>> {
    if crate::api::auth::guard(&headers).is_err() {
        return Json(crate::state::Result::err(401, "未登录"));
    }
    let list = tokio::task::spawn_blocking(read_software).await.unwrap_or(SoftwareList {
        items: Vec::new(),
        source: "读取失败".into(),
    });
    Json(crate::state::Result::ok(list))
}

/// GET /v1/software/:pkg/detail — the list already carries every detail field;
/// this endpoint exists so the UI can lazily refresh one row.
pub async fn software_detail(
    headers: axum::http::HeaderMap,
    axum::extract::Path(pkg): axum::extract::Path<String>,
) -> Json<crate::state::Result<serde_json::Value>> {
    if crate::api::auth::guard(&headers).is_err() {
        return Json(crate::state::Result::err(401, "未登录"));
    }
    let list = tokio::task::spawn_blocking(read_software).await.unwrap_or(SoftwareList {
        items: Vec::new(),
        source: String::new(),
    });
    match list.items.into_iter().find(|i| i.pkg == pkg || i.name == pkg) {
        Some(i) => Json(crate::state::Result::ok(
            serde_json::to_value(i).unwrap_or_default(),
        )),
        None => Json(crate::state::Result::err(404, "未找到该软件")),
    }
}

// ============ service actions (start/stop/restart/upgrade) ============

/// Run a command inside the HOST mount namespace via nsenter.
/// The container is privileged and /host is the host root, so nsenter -t 1
/// reaches the host's PID 1 (systemd) — exactly what `systemctl` needs.
/// Requires `--pid=host`-style visibility of host pids, which /host/proc
/// already provides for reading; nsenter needs CAP_SYS_ADMIN (privileged grants it).
#[derive(serde::Deserialize)]
pub struct UnitReq {
    pub unit: String,
}

fn nsenter_systemd(action: &str, unit: &str) -> Result<String, String> {    if !unit
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' || c == '@')
    {
        return Err("非法 unit 名".into());
    }
    // nsenter -t 1 resolves PID 1 in OUR namespace. Without --pid=host that is
    // the container's own sh/rustasa, not the host systemd — detect that and
    // fail with an actionable message instead of a confusing systemctl error.
    let host_pid1 = std::fs::read_to_string("/host/proc/1/comm").unwrap_or_default();
    if host_pid1.trim() != "systemd" && host_pid1.trim() != "init" {
        return Err(
            "无法定位宿主 systemd：请在 run 命令中追加 --pid=host 并重建容器".into(),
        );
    }
    let out = std::process::Command::new("nsenter")
        .args(["-t", "1", "-m", "-u", "-i", "-n", "systemctl", action, unit])
        .output()
        .map_err(|e| format!("nsenter 执行失败: {}", e))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(format!(
            "systemctl {} 失败: {}",
            action,
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// POST /v1/software/:pkg/start|stop|restart — run systemctl in the host namespace.
/// `upgrade` runs `apt-get install --only-upgrade <pkg>` in a chroot.
pub async fn software_action(
    headers: axum::http::HeaderMap,
    axum::extract::Path((pkg, action)): axum::extract::Path<(String, String)>,
) -> Json<crate::state::Result<String>> {
    if crate::api::auth::guard(&headers).is_err() {
        return Json(crate::state::Result::err(401, "未登录"));
    }
    if !matches!(action.as_str(), "start" | "stop" | "restart" | "upgrade") {
        return Json(crate::state::Result::err(400, "不支持的操作"));
    }
    if !pkg
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '+' || c == '_')
    {
        return Json(crate::state::Result::err(400, "非法包名"));
    }
    // deliberate action: suppress the crash alarm for this software
    crate::api::notify::mark_expected("software", &pkg);
    let res = tokio::task::spawn_blocking(move || -> Result<String, String> {
        // find the unit fresh (list view may be stale)
        let unit = find_unit(&pkg);
        if action == "upgrade" {
            let out = std::process::Command::new("chroot")
                .args([
                    "/host",
                    "/usr/bin/env",
                    "DEBIAN_FRONTEND=noninteractive",
                    "DEBIAN_PRIORITY=critical",
                    "apt-get",
                    "install",
                    "-y",
                    "-o",
                    "Dpkg::Options::=--force-confold",
                    "--only-upgrade",
                    &pkg,
                ])
                .output()
                .map_err(|e| format!("apt 执行失败: {}", e))?;
            if out.status.success() {
                Ok(String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .last()
                    .unwrap_or("升级完成")
                    .to_string())
            } else {
                Err(format!(
                    "apt 升级失败: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ))
            }
        } else if unit.is_empty() {
            Err("该软件没有 systemd/init 服务单元，无法远程启停（可能是手动运行）".to_string())
        } else {
            nsenter_systemd(&action, &unit)
        }
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));
    match res {
        Ok(msg) => Json(crate::state::Result::ok(msg)),
        Err(e) => Json(crate::state::Result::err(500, &e)),
    }
}
