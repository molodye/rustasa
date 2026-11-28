use crate::state::Result as CasaResult;
use axum::{
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    response::Response,
    Json,
};
use serde::Serialize;

#[derive(Serialize)]
pub struct HardwareInfo {
    pub cpu_percent: f64,
    pub mem_total: u64,
    pub mem_used: u64,
    pub mem_percent: f64,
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

pub async fn get_hardware() -> Json<CasaResult<HardwareInfo>> {
    let (mem_total, mem_used) = read_mem();
    let cpu = cpu_percent_measure();
    let mem_percent = if mem_total == 0 {
        0.0
    } else {
        (mem_used as f64 / mem_total as f64) * 100.0
    };
    Json(CasaResult::ok(HardwareInfo {
        cpu_percent: (cpu * 100.0).round() / 100.0,
        mem_total,
        mem_used,
        mem_percent: (mem_percent * 100.0).round() / 100.0,
    }))
}

pub async fn ws_monitor(ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(monitor_loop)
}

async fn monitor_loop(mut socket: WebSocket) {
    // periodic broadcast of hardware info every 5s
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(5));
    loop {
        interval.tick().await;
        let (mt, mu) = read_mem();
        let cpu = cpu_percent_measure();
        let mp = if mt == 0 { 0.0 } else { (mu as f64 / mt as f64) * 100.0 };
        let hw = HardwareInfo {
            cpu_percent: (cpu * 100.0).round() / 100.0,
            mem_total: mt,
            mem_used: mu,
            mem_percent: (mp * 100.0).round() / 100.0,
        };
        let payload = match serde_json::to_string(&hw) {
            Ok(p) => p,
            Err(_) => continue,
        };
        if socket.send(Message::Text(payload.into())).await.is_err() {
            break;
        }
    }
}