use crate::state::Result as CasaResult;
use axum::{
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    extract::Query,
    response::Response,
    Json,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// One temperature sample: (unix_ts_secs, cpu_temp Option).
#[derive(Clone, Debug)]
pub struct TempPoint {
    pub ts: i64,
    pub cpu: Option<f64>,
}

/// CPU temperature history: in-memory ring buffer, 600 points @ 12s = 2 hours.
/// NEVER persisted to disk / logs / database (privacy + zero-wear on SD/eMMC).
pub struct TempHistory {
    inner: std::sync::Mutex<TempInner>,
}

struct TempInner {
    buf: Vec<TempPoint>,
    pos: usize, // next write slot (ring head)
    len: usize,
}

const TEMP_CAP: usize = 600;
const TEMP_INTERVAL_SECS: u64 = 12;

impl TempHistory {
    fn new() -> Self {
        TempHistory {
            inner: std::sync::Mutex::new(TempInner {
                buf: Vec::with_capacity(TEMP_CAP),
                pos: 0,
                len: 0,
            }),
        }
    }
    fn push(&self, p: TempPoint) {
        let mut g = self.inner.lock().unwrap();
        let slot = g.pos;
        if g.buf.len() < TEMP_CAP {
            g.buf.push(p);
        } else {
            g.buf[slot] = p;
        }
        g.pos = (slot + 1) % TEMP_CAP;
        g.len = g.buf.len().min(TEMP_CAP);
    }
    /// Chronological snapshot (oldest first).
    fn snapshot(&self) -> Vec<TempPoint> {
        let g = self.inner.lock().unwrap();
        if g.len < TEMP_CAP {
            g.buf[..g.len].to_vec()
        } else {
            let mut out = Vec::with_capacity(TEMP_CAP);
            out.extend_from_slice(&g.buf[g.pos..]);
            out.extend_from_slice(&g.buf[..g.pos]);
            out
        }
    }
}

pub static TEMP_HIST: std::sync::OnceLock<TempHistory> = std::sync::OnceLock::new();

pub fn temp_hist() -> &'static TempHistory {
    TEMP_HIST.get_or_init(TempHistory::new)
}

/// Background sampler: every 12s read temps into the ring buffer. No I/O beyond reads.
pub async fn temperature_task() {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(TEMP_INTERVAL_SECS));
    loop {
        tick.tick().await;
        let cpu = tokio::task::spawn_blocking(read_cpu_temp).await.ok().flatten();
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        temp_hist().push(TempPoint { ts, cpu });
    }
}

/// GET /api/temperature/stream — SSE: replay 2h history on connect, then emit
/// new points as they land in the ring buffer. Missing sensors → nulls; never crashes.
pub async fn temperature_stream() -> axum::response::Response {
    use axum::response::sse::{Event, KeepAlive, Sse};
    use axum::response::IntoResponse;
    use std::convert::Infallible;

    #[derive(serde::Serialize)]
    struct PointDto {
        ts: i64,
        #[serde(skip_serializing_if = "Option::is_none")]
        cpu: Option<f64>,
    }
    fn render(p: &TempPoint) -> String {
        let dto = PointDto { ts: p.ts, cpu: p.cpu };
        serde_json::to_string(&dto).unwrap_or_default()
    }

    use futures::StreamExt;
    // unfold state = last ts already sent. Each iteration emits every point newer
    // than last_ts (first iteration = full 2h replay), then sleeps one interval.
    let stream = futures::stream::unfold(0i64, |last_ts| async move {
        let pts = temp_hist().snapshot();
        let mut newest = last_ts;
        let mut evs: Vec<Result<Event, Infallible>> = Vec::with_capacity(pts.len());
        for p in &pts {
            if p.ts > last_ts {
                if p.ts > newest {
                    newest = p.ts;
                }
                evs.push(Ok(Event::default().event("point").data(render(p))));
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(TEMP_INTERVAL_SECS)).await;
        Some((evs, newest))
    })
    .flat_map(futures::stream::iter);

    Sse::new(stream).keep_alive(KeepAlive::default()).into_response()
}
#[derive(Serialize)]
pub struct DiskInfo {
    pub path: String,
    pub total: u64,
    pub used: u64,
    pub free: u64,
    pub percent: f64,
}


#[derive(Serialize)]
pub struct NetInfo {
    pub rx_kbs: f64,
    pub tx_kbs: f64,
}

/// Per-interface throughput (stateful delta sampling).
#[derive(Serialize, Clone)]
pub struct IfInfo {
    pub name: String,
    pub rx_kbps: f64,
    pub tx_kbps: f64,
    /// lifetime totals in bytes (for the details panel)
    pub rx_total: u64,
    pub tx_total: u64,
}

/// Per-process CPU/RAM usage (aggregated from /proc, top N by metric).
#[derive(Serialize, Clone)]
pub struct ProcInfo {
    pub pid: u32,
    pub name: String,
    pub cpu_percent: f64,
    pub ram_mb: f64,
}

#[derive(Serialize)]
pub struct HardwareInfo {
    pub cpu_percent: f64,
    pub mem_total: u64,
    pub mem_used: u64,
    pub mem_percent: f64,
    pub disk: Vec<DiskInfo>,
    pub net: NetInfo,
    /// CPU temperature in °C (from zone0/hwmon), None if unavailable
    pub cpu_temp: Option<f64>,
    /// per-interface rates, sorted by (rx+tx) desc
    pub ifs: Vec<IfInfo>,
}

/// CPU temperature: prefer hwmon (name containing cpu/k10temp/coretemp), fallback thermal_zone0.
pub fn read_cpu_temp() -> Option<f64> {
    // hwmon candidates
    if let Ok(rd) = std::fs::read_dir("/sys/class/hwmon") {
        let mut candidates: Vec<PathBuf> = Vec::new();
        for e in rd.flatten() {
            let p = e.path();
            let name = std::fs::read_to_string(p.join("name")).unwrap_or_default();
            let lower = name.to_lowercase();
            if lower.contains("cpu") || lower.contains("k10temp") || lower.contains("coretemp")
                || lower.contains("cpu_thermal") || lower.contains("soc_thermal") {
                candidates.push(p);
            }
        }
        for base in candidates {
            if let Ok(td) = std::fs::read_dir(&base) {
                for f in td.flatten() {
                    let fname = f.file_name().to_string_lossy().to_string();
                    if fname.starts_with("temp") && fname.ends_with("_input") {
                        if let Ok(raw) = std::fs::read_to_string(f.path()) {
                            if let Ok(milli) = raw.trim().parse::<f64>() {
                                return Some((milli / 1000.0 * 10.0).round() / 10.0);
                            }
                        }
                    }
                }
            }
        }
    }
    // fallback: thermal zone 0
    if let Ok(raw) = std::fs::read_to_string("/sys/class/thermal/thermal_zone0/temp") {
        if let Ok(milli) = raw.trim().parse::<f64>() {
            return Some((milli / 1000.0 * 10.0).round() / 10.0);
        }
    }
    None
}

fn read_proc_stat() -> (u64, u64) {
    // returns (idle, total) for one sample; caller diffs between samples
    let content = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let line = content.lines().next().unwrap_or("");
    let nums: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|s| s.parse().ok())
        .collect();
    let total: u64 = nums.iter().sum();
    // idle = idle + iowait (nums[3] and nums[4])
    let idle: u64 = nums.get(3).copied().unwrap_or(0) + nums.get(4).copied().unwrap_or(0);
    (idle, total)
}

pub fn read_mem() -> (u64, u64) {
    // /proc/meminfo reports kB; convert to BYTES here so every consumer
    // (HardwareInfo/AboutInfo + the UI's fmtSize) speaks one unit. v0.11.1 and
    // earlier returned raw kB and the UI formatted it as bytes: a 4 GB box
    // displayed "3.7 MB".
    const KB: u64 = 1024;
    let content = std::fs::read_to_string("/host/proc/meminfo")
        .or_else(|_| std::fs::read_to_string("/proc/meminfo"))
        .unwrap_or_default();
    let mut total = 0u64;
    let mut available = 0u64;
    for line in content.lines() {
        if line.starts_with("MemTotal:") {
            total = line.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0) * KB;
        } else if line.starts_with("MemAvailable:") {
            available = line.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0) * KB;
        }
    }
    let used = total.saturating_sub(available);
    (total, used)
}

/// Filesystems that back real storage (vs tmpfs/overlay/bind mounts).
fn is_real_fs(fs: &str) -> bool {
    const REAL: [&str; 10] = [
        "ext2", "ext3", "ext4", "xfs", "btrfs", "f2fs", "zfs", "vfat", "exfat", "ntfs",
    ];
    // ntfs3/ntfs-3g also hit via starts_with("ntfs")
    REAL.contains(&fs) || fs.starts_with("ntfs")
}

/// Read /proc/mounts (host, via /host/proc/mounts) and return the "/host" prefix
/// plus (device, mount_point, fs_type) rows. Mount paths are unescaped.
fn host_mounts() -> (String, Vec<(String, String, String)>) {
    let mounted = std::path::Path::new("/host/proc/mounts").exists();
    let mount_file = if mounted { "/host/proc/mounts" } else { "/proc/mounts" };
    let prefix = if mounted { "/host" } else { "" };
    let content = std::fs::read_to_string(mount_file).unwrap_or_default();
    let mut out = Vec::new();
    for line in content.lines() {
        let mut it = line.split_whitespace();
        let dev = it.next().unwrap_or("").to_string();
        let mnt = it.next().unwrap_or("").to_string();
        let fs = it.next().unwrap_or("").to_string();
        if dev.is_empty() || mnt.is_empty() {
            continue;
        }
        // unescape the octal forms /proc/mounts uses for spaces/tabs/backslash
        let mnt = mnt
            .replace("\\040", " ")
            .replace("\\011", "\t")
            .replace("\\134", "\\");
        out.push((dev, mnt, fs));
    }
    (prefix.to_string(), out)
}

/// Industry-standard disk enumeration:
/// - root partition `/` is the system disk (always first)
/// - other mounts only count when a REAL block-device filesystem (ext4/xfs/btrfs/f2fs/ntfs/vfat...)
/// - tmpfs / devtmpfs / overlay / squashfs / bind mounts (`/dev/xxx[/path]` form added by docker
///   for /etc/hostname etc.) and docker internal volumes are all excluded
/// - one mount point per device (first / shortest path wins)
pub fn read_disk() -> Vec<DiskInfo> {
    let (prefix, rows) = host_mounts();

    let mut out: Vec<DiskInfo> = Vec::new();
    let mut seen_dev: Vec<String> = Vec::new();
    // pass 1: root first
    for (dev, mnt, fs) in rows.iter() {
        if mnt == "/" && dev.starts_with("/dev/") && is_real_fs(fs) {
            let host_mnt = format!("{}{}", prefix, mnt);
            if let Some(di) = disk_info_for(&host_mnt, "/") {
                out.push(di);
            }
            break;
        }
    }
    // pass 2: everything else
    for (dev, mnt, fs) in rows.iter() {
        if mnt == "/" {
            continue;
        }
        // skip pseudo/bind mounts: docker appends [/etc/hostname] style decoration to the device
        if !dev.starts_with("/dev/") || dev.contains('[') || !is_real_fs(fs) {
            continue;
        }
        // docker internal storage (images/containers live on root anyway)
        if mnt.starts_with("/var/lib/docker") || mnt.starts_with("/boot") {
            continue;
        }
        if seen_dev.contains(dev) {
            continue;
        }
        let host_mnt = format!("{}{}", prefix, mnt);
        if let Some(di) = disk_info_for(&host_mnt, mnt) {
            seen_dev.push(dev.clone());
            out.push(di);
        }
    }
    // fallback when /host/proc/mounts is missing entirely: report the mounted root
    if out.is_empty() {
        for p in ["/host"] {
            if std::path::Path::new(p).exists() {
                if let Some(di) = disk_info_for(p, "/") {
                    out.push(di);
                }
            }
        }
    }
    out
}

fn disk_info_for(path: &str, label: &str) -> Option<DiskInfo> {
    unsafe {
        let mut st: libc::statvfs = std::mem::zeroed();
        let c = std::ffi::CString::new(path).ok()?;
        if libc::statvfs(c.as_ptr(), &mut st) != 0 {
            return None;
        }
        let frsize = st.f_frsize as u64;
        let total = st.f_blocks as u64 * frsize;
        let free = st.f_bavail as u64 * frsize;
        let used = total.saturating_sub(st.f_bfree as u64 * frsize);
        let percent = if total == 0 { 0.0 } else { (used as f64 / total as f64) * 100.0 };
        Some(DiskInfo {
            path: label.to_string(),
            total,
            used,
            free,
            percent: (percent * 100.0).round() / 100.0,
        })
    }
}

/// Lifetime rx/tx byte counters per interface.
fn net_bytes() -> Vec<(String, u64, u64)> {
    let mut out = Vec::new();
    let content = std::fs::read_to_string("/proc/net/dev").unwrap_or_default();
    for line in content.lines().skip(2) {
        if let Some(idx) = line.find(':') {
            let ifname = line[..idx].trim().to_string();
            let rest = &line[idx + 1..];
            let mut nums = rest.split_whitespace();
            let rx = nums.next().and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
            // tx bytes = 9th field after the colon; rx bytes already consumed via next() above
            let tx = nums.nth(7).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
            out.push((ifname, rx, tx));
        }
    }
    out
}

/// One snapshot of network counters (global sums + per-interface totals).
#[derive(Clone)]
struct NetSnap {
    ms: u128,
    rx: u64,
    tx: u64,
    ifs: Vec<(String, u64, u64)>,
}

static NET_PREV: std::sync::Mutex<Option<NetSnap>> = std::sync::Mutex::new(None);

fn millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Network rates, stateful: diff against the counters from the previous call.
/// The window equals the caller's polling interval (5s), so no artificial sleep.
/// Returns the global rate plus per-interface rates sorted by total traffic desc.
pub fn read_net_all() -> (NetInfo, Vec<IfInfo>) {
    let ifs_now: Vec<(String, u64, u64)> = net_bytes()
        .into_iter()
        .map(|(name, rx, tx)| (name, rx, tx))
        .collect();
    let rx: u64 = ifs_now.iter().map(|(_, r, _)| r).sum();
    let tx: u64 = ifs_now.iter().map(|(_, _, t)| t).sum();
    let snap = NetSnap { ms: millis(), rx, tx, ifs: ifs_now };

    let mut net = NetInfo { rx_kbs: 0.0, tx_kbs: 0.0 };
    let mut out: Vec<IfInfo> = Vec::new();
    // non-consuming read: with several browsers/tabs polling concurrently, every
    // caller diffs against the same previous snapshot (last writer wins on the
    // store below), so no client ever observes an empty window (zero rates).
    let prev = NET_PREV.lock().unwrap().clone();
    if let Some(p) = prev {
        let dt = (snap.ms as f64 - p.ms as f64) / 1000.0;
        if dt >= 1.0 {
            let dr = snap.rx.saturating_sub(p.rx);
            let dtx = snap.tx.saturating_sub(p.tx);
            net.rx_kbs = (dr as f64 / 1024.0 / dt * 10.0).round() / 10.0;
            net.tx_kbs = (dtx as f64 / 1024.0 / dt * 10.0).round() / 10.0;
            for (name, rt, tt) in snap.ifs.iter() {
                let (pr, pt) = p
                    .ifs
                    .iter()
                    .find(|(n, _, _)| n == name)
                    .map(|(_, r, t)| (*r, *t))
                    .unwrap_or((0, 0));
                out.push(IfInfo {
                    name: name.clone(),
                    rx_kbps: (rt.saturating_sub(pr) as f64 / 1024.0 / dt * 10.0).round() / 10.0,
                    tx_kbps: (tt.saturating_sub(pt) as f64 / 1024.0 / dt * 10.0).round() / 10.0,
                    rx_total: *rt,
                    tx_total: *tt,
                });
            }
            out.sort_by(|a, b| {
                let ka = a.rx_kbps + a.tx_kbps;
                let kb = b.rx_kbps + b.tx_kbps;
                kb.partial_cmp(&ka).unwrap_or(std::cmp::Ordering::Equal)
            });
        }
    }
    if out.is_empty() {
        // first call (or too-short window): totals only, zero rates
        for (name, rt, tt) in snap.ifs.iter() {
            out.push(IfInfo { name: name.clone(), rx_kbps: 0.0, tx_kbps: 0.0, rx_total: *rt, tx_total: *tt });
        }
        out.sort_by(|a, b| (b.rx_total + b.tx_total).cmp(&(a.rx_total + a.tx_total)));
    }
    *NET_PREV.lock().unwrap() = Some(snap);
    (net, out)
}

/// Compute CPU usage percent since process start (approx).
pub fn cpu_percent_measure() -> f64 {
    let (idle1, total1) = read_proc_stat();
    std::thread::sleep(std::time::Duration::from_millis(200));
    let (idle2, total2) = read_proc_stat();
    let dtot = total2.saturating_sub(total1);
    let didle = idle2.saturating_sub(idle1);
    if dtot == 0 {
        return 0.0;
    }
    let busy = dtot.saturating_sub(didle) as f64;
    (busy / dtot as f64) * 100.0
}

/// All sampling happens inside spawn_blocking so we never stall the async
/// runtime; cpu and net samples run concurrently (200ms total, not 400ms).
async fn sample_hardware() -> HardwareInfo {
    let cpu_f = tokio::task::spawn_blocking(cpu_percent_measure);
    let net_f = tokio::task::spawn_blocking(read_net_all);
    let (mem_total, mem_used) = read_mem();
    let (cpu, (net, ifs)) = match tokio::join!(cpu_f, net_f) {
        (Ok(c), Ok(n)) => (c, n),
        (c, n) => (
            c.unwrap_or(0.0),
            n.unwrap_or((NetInfo { rx_kbs: 0.0, tx_kbs: 0.0 }, Vec::new())),
        ),
    };
    let mem_percent = if mem_total == 0 {
        0.0
    } else {
        (mem_used as f64 / mem_total as f64) * 100.0
    };
    // cpu temp: reuse the ring buffer's latest sample (the 12s task already
    // reads sysfs; reading it again here would double the I/O every 5s poll)
    let cpu_temp = temp_hist()
        .snapshot()
        .pop()
        .and_then(|p| p.cpu)
        .or_else(read_cpu_temp);
    HardwareInfo {
        cpu_percent: (cpu * 100.0).round() / 100.0,
        mem_total,
        mem_used,
        mem_percent: (mem_percent * 100.0).round() / 100.0,
        disk: read_disk(),
        net,
        cpu_temp,
        ifs,
    }
}

pub async fn get_hardware() -> Json<CasaResult<HardwareInfo>> {
    Json(CasaResult::ok(sample_hardware().await))
}

/// System identity for the "about" panel (neofetch-style info).
#[derive(Serialize)]
pub struct AboutInfo {
    /// rustasa's own version (compile-time, from CI label/CARGO pkg version)
    pub rustasa_version: String,
    /// distro pretty name from /etc/os-release (PRETTY_NAME)
    pub os: String,
    /// machine architecture (uname -m: aarch64/x86_64/...)
    pub arch: String,
    /// uname -r kernel release
    pub kernel: String,
    /// hardware model (Raspberry Pi / NanoPi etc.), best-effort
    pub device: String,
    /// CPU model name from /proc/cpuinfo
    pub cpu: String,
    /// GPU model (T4 = Mali-T860), best-effort: drm client info / device-tree
    pub gpu: String,
    /// logical core count
    pub ncpu: u32,
    /// current CPU temp (°C), None if unavailable
    pub cpu_temp: Option<f64>,
    /// total RAM in bytes
    pub mem_total: u64,
    /// total swap in bytes
    pub swap_total: u64,
    /// uptime seconds
    pub uptime_secs: u64,
    /// primary host IPv4 (default-route interface), best-effort
    pub host_ip: String,
    /// first global-scope IPv6 (2xxx:/3xxx:), best-effort
    pub host_ip6: String,
    /// docker version string (docker -v), best-effort
    pub docker_version: String,
    /// project homepage
    pub homepage: String,
}

/// Compile-time rustasa version: CI injects RUSTASA_VERSION — the git tag
/// (e.g. v0.10.4) on tag builds, 'latest' on branch builds — via Dockerfile
/// ENV; anything else falls back to the Cargo package version.
fn rustasa_version() -> String {
    let v = match option_env!("RUSTASA_VERSION") {
        Some(v) if !v.is_empty() && v != "dev" && v != "latest" => v.to_string(),
        _ => env!("CARGO_PKG_VERSION").to_string(),
    };
    if v.starts_with('v') { v } else { format!("v{}", v) }
}

/// Public wrapper for the CLI (`rustasa version`) and smoke tests.
pub fn rustasa_version_pub() -> String {
    rustasa_version()
}

fn uptime_secs() -> u64 {
    let content = std::fs::read_to_string("/proc/uptime").unwrap_or_default();
    content
        .split_whitespace()
        .next()
        .and_then(|s| s.parse::<f64>().ok())
        .map(|f| f as u64)
        .unwrap_or(0)
}

/// Best-effort host IP: read /proc/net/route (host mounts), pick the first
/// default-route interface, then query its address via SIOCGIFADDR.
fn host_ip() -> String {
    let route = {
        let host = "/host/proc/net/route";
        let own = "/proc/net/route";
        std::fs::read_to_string(if std::path::Path::new(host).exists() { host } else { own })
            .unwrap_or_default()
    };
    let mut target_if: Option<String> = None;
    for line in route.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        // iface, destination(00000000 = default), gateway, flags, ...
        if cols.len() >= 8 && cols[1] == "00000000" {
            target_if = Some(cols[0].to_string());
            break;
        }
    }
    let ifname = match target_if {
        Some(n) => n,
        None => return String::new(),
    };
    // ioctl SIOCGIFADDR
    #[repr(C)]
    struct IfReq {
        name: [u8; 16],
        addr: IfAddr,
    }
    #[repr(C)]
    union IfAddr {
        sa_family: u16,
        pad: [u8; 22],
        addr_in: SockAddrIn,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SockAddrIn {
        sin_family: u16,
        sin_port: u16,
        sin_addr: u32,
        sin_zero: [u8; 8],
    }
    let mut req = IfReq {
        name: [0u8; 16],
        addr: IfAddr { pad: [0u8; 22] },
    };
    let bytes = ifname.as_bytes();
    if bytes.len() >= 16 {
        return String::new();
    }
    req.name[..bytes.len()].copy_from_slice(bytes);
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0) };
    if fd < 0 {
        return String::new();
    }
    let ret = unsafe { libc::ioctl(fd, 0x8915, &mut req as *mut IfReq) }; // SIOCGIFADDR
    let _ = unsafe { libc::close(fd) };
    if ret != 0 {
        return String::new();
    }
    let a = unsafe { req.addr.addr_in.sin_addr };
    let ip = format!(
        "{}.{}.{}.{}",
        a & 0xff,
        (a >> 8) & 0xff,
        (a >> 16) & 0xff,
        (a >> 24) & 0xff
    );
    ip
}

fn first_line_of(path: &str) -> String {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|c| c.lines().next().map(|s| s.trim().to_string()))
        .unwrap_or_default()
}

/// Host /etc/os-release PRETTY_NAME (read via /host when mounted).
fn os_pretty_name() -> String {
    for p in ["/host/etc/os-release", "/etc/os-release"] {
        if let Ok(content) = std::fs::read_to_string(p) {
            for line in content.lines() {
                if let Some(v) = line.strip_prefix("PRETTY_NAME=") {
                    return v.trim_matches('"').to_string();
                }
            }
        }
    }
    String::new()
}

/// CPU model: first "model name" in /proc/cpuinfo.
fn cpu_model() -> String {
    let content = std::fs::read_to_string("/host/proc/cpuinfo")
        .or_else(|_| std::fs::read_to_string("/proc/cpuinfo"))
        .unwrap_or_default();
    for line in content.lines() {
        if let Some(v) = line.strip_prefix("model name") {
            if let Some(val) = v.trim_start().strip_prefix(':') {
                return val.trim().to_string();
            }
        }
    }
    // ARM boards sometimes lack "model name" — fall back to the cpuinfo model
    for line in content.lines() {
        if let Some(v) = line.strip_prefix("model") {
            if let Some(val) = v.trim_start().strip_prefix(':') {
                return val.trim().to_string();
            }
        }
    }
    String::new()
}

/// Device model: best-effort across vendor paths.
fn device_model() -> String {
    const CANDIDATES: [&str; 5] = [
        "/host/proc/device-tree/model",
        "/proc/device-tree/model",
        "/host/sys/firmware/devicetree/base/model",
        "/sys/firmware/devicetree/base/model",
        "/sys/devices/virtual/dmi/id/product_name",
    ];
    for p in CANDIDATES {
        if let Ok(s) = std::fs::read_to_string(p) {
            let t = s.trim_end_matches('\0').trim().to_string();
            if !t.is_empty() {
                return t;
            }
        }
    }
    String::new()
}

/// Machine architecture from /proc/sys/kernel/arch (host via /host first).
fn uname_arch() -> String {
    let a = first_line_of("/host/proc/sys/kernel/arch");
    if !a.is_empty() {
        return a;
    }
    first_line_of("/proc/sys/kernel/arch")
}

/// GPU model, best-effort (cheap reads only, once per /v1/about call):
/// 1. kernel drm client-info style strings under /sys/class/drm/card*/device
///    vendor/device symlinks (via Modalias is overkill; use driver name)
/// 2. device-tree gpu node compatible string (ARM SBCs: Mali etc.)
/// 3. /proc/fb (framebuffer, e.g. "mali-drm")
fn gpu_model() -> String {
    // device-tree first: "arm,mali-midgard" / "rockchip,rk3399-mali" style
    let dt_dirs = [
        "/host/proc/device-tree",
        "/proc/device-tree",
        "/host/sys/firmware/devicetree/base",
        "/sys/firmware/devicetree/base",
    ];
    for base in dt_dirs {
        // gpu nodes commonly live at gpu@<addr> or mali@<addr>
        if let Ok(rd) = std::fs::read_dir(base) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().to_string();
                if n.starts_with("gpu") || n.starts_with("mali") {
                    if let Ok(c) = std::fs::read_to_string(format!("{}/{}/compatible", base, n)) {
                        let parts: Vec<&str> = c
                            .trim_end_matches('\0')
                            .split('\x00')
                            .filter(|s| !s.is_empty())
                            .collect();
                        if let Some(last) = parts.last() {
                            return last.replace(',', " ");
                        }
                    }
                }
            }
        }
    }
    // drm class: driver name from /sys/class/drm/card0/device/driver symlink
    if let Ok(rd) = std::fs::read_dir("/host/sys/class/drm")
        .or_else(|_| std::fs::read_dir("/sys/class/drm"))
    {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if !n.starts_with("card") || n.contains('-') {
                continue;
            }
            let drv = format!("{}/device/driver", e.path().to_string_lossy());
            if let Ok(t) = std::fs::read_link(&drv) {
                let name = t.to_string_lossy().rsplit('/').next().unwrap_or("").to_string();
                if !name.is_empty() {
                    return name;
                }
            }
        }
    }
    String::new()
}

/// Total swap from /proc/meminfo (bytes).
fn swap_total() -> u64 {
    let content = std::fs::read_to_string("/host/proc/meminfo")
        .or_else(|_| std::fs::read_to_string("/proc/meminfo"))
        .unwrap_or_default();
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("SwapTotal:") {
            return rest.split_whitespace().next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0) * 1024;
        }
    }
    0
}

/// First global-scope IPv6 (2xxx:/3xxx:) for the default-route interface,
/// parsed straight from /proc/net/if_inet6 (no libc dependency).
fn host_ip6() -> String {
    let p = if std::path::Path::new("/host/proc/net/if_inet6").exists() {
        "/host/proc/net/if_inet6"
    } else {
        "/proc/net/if_inet6"
    };
    let content = std::fs::read_to_string(p).unwrap_or_default();
    // iface addr32 addr16.. scope flags ifname per line; scope 00 = global
    for line in content.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 6 || cols[3] != "00" {
            continue;
        }
        // pack 4 words of 8 hex chars into a compressed IPv6 string
        let hex = cols[0];
        let segs: Vec<&str> = (0..4).map(|i| &hex[i * 8..(i + 1) * 8]).collect();
        // re-split each 8-char word into two 4-char groups
        let mut groups: Vec<String> = Vec::with_capacity(8);
        for s in segs {
            groups.push(s[0..4].to_string());
            groups.push(s[4..8].to_string());
        }
        // strip leading zeros
        for g in groups.iter_mut() {
            let t = g.trim_start_matches('0').to_string();
            *g = if t.is_empty() { "0".into() } else { t };
        }
        // :: compression of the longest zero run
        let mut best = (0usize, 0usize);
        let mut i = 0;
        while i < 8 {
            if groups[i] == "0" {
                let mut j = i;
                while j < 8 && groups[j] == "0" { j += 1; }
                if j - i > best.1 { best = (i, j - i); }
                i = j;
            } else { i += 1; }
        }
        let out = if best.1 < 2 {
            groups.join(":")
        } else {
            let head: Vec<String> = groups[..best.0].to_vec();
            let tail: Vec<String> = groups[best.0 + best.1..].to_vec();
            format!("{}::{}", head.join(":"), tail.join(":"))
        };
        return out;
    }
    String::new()
}

/// GET /v1/about — neofetch-style identity info for the About panel.
pub async fn get_about() -> Json<CasaResult<AboutInfo>> {
    let info = tokio::task::spawn_blocking(|| {
        let mut kernel = first_line_of("/host/proc/sys/kernel/osrelease");
        if kernel.is_empty() {
            kernel = first_line_of("/proc/sys/kernel/osrelease");
        }
        // structured client version, with a DIAGNOSTIC placeholder on failure:
        // '-' alone made "CLI missing" indistinguishable from a transient error
        let docker_version = std::process::Command::new("docker")
            .args(["version", "--format", "{{.Client.Version}}"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| format!("Docker {}", String::from_utf8_lossy(&o.stdout).trim()))
            .or_else(|| {
                std::process::Command::new("docker")
                    .arg("-v")
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            })
            .unwrap_or_else(|| {
                if std::path::Path::new("/usr/bin/docker").exists() {
                    "docker CLI 存在但未返回版本".to_string()
                } else {
                    "未检测到 docker CLI".to_string()
                }
            });
        // current cpu temp: reuse the ring buffer's latest point (zero extra reads)
        let cpu_temp = temp_hist()
            .snapshot()
            .pop()
            .and_then(|p| p.cpu)
            .or_else(read_cpu_temp);
        AboutInfo {
            rustasa_version: rustasa_version(),
            os: os_pretty_name(),
            arch: uname_arch(),
            kernel,
            device: device_model(),
            cpu: cpu_model(),
            gpu: gpu_model(),
            ncpu: num_cpus(),
            cpu_temp,
            mem_total: read_mem().0,
            swap_total: swap_total(),
            uptime_secs: uptime_secs(),
            host_ip: host_ip(),
            host_ip6: host_ip6(),
            docker_version,
            homepage: "https://github.com/molodye/rustasa".to_string(),
        }
    })
    .await
    .unwrap_or(AboutInfo {
        rustasa_version: rustasa_version(),
        os: String::new(),
        arch: String::new(),
        kernel: String::new(),
        device: String::new(),
        cpu: String::new(),
        gpu: String::new(),
        ncpu: 1,
        cpu_temp: None,
        mem_total: 0,
        swap_total: 0,
        uptime_secs: 0,
        host_ip: String::new(),
        host_ip6: String::new(),
        docker_version: String::new(),
        homepage: "https://github.com/molodye/rustasa".to_string(),
    });
    Json(CasaResult::ok(info))
}

/// GET /v1/disk-health — SMART health per physical disk (sdX/nvmeX only).
///
/// Disk-life protection is a HARD requirement here:
///   * `-n standby` — never wake a spun-down disk; a sleeping disk reports
///     "in standby" (exit 2) and we surface that as its own state, NOT an error
///   * no polling — values are read only when this endpoint is hit, and cached
///     in-process for 5 minutes so UI refreshes/visits cost at most one smartctl
///     per disk per 5 min. smartctl reads existing drive-maintained registers
///     (<10 ms, no seek activity); it never schedules background scans.
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct DiskHealth {
    pub device: String,      // /dev/nvme0n1
    pub model: String,
    pub state: String,       // ok | warning | failing | standby | unsupported | error
    pub temp: Option<f64>,   // °C
    pub note: String,        // human detail (e.g. "重映射扇区 8" / "剩余寿命 94%")
}

/// What gets persisted to /var/lib/rustasa/disk-health.json so a reboot keeps
/// the last checkup visible without touching the disks.
#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct DiskHealthSnapshot {
    pub checked_at: u64, // unix seconds of the last smartctl pass
    pub disks: Vec<DiskHealth>,
}

const DISK_HEALTH_FILE: &str = "/var/lib/rustasa/disk-health.json";
const DISK_CHECKUP_INTERVAL_SECS: u64 = 30 * 86400; // once a month — user demand

fn disk_cache() -> &'static Mutex<Option<(Instant, DiskHealthSnapshot)>> {
    static CACHE: std::sync::OnceLock<Mutex<Option<(Instant, DiskHealthSnapshot)>>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn load_disk_snapshot() -> Option<DiskHealthSnapshot> {
    let raw = std::fs::read_to_string(DISK_HEALTH_FILE).ok()?;
    serde_json::from_str(&raw).ok()
}

fn save_disk_snapshot(s: &DiskHealthSnapshot) {
    if let Ok(json) = serde_json::to_string(s) {
        if let Err(e) = std::fs::write(DISK_HEALTH_FILE, json) {
            tracing::warn!("disk-health.json 写入失败: {}", e);
        }
    }
}

/// One SMART pass over every physical disk. NEVER call on a timer tighter
/// than the monthly cadence — the whole point is to leave the disks alone.
fn run_disk_checkup() -> DiskHealthSnapshot {
    let disks: Vec<DiskHealth> = list_physical_disks().iter().map(|d| query_disk(d)).collect();
    DiskHealthSnapshot { checked_at: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0), disks }
}

/// Physical disks only: sdX (SATA/USB) + nvmeXn1. Skip zram/loop/mmc boot
/// partitions and removable media (RM=1) — eMMC on the T4 reports "unable to
/// detect device type" and adds nothing but noise.
fn list_physical_disks() -> Vec<String> {
    let out = std::process::Command::new("lsblk")
        .args(["-dn", "-o", "NAME,TYPE,RM"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    out.lines()
        .filter_map(|l| {
            let c: Vec<&str> = l.split_whitespace().collect();
            if c.len() >= 3 && c[1] == "disk" && c[2] != "1"
                && (c[0].starts_with("sd") || c[0].contains("nvme"))
            {
                Some(format!("/dev/{}", c[0]))
            } else {
                None
            }
        })
        .collect()
}

/// smartctl exit code 2 with -n standby = the disk is ASLEEP. Anything else
/// non-zero means a real query failure.
fn query_disk(dev: &str) -> DiskHealth {
    let model;
    let attrs;
    {
        // -H adds the overall-health line for NVMe (bare -A -i omits it on
        // some drives); -n standby never wakes a sleeping disk
        let out = std::process::Command::new("smartctl")
            .args(["-n", "standby", "-H", "-A", "-i", dev])
            .output();
        let out = match out {
            Ok(o) => o,
            Err(_) => return DiskHealth { device: dev.into(), model: String::new(), state: "unsupported".into(), temp: None, note: "smartctl 不可用".into() },
        };
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        model = text
            .lines()
            .find(|l| l.contains("Device Model:") || l.contains("Model Number:"))
            .map(|l| l.split(':').nth(1).unwrap_or("").trim().to_string())
            .unwrap_or_default();
        if out.status.code() == Some(2) {
            return DiskHealth { device: dev.into(), model, state: "standby".into(), temp: None, note: "休眠中（未唤醒）".into() };
        }
        if !out.status.success() {
            return DiskHealth { device: dev.into(), model, state: "unsupported".into(), temp: None, note: "不支持 SMART 或读取失败".into() };
        }
        attrs = text;
    }

    // overall health: both ATA and NVMe print "... self-assessment test result: PASSED"
    let passed = attrs
        .lines()
        .find(|l| l.contains("self-assessment test result:"))
        .and_then(|l| l.split(':').nth(1))
        .map(|v| v.trim().to_uppercase())
        .unwrap_or_default();

    let temp = attrs
        .lines()
        .find_map(|l| {
            // "Temperature: 35 Celsius" (NVMe) / "Current Drive Temperature: 34 C" (ATA)
            if l.contains("Temperature:") && !l.contains("Sensor") && !l.contains("Comp") {
                l.split_whitespace().rev().find_map(|t| t.parse::<f64>().ok())
            } else if l.contains("Current Drive Temperature:") {
                l.split_whitespace().rev().find_map(|t| t.parse::<f64>().ok())
            } else {
                None
            }
        });

    // early-death indicators (ATA: raw value; NVMe: Percentage Used / spare)
    let mut note = String::new();
    let mut state = if passed == "PASSED" { "ok" } else { "failing" };
    let num_after = |label: &str| -> Option<u64> {
        attrs.lines().find(|l| l.contains(label)).and_then(|l| {
            l.split(':').nth(1)?
                .trim()
                .split_whitespace()
                .next()?
                .replace(',', "")
                // NVMe prints "6%" / "100%" — keep only the leading digits
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
                .parse()
                .ok()
        })
    };
    if let Some(v) = num_after("Reallocated_Sector_Ct").or_else(|| num_after("Reallocated_Event_Count")) {
        if v > 0 {
            note = format!("重映射扇区 {}", v);
            state = "warning";
        }
    }
    if let Some(v) = num_after("Current_Pending_Sector") {
        if v > 0 {
            note = format!("{}待定扇区 {}", if note.is_empty() { "" } else { "；" }, v);
            state = "warning";
        }
    }
    if let Some(pct) = num_after("Percentage Used") {
        let life = pct.min(100);
        note = if pct >= 90 { format!("剩余寿命 {}%（即将耗尽）", 100 - life) } else { format!("剩余寿命 {}%", 100 - life) };
        if pct >= 90 { state = "warning"; }
    }
    if let Some(e) = num_after("Media and Data Integrity Errors") {
        if e > 0 {
            note = format!("{}介质错误 {}", if note.is_empty() { "" } else { "；" }, e);
            state = "failing";
        }
    }
    if note.is_empty() {
        note = match state { "ok" => "健康".into(), _ => "详见 smartctl".into() };
    }
    DiskHealth { device: dev.into(), model, state: state.into(), temp, note }
}

/// GET /v1/disk-health — the LAST checkup result from memory/JSON cache.
/// Opening the About page NEVER touches the disks: it reads the in-process
/// cache, falling back to disk-health.json after a reboot. smartctl only runs
/// via the monthly task (spawn_disk_checkup_task) or the explicit
/// POST /v1/disk-health/refresh button.
pub async fn disk_health(
    headers: axum::http::HeaderMap,
) -> Json<crate::state::Result<DiskHealthSnapshot>> {
    if crate::api::auth::guard(&headers).is_err() {
        return Json(crate::state::Result::err(401, "未登录"));
    }
    let snap = tokio::task::spawn_blocking(|| {
        let cache = disk_cache().lock().unwrap_or_else(|e| e.into_inner());
        match cache.as_ref() {
            Some((_, s)) => s.clone(),
            // cold process + no persisted snapshot: report an empty list
            // rather than poking the disks on page view
            None => DiskHealthSnapshot { checked_at: 0, disks: Vec::new() },
        }
    })
    .await
    .unwrap_or(DiskHealthSnapshot { checked_at: 0, disks: Vec::new() });
    Json(crate::state::Result::ok(snap))
}

/// POST /v1/disk-health/refresh — the explicit "check now" button. Runs one
/// smartctl pass (-n standby: sleeping disks report standby and stay asleep)
/// and persists the snapshot.
pub async fn disk_health_refresh(
    headers: axum::http::HeaderMap,
) -> Json<crate::state::Result<DiskHealthSnapshot>> {
    if crate::api::auth::guard(&headers).is_err() {
        return Json(crate::state::Result::err(401, "未登录"));
    }
    let snap = tokio::task::spawn_blocking(|| {
        let s = run_disk_checkup();
        save_disk_snapshot(&s);
        let mut cache = disk_cache().lock().unwrap_or_else(|e| e.into_inner());
        *cache = Some((Instant::now(), s.clone()));
        s
    })
    .await
    .unwrap_or(DiskHealthSnapshot { checked_at: 0, disks: Vec::new() });
    Json(crate::state::Result::ok(snap))
}

/// Startup: read the persisted snapshot into the cache, then re-check on a
/// MONTHLY cadence. Boot itself does NOT probe the disks (they may have spun
/// up just for the container; leave them be until the next scheduled pass —
/// or the persisted snapshot is stale-but-harmless until then).
pub fn spawn_disk_checkup_task() {
    tokio::task::spawn_blocking(|| {
        if let Some(s) = load_disk_snapshot() {
            let mut cache = disk_cache().lock().unwrap_or_else(|e| e.into_inner());
            *cache = Some((Instant::now(), s));
        }
    });
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(DISK_CHECKUP_INTERVAL_SECS)).await;
            let snap = tokio::task::spawn_blocking(|| {
                let s = run_disk_checkup();
                save_disk_snapshot(&s);
                let mut cache = disk_cache().lock().unwrap_or_else(|e| e.into_inner());
                *cache = Some((Instant::now(), s.clone()));
                s
            })
            .await;
            match snap {
                Ok(s) => tracing::info!("月度磁盘体检完成: {} 块盘", s.disks.len()),
                Err(e) => tracing::warn!("月度磁盘体检失败: {}", e),
            }
        }
    });
}

/// GET /v1/processes?sort=cpu|ram&limit=12 — per-process usage, aggregated from /proc.
pub async fn get_processes(
    Query(q): Query<ProcQuery>,
) -> Json<CasaResult<Vec<ProcInfo>>> {
    let sort_by_ram = q.sort.as_deref() == Some("ram");
    let limit = q.limit.unwrap_or(12).clamp(1, 50);
    let procs = tokio::task::spawn_blocking(move || read_processes(sort_by_ram, limit))
        .await
        .unwrap_or_default();
    Json(CasaResult::ok(procs))
}

#[derive(Deserialize)]
pub struct ProcQuery {
    pub sort: Option<String>,
    pub limit: Option<usize>,
}

/// One /proc/[pid]/stat sample: (utime+stime, starttime, rss_pages, name).
fn proc_sample(pid: u32) -> Option<(u64, u64, u64, String)> {
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", pid)).ok()?;
    // comm may contain spaces/parens; parse after the LAST ')'
    let close = stat.rfind(')')?;
    let name = stat[stat.find('(')? + 1..close].to_string();
    let f: Vec<&str> = stat[close + 2..].split_whitespace().collect();
    // fields after comm: state(1) ... utime=12 stime=13 starttime=20 rss=22 (1-based, post-comm indexing)
    let utime: u64 = f.get(11)?.parse().ok()?;
    let stime: u64 = f.get(12)?.parse().ok()?;
    let starttime: u64 = f.get(19)?.parse().ok()?;
    let rss_pages: u64 = f.get(21)?.parse().ok()?;
    Some((utime + stime, starttime, rss_pages, name))
}

fn clk_tck() -> f64 {
    // 100 on virtually every Linux; SC_CLK_TCK via sysconf for correctness
    unsafe { libc::sysconf(libc::_SC_CLK_TCK) as f64 }.max(1.0)
}

fn page_size() -> f64 {
    unsafe { libc::sysconf(libc::_SC_PAGESIZE) as f64 }
}

/// In-memory per-process tick snapshot (ts + pid -> total cpu ticks).
struct ProcSnap {
    ts: f64,
    procs: std::collections::HashMap<u32, u64>,
}

static PROC_SNAP: std::sync::Mutex<Option<ProcSnap>> = std::sync::Mutex::new(None);

/// Background sampler: every 5s refresh the in-memory process tick snapshot.
/// Reads /proc once per tick regardless of how many WebUI clients are polling.
pub async fn processes_task() {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(5));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let _ = tokio::task::spawn_blocking(refresh_proc_snap).await;
    }
}

/// Sample /proc once and swap the global snapshot (never blocks readers long).
fn refresh_proc_snap() {
    let now_ts: f64 = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let mut procs: std::collections::HashMap<u32, u64> = std::collections::HashMap::new();
    if let Ok(rd) = std::fs::read_dir("/proc") {
        for e in rd.flatten() {
            if let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() {
                if let Some((ticks, _start, _rss, _name)) = proc_sample(pid) {
                    procs.insert(pid, ticks);
                }
            }
        }
    }
    let mut g = PROC_SNAP.lock().unwrap();
    *g = Some(ProcSnap { ts: now_ts, procs });
}

/// Aggregate per-process CPU% (vs previous in-memory snapshot) and RAM (MB),
/// sorted & truncated. The previous tick-snapshot lives in a process-global
/// cache refreshed by the background sampler, so concurrent WebUI clients all
/// read the same baseline — CPU% no longer under-reports when several tabs
/// poll at once, and nothing is written to disk.
pub fn read_processes(sort_by_ram: bool, limit: usize) -> Vec<ProcInfo> {
    use std::collections::HashMap;

    let clk = clk_tck();
    let ps = page_size();
    let now_ts: f64 = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);

    // current samples: pid -> (cpu_ticks_total, rss_mb, name)
    let mut cur: HashMap<u32, (u64, f64, String)> = HashMap::new();
    if let Ok(rd) = std::fs::read_dir("/proc") {
        for e in rd.flatten() {
            if let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() {
                if let Some((ticks, _start, rss, name)) = proc_sample(pid) {
                    cur.insert(pid, (ticks, rss as f64 * ps / 1048576.0, name));
                }
            }
        }
    }

    // previous tick snapshot from the in-memory cache (sampler refreshes it)
    let (prev_ts, prev): (f64, HashMap<u32, u64>) = {
        let g = PROC_SNAP.lock().unwrap();
        match g.as_ref() {
            Some(s) => (s.ts, s.procs.iter().map(|(&p, &t)| (p, t)).collect()),
            None => (0.0, HashMap::new()),
        }
    };
    let dt = if prev_ts > 0.0 { (now_ts - prev_ts).clamp(0.5, 60.0) } else { 0.0 };

    let ncpu = num_cpus();
    let mut out: Vec<ProcInfo> = Vec::new();
    for (pid, (ticks, ram_mb, name)) in cur.iter() {
        let cpu = match (dt > 0.0, prev.get(pid)) {
            (true, Some(pticks)) => {
                let d = ticks.saturating_sub(*pticks) as f64;
                ((d / clk / dt) * 100.0).min(ncpu as f64 * 100.0)
            }
            _ => 0.0,
        };
        out.push(ProcInfo {
            pid: *pid,
            name: name.clone(),
            cpu_percent: (cpu * 100.0).round() / 100.0,
            ram_mb: (*ram_mb * 100.0).round() / 100.0,
        });
    }

    if sort_by_ram {
        out.sort_by(|a, b| b.ram_mb.partial_cmp(&a.ram_mb).unwrap_or(std::cmp::Ordering::Equal));
    } else {
        out.sort_by(|a, b| b.cpu_percent.partial_cmp(&a.cpu_percent).unwrap_or(std::cmp::Ordering::Equal));
    }
    out.truncate(limit);
    out
}

fn num_cpus() -> u32 {
    std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(1)
}

pub async fn ws_monitor(ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(monitor_loop)
}

async fn monitor_loop(mut socket: WebSocket) {
    // periodic broadcast of hardware info every 5s
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(5));
    loop {
        interval.tick().await;
        let hw = sample_hardware().await;
        let payload = match serde_json::to_string(&hw) {
            Ok(p) => p,
            Err(_) => continue,
        };
        if socket.send(Message::Text(payload.into())).await.is_err() {
            break;
        }
    }
}
