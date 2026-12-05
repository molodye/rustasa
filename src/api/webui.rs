use crate::state::Result as CasaResult;
use axum::{extract::{Path, State}, Json};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

const WEBUI_FILE: &str = "/var/lib/rustasa/webui.json";

/// WebUI entry for one container. Paths follow the CasaOS convention:
/// `lan` = reachable from the same LAN (e.g. http://192.168.31.113:8080),
/// `wan` = public domain (e.g. https://qb.example.org). Either may be empty.
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct WebUiEntry {
    #[serde(default)]
    pub container: String,
    #[serde(default)]
    pub lan: String,
    #[serde(default)]
    pub wan: String,
    #[serde(default)]
    pub note: String,
}

fn load_list() -> Vec<WebUiEntry> {
    if let Ok(content) = std::fs::read_to_string(WEBUI_FILE) {
        if let Ok(list) = serde_json::from_str::<Vec<WebUiEntry>>(&content) {
            return list;
        }
    }
    Vec::new()
}

/// Called once by router::AppState::new() to seed the in-memory store.
pub fn load_list_pub() -> Vec<WebUiEntry> {
    load_list()
}

fn save_list(list: &[WebUiEntry]) {
    if let Some(dir) = std::path::Path::new(WEBUI_FILE).parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_string_pretty(list) {
        let _ = std::fs::write(WEBUI_FILE, json);
    }
}

/// GET /v1/webui — all configured WebUI entries (served from the in-memory store).
pub async fn get_webui(
    State(state): State<Arc<crate::api::router::AppState>>,
) -> Json<CasaResult<Vec<WebUiEntry>>> {
    let list = match state.webui_store.as_ref() {
        Some(s) => s.lock().unwrap().clone(),
        None => Vec::new(),
    };
    Json(CasaResult::ok(list))
}

#[derive(Deserialize)]
pub struct SaveReq {
    #[serde(default)]
    pub lan: Option<String>,
    #[serde(default)]
    pub wan: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

/// POST /v1/webui/:container — upsert one entry (empty strings delete it).
pub async fn save_webui(
    State(state): State<Arc<crate::api::router::AppState>>,
    Path(container): Path<String>,
    Json(body): Json<SaveReq>,
) -> Json<CasaResult<WebUiEntry>> {
    let container = container.trim().trim_matches('/').to_string();
    if container.is_empty() {
        return Json(CasaResult::err(400, "container required"));
    }
    if state.webui_store.is_none() {
        return Json(CasaResult::err(500, "webui store unavailable"));
    }
    let store = state.webui_store.as_ref().unwrap();
    let entry = WebUiEntry {
        container: container.clone(),
        lan: body.lan.unwrap_or_default().trim().trim_end_matches('/').to_string(),
        wan: body.wan.unwrap_or_default().trim().trim_end_matches('/').to_string(),
        note: body.note.unwrap_or_default().trim().to_string(),
    };
    if entry.lan.is_empty() && entry.wan.is_empty() {
        // both empty = remove entry
        let mut list = store.lock().unwrap();
        list.retain(|e| e.container != container);
        save_list(&list);
        return Json(CasaResult::ok(entry));
    }
    // basic scheme check to avoid saving unusable urls
    for u in [&entry.lan, &entry.wan] {
        if !u.is_empty() && !u.starts_with("http://") && !u.starts_with("https://") {
            return Json(CasaResult::err(400, "url must start with http:// or https://"));
        }
    }
    {
        let mut list = store.lock().unwrap();
        list.retain(|e| e.container != container);
        list.push(entry.clone());
    }
    save_list(&store.lock().unwrap());
    Json(CasaResult::ok(entry))
}

/// DELETE /v1/webui/:container — explicit removal.
pub async fn delete_webui(
    State(state): State<Arc<crate::api::router::AppState>>,
    Path(container): Path<String>,
) -> Json<CasaResult<String>> {
    let container = container.trim().trim_matches('/').to_string();
    if let Some(store) = state.webui_store.as_ref() {
        let mut list = store.lock().unwrap();
        list.retain(|e| e.container != container);
        save_list(&list);
    }
    Json(CasaResult::ok("deleted".into()))
}
