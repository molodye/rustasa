use crate::state::Result as CasaResult;
use axum::{
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    response::Response,
    Json,
};
use serde::Serialize;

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

#[derive(Serialize)]
pub struct HardwareInfo {
    pub cpu_percent: f64,
    pub mem_total: u64,
    pub mem_used: u64,
    pub mem_percent: f64,
    pub disk: Vec<DiskInfo>,
    pub net: NetInfo,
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
    }
}

pub async fn get_hardware() -> Json<CasaResult<HardwareInfo>> {
    Json(CasaResult::ok(sample_hardware().await))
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