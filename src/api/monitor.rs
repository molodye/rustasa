use crate::state::Result as CasaResult;
use axum::{
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    extract::Query,
    response::Response,
    Json,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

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
    let content = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let mut total = 0u64;
    let mut available = 0u64;
    for line in content.lines() {
        if line.starts_with("MemTotal:") {
            total = line.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
        } else if line.starts_with("MemAvailable:") {
            available = line.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
        }
    }
    let used = total.saturating_sub(available);
    (total, used)
}

pub fn read_disk() -> Vec<DiskInfo> {
    let mut out = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mount_file = if std::path::Path::new("/host/proc/mounts").exists() {
        "/host/proc/mounts"
    } else {
        "/proc/mounts"
    };
    let mounts = std::fs::read_to_string(mount_file).unwrap_or_default();
    for line in mounts.lines() {
        let mut it = line.split_whitespace();
        let dev = it.next().unwrap_or("").to_string();
        let mnt = it.next().unwrap_or("").to_string();
        if dev.starts_with("/dev/") && !mnt.is_empty() && !seen.contains(&mnt) {
            let host_mnt = if mnt == "/" {
                "/host".to_string()
            } else {
                format!("/host{}", mnt)
            };
            if let Some(di) = disk_info_for(&host_mnt) {
                out.push(DiskInfo {
                    path: mnt.clone(),
                    ..di
                });
                seen.push(mnt);
            }
        }
    }
    if out.is_empty() {
        for p in ["/host"] {
            if std::path::Path::new(p).exists() {
                if let Some(di) = disk_info_for(p) {
                    out.push(di);
                }
            }
        }
    }
    out
}

fn disk_info_for(path: &str) -> Option<DiskInfo> {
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
            path: path.to_string(),
            total,
            used,
            free,
            percent: (percent * 100.0).round() / 100.0,
        })
    }
}

pub fn read_net() -> NetInfo {
    let (r1, t1) = net_bytes();
    std::thread::sleep(std::time::Duration::from_millis(200));
    let (r2, t2) = net_bytes();
    let dr = r2.saturating_sub(r1);
    let dt = t2.saturating_sub(t1);
    // bytes per 200ms -> KB/s (x5)
    NetInfo {
        rx_kbs: ((dr as f64 / 1024.0 * 5.0) * 10.0).round() / 10.0,
        tx_kbs: ((dt as f64 / 1024.0 * 5.0) * 10.0).round() / 10.0,
    }
}

fn net_bytes() -> (u64, u64) {
    let mut rx = 0u64;
    let mut tx = 0u64;
    let content = std::fs::read_to_string("/proc/net/dev").unwrap_or_default();
    for line in content.lines().skip(2) {
        if let Some(idx) = line.find(':') {
            let rest = &line[idx + 1..];
            let mut nums = rest.split_whitespace();
            if let Some(r) = nums.next().and_then(|x| x.parse::<u64>().ok()) {
                rx += r;
            }
            // tx bytes = 9th field after the colon; rx bytes already consumed via next() above
            if let Some(t) = nums.nth(7).and_then(|x| x.parse::<u64>().ok()) {
                tx += t;
            }
        }
    }
    (rx, tx)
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
    let net_f = tokio::task::spawn_blocking(read_net);
    let (mem_total, mem_used) = read_mem();
    let (cpu, net) = match tokio::join!(cpu_f, net_f) {
        (Ok(c), Ok(n)) => (c, n),
        (c, n) => (c.unwrap_or(0.0), n.unwrap_or(NetInfo { rx_kbs: 0.0, tx_kbs: 0.0 })),
    };
    let mem_percent = if mem_total == 0 {
        0.0
    } else {
        (mem_used as f64 / mem_total as f64) * 100.0
    };
    HardwareInfo {
        cpu_percent: (cpu * 100.0).round() / 100.0,
        mem_total,
        mem_used,
        mem_percent: (mem_percent * 100.0).round() / 100.0,
        disk: read_disk(),
        net,
        cpu_temp: read_cpu_temp(),
    }
}

pub async fn get_hardware() -> Json<CasaResult<HardwareInfo>> {
    Json(CasaResult::ok(sample_hardware().await))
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

/// Aggregate per-process CPU% (vs previous snapshot) and RAM (MB), sorted & truncated.
/// Snapshot file carries a wall-clock timestamp so CPU% = Δticks / CLK / Δt is exact.
pub fn read_processes(sort_by_ram: bool, limit: usize) -> Vec<ProcInfo> {
    use std::collections::HashMap;

    const SNAP_FILE: &str = "/var/lib/rustasa/proc_snap.json";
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

    // previous snapshot: { "ts": f64, "procs": { "pid": ticks } }
    #[derive(Deserialize, Serialize)]
    struct Snap {
        ts: f64,
        procs: HashMap<String, u64>,
    }
    let prev_ts: f64;
    let prev: HashMap<u32, u64>;
    match std::fs::read_to_string(SNAP_FILE).ok().and_then(|s| serde_json::from_str::<Snap>(&s).ok()) {
        Some(s) if s.ts > 0.0 && now_ts > s.ts => {
            prev_ts = s.ts;
            prev = s.procs.into_iter().filter_map(|(k, v)| k.parse::<u32>().ok().map(|p| (p, v))).collect();
        }
        _ => {
            prev_ts = 0.0;
            prev = HashMap::new();
        }
    }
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

    // persist current snapshot for the next call (data volume dir; skip silently if missing)
    if let Some(dir) = std::path::Path::new(SNAP_FILE).parent() {
        if dir.exists() {
            let snap = Snap {
                ts: now_ts,
                procs: cur.iter().map(|(p, (t, _, _))| (p.to_string(), *t)).collect(),
            };
            if let Ok(j) = serde_json::to_string(&snap) {
                let _ = std::fs::write(SNAP_FILE, j);
            }
        }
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