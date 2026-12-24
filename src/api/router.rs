use axum::{
    Router,
    extract::{DefaultBodyLimit, Request},
    http::{header, HeaderMap, HeaderValue},
    middleware::{self, Next},
    response::Response as AxumResponse,
    routing::{delete, get, post},
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tower_http::services::ServeDir;

/// Auth middleware: every /v1/* route except the auth handshake requires a
/// valid session cookie. SSE and WebSocket routes are protected too.
async fn auth_guard(
    headers: HeaderMap,
    req: Request,
    next: Next,
) -> AxumResponse {
    // public endpoints: the auth handshake itself
    let path = req.uri().path();
    const PUBLIC: [&str; 4] = ["/v1/auth/state", "/v1/auth/init", "/v1/auth/login", "/v1/auth/logout"];
    // everything under /v1/* AND the SSE stream (cookie flows via EventSource) is protected
    let protected = path.starts_with("/v1/") || path == "/api/temperature/stream";
    if !protected || PUBLIC.contains(&path) {
        return next.run(req).await;
    }
    match crate::api::auth::guard(&headers) {
        Ok((_, refresh)) => {
            let mut resp = next.run(req).await;
            if let Some(cookie) = refresh {
                if let Ok(v) = HeaderValue::from_str(&cookie) {
                    resp.headers_mut().append(header::SET_COOKIE, v);
                }
            }
            resp
        }
        Err(resp) => resp,
    }
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub fn next_id() -> String {
    NEXT_ID.fetch_add(1, Ordering::Relaxed).to_string()
}

const SHARES_FILE: &str = "/var/lib/rustasa/shares.json";

pub struct AppState {
    pub shares: Arc<Mutex<Vec<Share>>>,
    pub shares_file: String,
    /// Container WebUI address map, loaded from /var/lib/rustasa/webui.json
    pub webui_store: Option<Arc<Mutex<Vec<crate::api::webui::WebUiEntry>>>>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize, Debug)]
pub struct Share {
    pub id: String,
    pub name: String,
    pub path: String,
    pub anonymous: bool,
    /// share-level read-only switch (SMB `read only = yes`); default false.
    /// Missing field in legacy shares.json → false (serde default).
    #[serde(default)]
    pub read_only: bool,
}

impl AppState {
    pub fn new() -> Arc<Self> {
        let mut shares = Vec::new();
        if let Ok(content) = std::fs::read_to_string(SHARES_FILE) {
            if let Ok(mut loaded) = serde_json::from_str::<Vec<Share>>(&content) {
                // Migrate legacy records saved with container paths (/host/DATA) to host paths (/DATA)
                for s in loaded.iter_mut() {
                    s.path = crate::api::file::normalize_host_path(&s.path);
                }
                shares = loaded;
            }
        }
        Arc::new(AppState {
            shares: Arc::new(Mutex::new(shares)),
            shares_file: SHARES_FILE.to_string(),
            webui_store: Some(Arc::new(Mutex::new(crate::api::webui::load_list_pub()))),
        })
    }
}

/// Persist the current share list to disk so it survives restarts.
pub fn save_shares(state: &Arc<AppState>) {
    let shares = state.shares.lock().unwrap();
    if let Ok(json) = serde_json::to_string_pretty(&*shares) {
        if let Some(dir) = std::path::Path::new(&state.shares_file).parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&state.shares_file, json);
    }
}

/// (name, path, read_only) snapshot for the startup bootstrap — reads the
/// persisted file directly (AppState may not exist yet at boot time).
pub fn load_shares_for_bootstrap() -> Vec<(String, String, bool)> {
    let mut out = Vec::new();
    if let Ok(content) = std::fs::read_to_string(SHARES_FILE) {
        if let Ok(list) = serde_json::from_str::<Vec<Share>>(&content) {
            for s in list {
                out.push((s.name, s.path, s.read_only));
            }
        }
    }
    out
}

pub fn build_router() -> Router {
    let state = AppState::new();

    Router::new()
        .route("/v1/file", get(crate::api::file::dir_path))
        .route("/v1/file/zone", get(crate::api::file::path_zone))
        .route("/v1/file/policy", get(crate::api::file::get_editable).post(crate::api::file::add_editable).delete(crate::api::file::remove_editable))
        .route(
            "/v1/file/content",
            get(crate::api::file::get_content).put(crate::api::file::put_content),
        )
        .route("/v1/folder", post(crate::api::file::create_dir))
        .route("/v1/file/upload", post(crate::api::file::upload))
        .route("/v1/file/download", get(crate::api::file::download))
        .route("/v1/batch/delete", delete(crate::api::file::batch_delete))
        .route(
            "/v1/batch/copy",
            post(crate::api::file::batch_copy),
        )
        .route(
            "/v1/batch/move",
            post(crate::api::file::batch_move),
        )
        .route(
            "/v1/samba/shares",
            get(crate::api::share::get_shares).post(crate::api::share::create_share),
        )
        .route(
            "/v1/samba/shares/status",
            get(crate::api::share::get_status),
        )
        .route(
            "/v1/samba/shares/:id",
            delete(crate::api::share::delete_share).patch(crate::api::share::update_share),
        )
        .route(
            "/v1/samba/password",
            post(crate::api::share::set_smb_password),
        )
        .route("/v1/sys/ssh-login", post(crate::api::ssh::ssh_login))
        .route("/v1/sys/wsssh", get(crate::api::ssh::ws_ssh))
        .route("/v1/hardware", get(crate::api::monitor::get_hardware))
        .route("/v1/disk-health", get(crate::api::monitor::disk_health))
        .route(
            "/v1/disk-health/refresh",
            post(crate::api::monitor::disk_health_refresh),
        )
        .route("/api/temperature/stream", get(crate::api::monitor::temperature_stream))
        .route("/v1/about", get(crate::api::monitor::get_about))
        .route("/v1/processes", get(crate::api::monitor::get_processes))
        .route("/v1/docker/containers", get(crate::api::docker::list_containers))
        .route("/v1/docker/images", get(crate::api::docker::list_images))
        .route("/v1/webui", get(crate::api::webui::get_webui))
        .route(
            "/v1/webui/:container",
            post(crate::api::webui::save_webui).delete(crate::api::webui::delete_webui),
        )
        .route(
            "/v1/docker/containers/:id/inspect",
            get(crate::api::docker::inspect_container),
        )
        .route(
            "/v1/docker/containers/:id/start",
            post(crate::api::docker::start_container),
        )
        .route(
            "/v1/docker/containers/:id/stop",
            post(crate::api::docker::stop_container),
        )
        .route(
            "/v1/docker/containers/:id/restart",
            post(crate::api::docker::restart_container),
        )
        .route(
            "/v1/docker/containers/:id/update",
            post(crate::api::docker::update_container),
        )
        .route(
            "/v1/docker/containers/:id/delete",
            post(crate::api::docker::delete_container),
        )
        .route(
            "/v1/docker/backup",
            post(crate::api::docker::backup_containers),
        )
        .route(
            "/v1/docker/images/:id",
            delete(crate::api::docker::delete_image),
        )
        .route("/v1/auth/state", get(crate::api::auth::auth_state))
        .route("/v1/auth/init", post(crate::api::auth::auth_init))
        .route("/v1/auth/login", post(crate::api::auth::auth_login))
        .route("/v1/auth/logout", post(crate::api::auth::auth_logout))
        .route("/v1/auth/change", post(crate::api::auth::auth_change))
        .route("/v1/auth/whoami", get(crate::api::auth::auth_whoami))
        .route("/v1/notifications", get(crate::api::notify::notif_list))
        .route("/v1/notifications/read", post(crate::api::notify::notif_read))
        .route("/v1/notifications/clear", post(crate::api::notify::notif_clear))
        .route("/v1/notify/info", post(crate::api::notify::notify_info))
        .route(
            "/v1/notifications/stream",
            get(crate::api::notify::notif_stream),
        )
        .route("/v1/software", get(crate::api::software::list_software))
        // NOTE: must come before /:pkg/detail — axum matches in registration
        // order and "search" would otherwise be captured as a package name
        .route(
            "/v1/software/search",
            get(crate::api::software::software_search),
        )
        .route(
            "/v1/software/:pkg/detail",
            get(crate::api::software::software_detail),
        )
        .route(
            "/v1/software/:pkg/:action",
            post(crate::api::software::software_action),
        )
        .layer(middleware::from_fn(auth_guard))
        .fallback_service(
            ServeDir::new("ui").append_index_html_on_directories(true),
        )
        .with_state(state)
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024 * 1024))
}
