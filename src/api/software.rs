//! Software inventory panel (applications only since v0.10.2).
//!
//! Philosophy: a managed-app dashboard. It shows APPLICATIONS installed on the
//! HOST (the dpkg world) — their state, actions (start/stop/restart/upgrade/
//! backup-config/uninstall) and nothing more. Docker containers are a separate
//! world and never appear here; OS plumbing (bash, apt, libraries) is filtered
//! out by is_user_app().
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

// ============ app-vs-system-package classification ============
//
// Goal (v0.10.2): show APPLICATIONS the user installed (qBittorrent, Syncthing,
// Jellyfin…), hide OS plumbing (bash, apt, coreutils…). Three signals, cheapest
// first — everything is pure file reads on already-parsed dpkg data:
//
// 1. SYSTEM_BLACKLIST — known OS infrastructure, always hidden. Prefix "!" means
//    "hide even if it has a unit/whitelist hit" (the truly core packages).
// 2. APP_WHITELIST — common NAS/home-server apps; shown even without a unit.
// 3. has a systemd/init unit file — any package that ships a service is
//    user-facing enough to manage, so it passes.
// Everything else (CLI tools with neither signal) is hidden.
const SYSTEM_BLACKLIST: &[&str] = &[
    // core system
    "!bash", "!dash", "!coreutils", "!dpkg", "!apt", "!apt-utils", "!aptitude",
    "!systemd", "!systemd-sysv", "!udev", "!dbus", "!util-linux", "!init",
    "!login", "!passwd", "!e2fsprogs", "!glibc", "!libc6", "!gcc", "!g++",
    "!make", "!perl", "!python3", "!python3-minimal", "!ruby", "!tar", "!gzip",
    "!xz-utils", "!bzip2", "!zstd", "!cpio", "!findutils", "!grep", "!sed",
    "!gawk", "!mawk", "!diffutils", "!patch", "!less", "!procps", "!psmisc",
    "!net-tools", "!iproute2", "!iputils-ping", "!traceroute", "!curl", "!wget",
    "!openssh-client", "!ca-certificates", "!openssl", "!gnupg", "!gpgv",
    "!sudo", "!logrotate", "!rsyslog", "!cron", "!anacron", "!at", "!lsof",
    "!strace", "!htop", "!vim", "!vim-tiny", "!nano", "!file", "!hostname",
    "!adduser", "!sysvinit-utils", "!startpar", "!lsb-base",
    "!init-system-helpers", "!debconf", "!debianutils", "!sysv-rc", "!insserv",
    "!kmod", "!mount", "!fdisk", "!parted", "!hdparm", "!smartmontools",
    "!nvme-cli", "!ifupdown", "!isc-dhcp-client", "!netbase", "!rdate",
    // runtimes / shells users rarely mean when they say "软件"
    "php*-cli", "php*-common", "php*-fpm", "perl-base", "python3-apt",
    "python3-dbus", "python3-gi", "nodejs", "openjdk-*", "default-jre",
    "default-jdk", "openjdk-*-jre", "openjdk-*-headless",
    // families by suffix
    "*-dev", "*-dbg", "*-doc", "*-examples", "*-l10n", "*-locale",
];
const APP_WHITELIST: &[&str] = &[
    "qbittorrent-nox", "qbittorrent", "transmission-daemon", "transmission-cli",
    "syncthing", "jellyfin", "jellyfin-server", "emby-server", "plexmediaserver",
    "minidlna", "readymediaproxy", "aria2", "nzbget", "sabnzbdplus",
    "sonarr", "radarr", "prowlarr", "lidarr", "bazarr", "jackett",
    "navidrome", "airsonic", "gonic", "koel", "komga", "calibre-web", "kavita",
    "nextcloud", "owncloud", "seafile", "filebrowser", "minio",
    "gitea", "forgejo", "gitlab", "woodpecker", "drone",
    "vaultwarden", "bitwarden", "nzbhydra2", "overseerr", "jellyseerr",
    "tautulli", "uptime-kuma", "homeassistant", "homebridge", "zigbee2mqtt",
    "node-red", "grafana", "prometheus", "influxdb", "loki", "cockpit",
    "webmin", "cockpit-*", "zfsutils-linux", "mergerfs", "snapraid",
    "samba", "samba-common-bin", "nfs-kernel-server", "proftpd-basic",
    "vsftpd", "pure-ftpd", "nginx", "apache2", "caddy", "lighttpd",
    "mariadb-server", "postgresql", "redis-server", "memcached",
    "frp", "rathole", "n2n", "wireguard", "tailscale", "zerotier-one",
    "openvpn", "xmrig", "fluent-bit", "netdata", "glances", "vnstat",
];

/// glob-ish match supporting `*` anywhere (prefix / infix / suffix) and an
/// optional `!` hard-hide marker that is stripped BEFORE matching (it is a
/// blacklist-lane flag, not part of the package name).
fn glob_match(pattern: &str, name: &str) -> bool {
    let pattern = pattern.strip_prefix('!').unwrap_or(pattern);
    match pattern.split_once('*') {
        None => pattern == name,
        Some((pre, suf)) => {
            name.len() >= pre.len() + suf.len()
                && name.starts_with(pre)
                && name.ends_with(suf)
        }
    }
}

fn list_matches(list: &[&str], name: &str) -> bool {
    list.iter().any(|p| glob_match(p, name))
}

/// Should this package show in the software panel?
fn is_user_app(pkg: &str, has_unit: bool) -> bool {
    // hard-hide: OS core, even if something else matched
    if list_matches(SYSTEM_BLACKLIST, pkg) {
        return false;
    }
    if list_matches(APP_WHITELIST, pkg) {
        return true;
    }
    // generic families that indicate a user-facing service
    if pkg.ends_with("-server") || pkg.ends_with("-daemon") {
        return true;
    }
    has_unit
}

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
        // dpkg status: "Status: install ok installed" — accept only fully installed.
        // The old blanket `!pkg.starts_with("lib")` ban ate real applications
        // (libreoffice, lm-sensors, libvirt-daemon…). True library packages have
        // no /usr/bin binary and are dropped by the bins.is_empty() check below;
        // the v0.10.2 is_user_app() filter does the final curation.
        let keep = *status == "install ok installed"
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
                    // A template unit ("syncthing@.service") cannot be
                    // started directly — it needs an instance name. Report ""
                    // so the UI hides start/stop instead of showing a button
                    // that always fails.
                    if short.ends_with('@') {
                        return String::new();
                    }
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
        // v0.10.2 app-filter: hide OS plumbing, show applications. Unit lookup
        // happens first so the filter can use it.
        let unit = find_unit(&e.pkg);
        if !is_user_app(&e.pkg, !unit.is_empty()) {
            continue;
        }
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
            unit,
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

fn nsenter_systemd(action: &str, unit: &str) -> Result<String, String> {
    if !unit
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' || c == '@')
    {
        return Err("非法 unit 名".into());
    }
    // nsenter -t 1 resolves PID 1 in OUR pid namespace. With --pid=host that IS
    // the host systemd; without it, it's our own sh/rustasa. The correct probe
    // is therefore OUR /proc/1/comm (same namespace nsenter will target) — the
    // old /host/proc/1/comm read the HOST side and passed the guard even when
    // --pid=host was missing, leaving a confusing systemctl failure downstream.
    let pid1 = std::fs::read_to_string("/proc/1/comm").unwrap_or_default();
    match pid1.trim() {
        "systemd" | "init" => {}
        _ => {
            return Err(
                "无法定位宿主 systemd：请在 run 命令中追加 --pid=host 并重建容器".into(),
            )
        }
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
/// `backup-config` snapshots config files (never data) into the rustasa volume.
/// `uninstall` apt-purges the package, KEEPING data/config on disk.
pub async fn software_action(
    headers: axum::http::HeaderMap,
    axum::extract::Path((pkg, action)): axum::extract::Path<(String, String)>,
) -> Json<crate::state::Result<String>> {
    if crate::api::auth::guard(&headers).is_err() {
        return Json(crate::state::Result::err(401, "未登录"));
    }
    if !matches!(
        action.as_str(),
        "start" | "stop" | "restart" | "upgrade" | "backup-config" | "uninstall"
    ) {
        return Json(crate::state::Result::err(400, "不支持的操作"));
    }
    if !pkg
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '+' || c == '_')
    {
        return Json(crate::state::Result::err(400, "非法包名"));
    }
    // deliberate action: suppress the crash alarm for this software.
    // Long operations (apt upgrade/purge easily exceed 90s) get a 600s window —
    // with the default 90s the service restart at the end of a slow upgrade
    // landed OUTSIDE the grace period and raised a false "意外停止" alarm.
    if matches!(action.as_str(), "upgrade" | "uninstall") {
        crate::api::notify::mark_expected_for("software", &pkg, 600);
    } else {
        crate::api::notify::mark_expected("software", &pkg);
    }
    let res = tokio::task::spawn_blocking(move || -> Result<String, String> {
        // find the unit fresh (list view may be stale)
        let unit = find_unit(&pkg);
        if action == "backup-config" {
            backup_software_config(&pkg, &unit)
        } else if action == "uninstall" {
            uninstall_software(&pkg, &unit)
        } else if action == "upgrade" {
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

// ============ backup-config & uninstall (v0.10.2) ============

/// Where software backups land (inside the rustasa data volume → survives
/// container rebuilds, excluded from the zip download root by being nested).
const SW_BACKUP_DIR: &str = "/var/lib/rustasa/backups/software";

/// Well-known config roots (kept for documentation; file selection actually
/// walks the package's dpkg .list, which is cheaper and exact).
const _CONFIG_DIRS: [&str; 4] = [
    "/host/etc",
    "/host/var/lib", // only small conf files picked below, never whole dirs
    "/etc",
    "/var/lib",
];
/// hard size cap per config file (a "config" bigger than this is data by definition)
const CONFIG_FILE_CAP: u64 = 512 * 1024;
/// total cap for one package's backup archive
const BACKUP_TOTAL_CAP: u64 = 16 * 1024 * 1024;

/// Collect config files belonging to a package from its dpkg .list: files under
/// /etc, plus the package's conf under /var/lib/<pkg> *when tiny* — everything
/// else (media, downloads, databases) is data and is skipped.
fn collect_config_paths(pkg: &str, unit: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let list = std::fs::read_to_string(format!("/host/var/lib/dpkg/info/{}.list", pkg))
        .or_else(|_| std::fs::read_to_string(format!("/var/lib/dpkg/info/{}.list", pkg)))
        .unwrap_or_default();
    for line in list.lines() {
        let l = line.trim().trim_start_matches("/host");
        if l.is_empty() {
            continue;
        }
        let keep = l.starts_with("/etc/")
            || l.ends_with(".conf")
            || l.ends_with(".cfg")
            || l.ends_with(".service")
            || l.starts_with("/etc/default/")
            || l.starts_with("/etc/init.d/");
        if !keep {
            continue;
        }
        let host_path = format!("/host{}", l);
        let p = if std::path::Path::new(&host_path).is_file() { host_path } else { l.to_string() };
        if std::path::Path::new(&p).is_file() {
            out.push(p);
        }
    }
    // unit file itself (might live outside the package list, e.g. drop-ins)
    if !unit.is_empty() {
        let short = unit.trim_end_matches(".service");
        for dir in [
            "/host/etc/systemd/system",
            "/host/lib/systemd/system",
            "/host/usr/lib/systemd/system",
            "/etc/systemd/system",
        ] {
            let p = format!("{}/{}.service", dir, short);
            if std::path::Path::new(&p).is_file() {
                out.push(p);
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Build a tiny tar-like JSON bundle (files ≤512KB each, ≤16MB total): simplest
/// lossless container without shelling out to tar/zip. Human-readable.
fn backup_software_config(pkg: &str, unit: &str) -> Result<String, String> {
    std::fs::create_dir_all(SW_BACKUP_DIR).map_err(|e| format!("创建备份目录失败: {}", e))?;
    let paths = collect_config_paths(pkg, unit);
    if paths.is_empty() {
        return Err("未找到该软件的配置文件（可能纯数据型软件，无需备份）".into());
    }
    let mut files: Vec<serde_json::Value> = Vec::new();
    let mut total: u64 = 0;
    for p in &paths {
        if total >= BACKUP_TOTAL_CAP {
            break;
        }
        let md = match std::fs::metadata(p) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if !md.is_file() || md.len() > CONFIG_FILE_CAP {
            continue;
        }
        if total + md.len() > BACKUP_TOTAL_CAP {
            continue;
        }
        if let Ok(content) = std::fs::read(p) {
            total += md.len();
            files.push(serde_json::json!({
                "path": p.trim_start_matches("/host"),
                "content_base64": base64_encode(&content),
            }));
        }
    }
    if files.is_empty() {
        return Err("配置文件均超出大小上限，未生成备份".into());
    }
    let ts = crate::api::notify::now_secs();
    let path = format!("{}/{}-{}.json", SW_BACKUP_DIR, pkg, ts);
    let json = serde_json::json!({
        "pkg": pkg,
        "unit": unit,
        "created": ts,
        "files": files,
    });
    std::fs::write(&path, serde_json::to_string(&json).unwrap_or_default())
        .map_err(|e| format!("写入备份失败: {}", e))?;
    Ok(format!("{} 个配置文件 → {}", files.len(), path))
}

fn b64_table() -> &'static [u8; 64] {
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
}

fn base64_encode(data: &[u8]) -> String {
    let t = b64_table();
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for ch in data.chunks(3) {
        let b = [
            ch[0],
            *ch.get(1).unwrap_or(&0),
            *ch.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(t[(n >> 18) as usize & 63] as char);
        out.push(t[(n >> 12) as usize & 63] as char);
        out.push(if ch.len() > 1 { t[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if ch.len() > 2 { t[n as usize & 63] as char } else { '=' });
    }
    out
}

/// apt-get purge the package. Data safety: dpkg purge removes files the
/// package OWNS (its .list) — that CAN include /var/lib/<pkg> itself for
/// packages that ship their data dir in the list. So we move the data dir
/// aside BEFORE purging when it exists, and report exactly where it went.
/// (The old "purge never deletes data" claim was wrong — see review B7.)
fn uninstall_software(pkg: &str, unit: &str) -> Result<String, String> {
    // stop the service first so files aren't mid-write during removal
    if !unit.is_empty() {
        let _ = nsenter_systemd("stop", unit);
    }
    // snapshot configs (≤ caps) so "卸载了但配置还在" is always true
    let backup_note = backup_software_config(pkg, unit).unwrap_or_else(|e| format!("配置备份跳过：{}", e));
    // move the data dir out of dpkg's reach BEFORE purge (mv within the same
    // filesystem is instant regardless of size — no copy, no SSD wear)
    let data_dir = format!("/host/var/lib/{}", pkg);
    let data_note = if std::path::Path::new(&data_dir).is_dir() {
        let rescue = format!("/var/lib/rustasa/uninstall-data/{}-{}", pkg, crate::api::notify::now_secs());
        let host_rescue = format!("/host{}", rescue);
        if std::fs::create_dir_all(std::path::Path::new(&host_rescue).parent().unwrap())
            .is_ok()
        {
            match std::fs::rename(&data_dir, &host_rescue) {
                Ok(()) => format!(
                    "数据目录已转移保留：{} （容器内路径 /host{}，宿主机实际路径 {}）",
                    rescue, rescue, rescue
                ),
                Err(_) => {
                    // cross-device? keep dir in place and warn honestly
                    format!("注意：数据目录 /var/lib/{} 无法转移（跨文件系统），purge 可能删除包内数据文件，请手动检查", pkg)
                }
            }
        } else {
            format!("注意：无法创建救援目录 /var/lib/rustasa/uninstall-data/，数据目录 /var/lib/{} 未转移，请手动检查", pkg)
        }
    } else {
        "该包没有 /var/lib 数据目录；包清单之外的用户数据本来就不会被删".into()
    };
    let out = std::process::Command::new("chroot")
        .args([
            "/host",
            "/usr/bin/env",
            "DEBIAN_FRONTEND=noninteractive",
            "apt-get",
            "purge",
            "-y",
            "-o",
            "Dpkg::Options::=--force-confold",
            pkg,
        ])
        .output()
        .map_err(|e| format!("apt 执行失败: {}", e))?;
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if !out.status.success() {
        return Err(format!(
            "apt 卸载失败: {}",
            all.lines().filter(|l| !l.trim().is_empty()).next_back().unwrap_or("未知错误")
        ));
    }
    // final summary FIRST (borrows backup_note), then move it into the Vec —
    // one String, zero clones, no E0382 (moved at line 1017 before, reused at 1022)
    let summary = format!("已卸载 {}；{}", pkg, backup_note);
    crate::api::notify::push_info(
        &format!("{} 已卸载", pkg),
        vec![
            backup_note,
            data_note,
            "服务单元已停止并随包移除；如需恢复请重新安装".into(),
        ],
    );
    Ok(summary)
}
