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
    pub read_only: Option<bool>,
}

#[derive(Deserialize)]
pub struct UpdateShareReq {
    pub read_only: Option<bool>,
    pub name: Option<String>,
}

#[derive(Serialize)]
pub struct ShareResp {
    pub id: String,
    pub name: String,
    pub path: String,
    pub anonymous: bool,
    pub read_only: bool,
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
            read_only: s.read_only,
        })
        .collect();
    Json(CasaResult::ok(out))
}

pub async fn create_share(
    State(state): State<Arc<crate::api::router::AppState>>,
    Json(body): Json<CreateShareReq>,
) -> Json<CasaResult<ShareResp>> {
    let req_path = normalize_host_path(&body.path.unwrap_or_default());
    if req_path.is_empty() || req_path == "/" {
        return Json(CasaResult::err(400, "path required"));
    }
    if req_path.chars().any(|c| c.is_control()) {
        return Json(CasaResult::err(400, "路径包含控制字符"));
    }
    // 按解析后的真实目标判定 zone：堵住 /DATA/link -> /etc 的软链绕过
    // （file_policy::resolve 会 canonicalize 父目录并拼回文件名）
    let container = match crate::api::file_policy::resolve(&req_path, false) {
        Ok(p) => p,
        Err(e) => {
            let (code, msg) = match e.strip_prefix("403: ") {
                Some(m) => (403, m),
                None => (400, e.as_str()),
            };
            return Json(CasaResult::err(code, msg));
        }
    };
    if !container.starts_with("/host") {
        return Json(CasaResult::err(
            400,
            "软链接指向容器视角路径（仅支持 /host 内的宿主路径）",
        ));
    }
    let canon_host = normalize_host_path(&container.to_string_lossy());
    if canon_host.is_empty() || canon_host == "/" {
        return Json(CasaResult::err(400, "path required"));
    }
    let ed = crate::api::file_policy::load_editable();
    if crate::api::file_policy::zone_of(&canon_host, &ed) != crate::api::file_policy::Zone::Data {
        return Json(CasaResult::err(403, "只能共享数据区的目录（系统区/黑名单路径不可共享）"));
    }
    match std::fs::metadata(&container) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Json(CasaResult::err(400, "只能共享目录")),
        Err(_) => return Json(CasaResult::err(400, "path does not exist")),
    }
    // share name lands verbatim in smb.conf [section] and apache Alias — a
    // stray "]" or newline breaks (or injects into) the whole config. Keep it
    // to a conservative charset; the UI shows the name as-is.
    let name = body
        .name
        .clone()
        .unwrap_or_else(|| {
            canon_host.rsplit('/')
                .find(|s| !s.is_empty())
                .unwrap_or("share")
                .to_string()
        });
    if !crate::service::shares::valid_share_name(&name) {
        return Json(CasaResult::err(400, "共享名仅限字母/数字/点/下划线/连字符（≤32 字符）"));
    }

    // 重名校验 + 快照，不先改 state：配置写失败时 state 无需回滚
    let (share, old_triples, new_triples) = {
        let shares = state.shares.lock().unwrap();
        if shares.iter().any(|s| s.path == canon_host) {
            return Json(CasaResult::err(400, "already shared"));
        }
        if shares.iter().any(|s| s.name.eq_ignore_ascii_case(&name)) {
            return Json(CasaResult::err(400, "同名共享已存在"));
        }
        let share = Share {
            id: format!("{}", crate::api::router::next_id()),
            name: name.clone(),
            path: canon_host.clone(),
            anonymous: body.anonymous.unwrap_or(true),
            read_only: body.read_only.unwrap_or(false),
        };
        let old_triples: Vec<(String, String, bool)> =
            shares.iter().map(|s| (s.name.clone(), s.path.clone(), s.read_only)).collect();
        let mut next = shares.clone();
        next.push(share.clone());
        let new_triples: Vec<(String, String, bool)> =
            next.iter().map(|s| (s.name.clone(), s.path.clone(), s.read_only)).collect();
        (share, old_triples, new_triples)
    };

    // 配置先行：两份都成功才落库；DAV 失败回滚 SMB，避免半套配置
    if let Err(e) = write_samba_config(&new_triples) {
        return Json(CasaResult::err(500, &format!("生成 SMB 共享配置失败: {}", e)));
    }
    if let Err(e) = write_dav_config(&new_triples) {
        let _ = write_samba_config(&old_triples); // 回滚
        return Json(CasaResult::err(500, &format!("生成 WebDAV 共享配置失败: {}", e)));
    }
    state.shares.lock().unwrap().push(share.clone());
    crate::api::router::save_shares(&state);
    if let Err(e) = reload_samba() {
        tracing::warn!("smbd 重载失败: {}", e);
    }
    if let Err(e) = reload_dav() {
        tracing::warn!("apache2 重载失败: {}", e);
    }
    // 新共享在后台立即统一身份（chgrp data + setgid），不等重启，也不阻塞
    // 当前请求（共享整个 /DATA 等大目录可能耗时很久）
    let root = format!("/host{}", share.path);
    let _ = tokio::task::spawn_blocking(move || {
        crate::service::shares::bootstrap_share_permissions(&root);
    });
    Json(CasaResult::ok(ShareResp { id: share.id.clone(), name: share.name.clone(), path: share.path.clone(), anonymous: share.anonymous, read_only: share.read_only }))
}


/// PATCH /v1/samba/shares/:id {read_only?, name?} — the read-only switch was
/// stored but unreachable before; this makes it a real control.
pub async fn update_share(
    State(state): State<Arc<crate::api::router::AppState>>,
    Path(id): Path<String>,
    Json(body): Json<UpdateShareReq>,
) -> Json<CasaResult<Vec<ShareResp>>> {
    // 校验全部通过才落库：在克隆上改，配置写成功才替换 state —— 不允许
    // "read_only 改了、name 校验失败返回 400"的半提交
    let (old_triples, new_triples) = {
        let shares = state.shares.lock().unwrap();
        let Some(sid) = shares.iter().position(|s| s.id == id) else {
            return Json(CasaResult::err(404, "share not found"));
        };
        let old_triples: Vec<(String, String, bool)> =
            shares.iter().map(|s| (s.name.clone(), s.path.clone(), s.read_only)).collect();
        let mut next = shares.clone();
        if let Some(ro) = body.read_only {
            next[sid].read_only = ro;
        }
        if let Some(ref n) = body.name {
            let n = n.trim().to_string();
            if !crate::service::shares::valid_share_name(&n) {
                return Json(CasaResult::err(400, "共享名仅限字母/数字/点/下划线/连字符（≤32 字符）"));
            }
            if next.iter().any(|o| o.id != id && o.name.eq_ignore_ascii_case(&n)) {
                return Json(CasaResult::err(400, "同名共享已存在"));
            }
            next[sid].name = n;
        }
        let new_triples: Vec<(String, String, bool)> =
            next.iter().map(|s| (s.name.clone(), s.path.clone(), s.read_only)).collect();
        (old_triples, new_triples)
    };
    if let Err(e) = write_samba_config(&new_triples) {
        return Json(CasaResult::err(500, &format!("生成 SMB 共享配置失败: {}", e)));
    }
    if let Err(e) = write_dav_config(&new_triples) {
        let _ = write_samba_config(&old_triples); // 回滚
        return Json(CasaResult::err(500, &format!("生成 WebDAV 共享配置失败: {}", e)));
    }
    {
        let mut shares = state.shares.lock().unwrap();
        let Some(sid) = shares.iter().position(|s| s.id == id) else {
            return Json(CasaResult::err(404, "share not found"));
        };
        if let Some(ro) = body.read_only {
            shares[sid].read_only = ro;
        }
        if let Some(ref n) = body.name {
            shares[sid].name = n.trim().to_string();
        }
    }
    crate::api::router::save_shares(&state);
    if let Err(e) = reload_samba() {
        tracing::warn!("smbd 重载失败: {}", e);
    }
    if let Err(e) = reload_dav() {
        tracing::warn!("apache2 重载失败: {}", e);
    }
    let shares = state.shares.lock().unwrap();
    let out: Vec<ShareResp> = shares
        .iter()
        .map(|s| ShareResp {
            id: s.id.clone(),
            name: s.name.clone(),
            path: s.path.clone(),
            anonymous: s.anonymous,
            read_only: s.read_only,
        })
        .collect();
    Json(CasaResult::ok(out))
}

pub async fn delete_share(
    State(state): State<Arc<crate::api::router::AppState>>,
    Path(id): Path<String>,
) -> Json<CasaResult<String>> {
    // 先找到目标并构造 next：配置写成功才替换 state
    let (old_triples, new_triples) = {
        let shares = state.shares.lock().unwrap();
        if !shares.iter().any(|s| s.id == id) {
            return Json(CasaResult::err(404, "share not found"));
        }
        let old_triples: Vec<(String, String, bool)> =
            shares.iter().map(|s| (s.name.clone(), s.path.clone(), s.read_only)).collect();
        let next: Vec<Share> = shares.iter().filter(|s| s.id != id).cloned().collect();
        let new_triples: Vec<(String, String, bool)> =
            next.iter().map(|s| (s.name.clone(), s.path.clone(), s.read_only)).collect();
        (old_triples, new_triples)
    };
    if let Err(e) = write_samba_config(&new_triples) {
        return Json(CasaResult::err(500, &format!("生成 SMB 共享配置失败: {}", e)));
    }
    if let Err(e) = write_dav_config(&new_triples) {
        let _ = write_samba_config(&old_triples); // 回滚
        return Json(CasaResult::err(500, &format!("生成 WebDAV 共享配置失败: {}", e)));
    }
    {
        let mut shares = state.shares.lock().unwrap();
        shares.retain(|s| s.id != id);
    }
    crate::api::router::save_shares(&state);
    if let Err(e) = reload_samba() {
        tracing::warn!("smbd 重载失败: {}", e);
    }
    if let Err(e) = reload_dav() {
        tracing::warn!("apache2 重载失败: {}", e);
    }
    Json(CasaResult::ok("deleted".into()))
}

/// POST /v1/samba/password {password} — set the `nas` SMB account password
/// from the Web UI. v0.11 flipped `guest ok = No`; without this endpoint every
/// upgrader's SMB breaks until they SSH in. Mirrors cli_reset_smb's smbpasswd
/// -a -s flow, minus the interactivity.
pub async fn set_smb_password(
    Json(body): Json<serde_json::Value>,
) -> Json<CasaResult<String>> {
    let pass = body.get("password").and_then(|v| v.as_str()).unwrap_or_default();
    if pass.len() < 8 {
        return Json(CasaResult::err(400, "密码至少 8 位"));
    }
    if pass.len() > 128 {
        return Json(CasaResult::err(400, "密码过长"));
    }
    match crate::service::shares::smbpasswd_set(pass) {
        Ok(()) => Json(CasaResult::ok("ok".into())),
        Err(e) => Json(CasaResult::err(500, &e)),
    }
}

/// Is the `nas` SMB account present in the samba passdb? (v0.11 removed guest
/// access — without a passdb entry clients cannot connect at all.)
pub fn smb_account_ready() -> bool {
    std::process::Command::new("pdbedit")
        .args(["-L"])
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .any(|l| l.split(':').next().unwrap_or("").trim() == "nas")
        })
        .unwrap_or(false)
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
        "smb_account_ready": smb_account_ready(),
        "dav_account_ready": crate::service::shares::dav_auth_ready(),
        "need_init": false,
    })))
}