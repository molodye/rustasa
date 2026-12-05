use crate::state::Result as CasaResult;
use crate::api::file::normalize_host_path;
use crate::api::router::Share;
use crate::service::shares::{reload_dav, reload_samba, write_dav_config, write_samba_config};
use axum::{
    extract::{Path, State},
    Json,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Deserialize)]
pub struct CreateShareReq {
    pub path: Option<String>,
    pub name: Option<String>,
    pub anonymous: Option<bool>,
}

#[derive(Serialize)]
pub struct ShareResp {
    pub id: String,
    pub name: String,
    pub path: String,
    pub anonymous: bool,
}

pub async fn get_shares(
    State(state): State<Arc<crate::api::router::AppState>>,
) -> Json<CasaResult<Vec<ShareResp>>> {
    let shares = state.shares.lock().unwrap();
    let out: Vec<ShareResp> = shares
        .iter()
        .map(|s| ShareResp {
            id: s.id.clone(),
            name: s.name.clone(),
            path: s.path.clone(),
            anonymous: s.anonymous,
        })
        .collect();
    Json(CasaResult::ok(out))
}

pub async fn create_share(
    State(state): State<Arc<crate::api::router::AppState>>,
    Json(body): Json<CreateShareReq>,
) -> Json<CasaResult<ShareResp>> {
    let path = normalize_host_path(&body.path.unwrap_or_default());
    let name = body
        .name
        .clone()
        .unwrap_or_else(|| {
            path.rsplit('/')
                .find(|s| !s.is_empty())
                .unwrap_or("share")
                .to_string()
        });
    if path.is_empty() || path == "/" {
        return Json(CasaResult::err(400, "path required"));
    }
    // smbd/apache2 run in the same container as rustasa: verify with the container path (prefixed with /host)
    let container_path = format!("/host{}", path);
    if !std::path::Path::new(&container_path).exists() {
        return Json(CasaResult::err(400, "path does not exist"));
    }

    let share = Share {
        id: format!("{}", crate::api::router::next_id()),
        name,
        path: path.clone(),
        anonymous: body.anonymous.unwrap_or(true),
    };

    {
        let mut shares = state.shares.lock().unwrap();
        if shares.iter().any(|s| s.path == path) {
            return Json(CasaResult::err(400, "already shared"));
        }
        shares.push(share.clone());
    }

    // regenerate configs and reload services
    let list: Vec<(String, String)> = state
        .shares
        .lock()
        .unwrap()
        .iter()
        .map(|s| (s.name.clone(), s.path.clone()))
        .collect();
    let _ = write_samba_config(&list);
    let _ = write_dav_config(&list);
    let _ = reload_samba();
    let _ = reload_dav();
    crate::api::router::save_shares(&state);

    Json(CasaResult::ok(ShareResp {
        id: share.id,
        name: share.name,
        path: share.path,
        anonymous: share.anonymous,
    }))
}

pub async fn delete_share(
    State(state): State<Arc<crate::api::router::AppState>>,
    Path(id): Path<String>,
) -> Json<CasaResult<String>> {
    {
        let mut shares = state.shares.lock().unwrap();
        shares.retain(|s| s.id != id);
    }
    let list: Vec<(String, String)> = state
        .shares
        .lock()
        .unwrap()
        .iter()
        .map(|s| (s.name.clone(), s.path.clone()))
        .collect();
    let _ = write_samba_config(&list);
    let _ = write_dav_config(&list);
    let _ = reload_samba();
    let _ = reload_dav();
    crate::api::router::save_shares(&state);
    Json(CasaResult::ok("deleted".into()))
}

pub async fn get_status() -> Json<CasaResult<serde_json::Value>> {
    // Real service status: smbd and apache2 are expected to be running in-container.
    let check = |name: &str| -> bool {
        std::process::Command::new("pgrep")
            .args(["-x", name])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    };
    Json(CasaResult::ok(serde_json::json!({
        "smbd_running": check("smbd"),
        "apache_running": check("apache2"),
        "need_init": false,
    })))
}