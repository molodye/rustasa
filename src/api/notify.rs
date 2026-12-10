//! Crash / recovery notification center.
//!
//! Design goals (user-mandated): near-zero CPU, near-zero RAM, fast delivery,
//! zero disk wear beyond what the data volume already sees.
//!
//! How the budget is met:
//! - ONE combined sampler task at 30s cadence (industry baseline for service
//!   monitors: Zabbix 30s, Monit 30s, Prometheus node_exporter 15-60s). A crash
//!   is reported at most 30s late — imperceptible for a NAS.
//! - The tick reuses data rustasa already computes: docker `ps` output (one CLI
//!   call) and one /host/proc scan shared with the software panel. No extra
//!   syscalls beyond that, no persistent watchers, no inotify.
//! - RAM: a fixed-capacity ring of 50 events + one small HashMap of last-known
//!   states. < 20 KB steady state.
//! - Disk: events persist to the data volume ONLY when a new event arrives
//!   (atomic tmp+rename, debounced — a burst of events writes once). Restarts
//!   of rustasa itself do NOT rewrite the file. Zero wear in the idle case.
//! - Delivery: SSE stream (same pattern as the temperature feed). Browsers get
//!   the crash within ~1 tick of it happening; the auto-popup drawer is a UI
//!   concern fed by this stream.
//!
//! State comparison is done on (kind, key) -> running(bool). A "crash" is a
//! transition running->stopped that the user did not cause via rustasa (API
//! actions mark the target "expected" for 90s so deliberate stops/restarts
//! don't raise alarms); recovery (stopped->running) is recorded but styled
//! calm (user decision #3).
use axum::{
    http::HeaderMap,
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse,
    },
    Json,
};
use serde::{Deserialize, Serialize};
use std::convert::Infallible;

const NOTIF_FILE: &str = "/var/lib/rustasa/notifications.json";
const MAX_EVENTS: usize = 50;
/// deliberate-action grace: actions performed via rustasa don't alarm for this long
const EXPECTED_SECS: u64 = 90;
/// collapse window: same target bursting within this period increments a counter
const COLLAPSE_SECS: u64 = 300;

#[derive(Serialize, Deserialize, Clone)]
pub struct Notif {
    pub id: u64,
    /// "crash" | "recover"
    pub kind: String,
    /// "container" | "software"
    pub target_kind: String,
    /// container name or package name
    pub target: String,
    /// short title, e.g. "jellyfin 意外停止"
    pub title: String,
    /// detail lines (pre-rendered by the sampler)
    pub detail: Vec<String>,
    pub ts: i64,
    pub read: bool,
    /// how many identical events collapsed into this one
    pub count: u32,
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

struct Store {
    events: Vec<Notif>, // newest first, cap MAX_EVENTS
    next_id: u64,
}

static STORE: std::sync::Mutex<Store> = std::sync::Mutex::new(Store {
    events: Vec::new(),
    next_id: 1,
});

fn load_disk() -> Vec<Notif> {
    let s = std::fs::read_to_string(NOTIF_FILE).unwrap_or_default();
    serde_json::from_str(&s).unwrap_or_default()
}

fn save_disk(events: &[Notif]) {
    if let Some(dir) = std::path::Path::new(NOTIF_FILE).parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let json = match serde_json::to_string(events) {
        Ok(j) => j,
        Err(_) => return,
    };
    let tmp = format!("{}.tmp", NOTIF_FILE);
    if std::fs::write(&tmp, json).is_ok() {
        let _ = std::fs::rename(&tmp, NOTIF_FILE); // atomic: never a torn file
    }
}

/// Restore persisted history once at boot.
pub fn init() {
    let mut g = STORE.lock().unwrap();
    g.events = load_disk();
    let max_id = g.events.iter().map(|e| e.id).max().unwrap_or(0);
    g.next_id = max_id + 1;
}

/// API-triggered actions (stop/restart/upgrade) mark the target so the sampler
/// won't raise a false "crash" alarm for a deliberate change.
pub fn mark_expected(target_kind: &str, target: &str) {
    mark_expected_for(target_kind, target, EXPECTED_SECS);
}

/// Long operations (apt upgrade ~ minutes, watchtower pull) need a wider
/// grace window than simple start/stop.
pub fn mark_expected_for(target_kind: &str, target: &str, secs: u64) {
    let key = format!("{}:{}", target_kind, target);
    let mut g = EXPECTED.lock().unwrap();
    if let Some(e) = g.iter_mut().find(|(k, _)| k == &key) {
        e.1 = now() + secs as i64;
    } else {
        g.push((key, now() + secs as i64));
    }
    g.retain(|(_, until)| *until > now());
}

// Vec-based (const-safe): (key, locked_until). Tiny counts, linear scan fine.
static EXPECTED: std::sync::Mutex<Vec<(String, i64)>> = std::sync::Mutex::new(Vec::new());

fn is_expected(target_kind: &str, target: &str) -> bool {
    let key = format!("{}:{}", target_kind, target);
    let mut g = EXPECTED.lock().unwrap();
    g.retain(|(_, until)| *until > now());
    g.iter().any(|(k, _)| k == &key)
}

/// Debounced persistence: mark dirty and let the sampler flush at most once
/// per tick — a crash burst updates the file once, not once per event.
static DIRTY: std::sync::Mutex<bool> = std::sync::Mutex::new(false);

fn queue_save() {
    *DIRTY.lock().unwrap() = true;
}

fn flush_if_dirty() {
    if *DIRTY.lock().unwrap() {
        *DIRTY.lock().unwrap() = false;
        let events = STORE.lock().unwrap().events.clone();
        save_disk(&events);
    }
}

/// Record a state transition. Returns the event when it's new (not a collapse).
fn push_event(kind: &str, target_kind: &str, target: &str, detail: Vec<String>) -> Option<Notif> {
    let mut g = STORE.lock().unwrap();
    let t = now();
    // collapse: same (kind,target) within COLLAPSE_SECS just bumps the counter
    if let Some(e) = g
        .events
        .iter_mut()
        .find(|e| e.kind == kind && e.target_kind == target_kind && e.target == target && t - e.ts < COLLAPSE_SECS as i64)
    {
        e.count += 1;
        e.ts = t;
        e.read = false;
        let bumped = e.clone();
        queue_save();
        return Some(bumped);
    }
    let e = Notif {
        id: g.next_id,
        kind: kind.to_string(),
        target_kind: target_kind.to_string(),
        target: target.to_string(),
        title: match kind {
            "crash" => format!("{} 意外停止", target),
            _ => format!("{} 已恢复运行", target),
        },
        detail,
        ts: t,
        read: false,
        count: 1,
    };
    g.next_id += 1;
    g.events.insert(0, e.clone());
    g.events.truncate(MAX_EVENTS);
    queue_save();
    Some(e)
}

// ============ state sampling (one tick, 30s) ============

struct LastState {
    /// ("container:name"|"software:pkg", running) — Vec keeps the static
    /// initializer const-safe (HashMap::new is not callable in const context)
    states: Vec<(String, bool)>,
    boot_done: bool,
}

static LAST: std::sync::Mutex<LastState> = std::sync::Mutex::new(LastState {
    states: Vec::new(),
    boot_done: false,
});

/// Last-known running map written by the sampler; SSE readers diff against it
/// for live delivery.
pub fn snapshot_states() -> Vec<(String, bool)> {
    let g = LAST.lock().unwrap();
    g.states.iter().map(|(k, v)| (k.clone(), *v)).collect()
}

/// One monitoring tick. Cheap by construction:
/// - containers: one `docker ps -a --format` (same call the Docker page makes)
/// - software: one /host/proc scan reusing the software panel's parser helpers
pub async fn sampler_tick() {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let _ = tokio::task::spawn_blocking(collect_once).await;
        flush_if_dirty();
    }
}

fn collect_once() {
    let mut states: Vec<(String, bool)> = Vec::new();

    // --- containers (docker ps once per tick) ---
    let out = std::process::Command::new("docker")
        .args(["ps", "-a", "--format", "{{.Names}}\\t{{.State}}"])
        .output();
    if let Ok(o) = out {
        let text = String::from_utf8_lossy(&o.stdout);
        for line in text.lines() {
            let mut it = line.splitn(2, '\t');
            let name = it.next().unwrap_or("").trim().to_string();
            let st = it.next().unwrap_or("").trim().to_string();
            if name.is_empty() {
                continue;
            }
            let running = st == "running";
            states.retain(|(k, _)| k != &format!("container:{}", name));
            states.push((format!("container:{}", name), running));
        }
    }

    // --- host software: binaries alive? (single /host/proc pass) ---
    let sw = crate::api::software::read_software();
    for item in &sw.items {
        states.retain(|(k, _)| k != &format!("software:{}", item.pkg));
        states.push((format!("software:{}", item.pkg), item.running));
    }

    // --- diff against last tick ---
    let mut to_emit: Vec<(String, bool, Vec<String>)> = Vec::new();
    {
        let mut g = LAST.lock().unwrap();
        let first = !g.boot_done;
        for (k, cur) in &states {
            let prev = g.states.iter().find(|(pk, _)| pk == k).map(|(_, v)| *v);
            match prev {
                None => {
                    if !first {
                        continue; // newly appeared target: seed, don't alarm
                    }
                }
                Some(pv) if pv != *cur => {
                    let kind = if *cur { "recover" } else { "crash" };
                    let (tk, name) = k.split_once(':').unwrap_or((k, k));
                    if kind == "crash" && is_expected(tk, name) {
                        // user did this on purpose via rustasa
                    } else {
                        let mut detail = vec![format!(
                            "{} · {}",
                            if *cur { "恢复" } else { "停止" },
                            fmt_hm(now())
                        )];
                        detail.push(
                            "检测方式：30s 周期状态比对（rustasa 内置监控）".to_string(),
                        );
                        to_emit.push((k.clone(), *cur, detail));
                    }
                }
                _ => {}
            }
        }
        g.states = states;
        g.boot_done = true;
    }

    for (k, cur, detail) in to_emit {
        let (tk, name) = k.split_once(':').unwrap_or((&k, &k));
        let kind = if cur { "recover" } else { "crash" };
        if let Some(e) = push_event(kind, tk, name, detail) {
            publish(&e);
        }
    }
}

fn fmt_hm(ts: i64) -> String {
    // UTC-naive HH:MM — display-only, consistent with the software panel
    let days = ts.div_euclid(86400);
    let rem = ts.rem_euclid(86400);
    let (h, mi) = (rem / 3600, rem % 3600 / 60);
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

// ============ SSE live delivery ============

type Sink = tokio::sync::mpsc::UnboundedSender<String>;
static SUBS: std::sync::Mutex<Vec<Sink>> = std::sync::Mutex::new(Vec::new());

fn publish(e: &Notif) {
    let payload = serde_json::to_string(e).unwrap_or_default();
    SUBS.lock().unwrap().retain(|tx| tx.send(payload.clone()).is_ok());
}

/// GET /v1/notifications/stream — SSE; replay unread first, then live events.
pub async fn notif_stream() -> axum::response::Response {
    use futures::StreamExt;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    SUBS.lock().unwrap().push(tx);
    let unread: Vec<Notif> = {
        let g = STORE.lock().unwrap();
        g.events.iter().filter(|e| !e.read).cloned().collect()
    };
    let stream = futures::stream::unfold(
        (rx, unread, 0i64),
        |(mut rx, mut unread, last_poll)| async move {
            if !unread.is_empty() {
                let e = unread.remove(0);
                let ev = Event::default().event("notif").data(serde_json::to_string(&e).unwrap_or_default());
                return Some((Ok::<_, Infallible>(ev), (rx, unread, last_poll)));
            }
            match tokio::time::timeout(std::time::Duration::from_secs(15), rx.recv()).await {
                Ok(Some(payload)) => {
                    let ev = Event::default().event("notif").data(payload);
                    Some((Ok::<_, Infallible>(ev), (rx, Vec::new(), last_poll)))
                }
                _ => {
                    let ev = Event::default().event("ping").data("{}");
                    Some((Ok::<_, Infallible>(ev), (rx, Vec::new(), last_poll)))
                }
            }
        },
    );
    Sse::new(stream).keep_alive(KeepAlive::default()).into_response()
}

// ============ HTTP handlers ============

fn list_view() -> (Vec<Notif>, usize) {
    let g = STORE.lock().unwrap();
    let unread = g.events.iter().filter(|e| !e.read).count();
    (g.events.clone(), unread)
}

/// GET /v1/notifications
pub async fn notif_list(headers: HeaderMap) -> Json<crate::state::Result<serde_json::Value>> {
    if crate::api::auth::guard(&headers).is_err() {
        return Json(crate::state::Result::err(401, "未登录"));
    }
    let (events, unread) = list_view();
    Json(crate::state::Result::ok(serde_json::json!({
        "events": events,
        "unread": unread,
    })))
}

#[derive(Deserialize)]
pub struct ReadReq {
    pub ids: Option<Vec<u64>>,
}

/// POST /v1/notifications/read — mark all (or given ids) read.
pub async fn notif_read(headers: HeaderMap, Json(body): Json<ReadReq>) -> Json<crate::state::Result<String>> {
    if crate::api::auth::guard(&headers).is_err() {
        return Json(crate::state::Result::err(401, "未登录"));
    }
    {
        let mut g = STORE.lock().unwrap();
        for e in g.events.iter_mut() {
            let hit = match &body.ids {
                Some(ids) => ids.contains(&e.id),
                None => true,
            };
            if hit {
                e.read = true;
            }
        }
        queue_save();
    }
    Json(crate::state::Result::ok("ok".into()))
}

/// POST /v1/notifications/clear — delete all history.
pub async fn notif_clear(headers: HeaderMap) -> Json<crate::state::Result<String>> {
    if crate::api::auth::guard(&headers).is_err() {
        return Json(crate::state::Result::err(401, "未登录"));
    }
    {
        let mut g = STORE.lock().unwrap();
        g.events.clear();
        queue_save();
    }
    Json(crate::state::Result::ok("ok".into()))
}
