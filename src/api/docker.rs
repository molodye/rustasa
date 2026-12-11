use crate::state::Result as CasaResult;
use axum::{extract::Path, Json};
use serde::Serialize;

#[derive(Serialize)]
pub struct ContainerInfo {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: String,
    pub status: String,
}

pub async fn list_containers() -> Json<CasaResult<Vec<ContainerInfo>>> {
    let out = std::process::Command::new("docker")
        .args(["ps", "-a", "--format", "{{json .}}"])
        .output();
    let mut list = Vec::new();
    match out {
        Ok(o) if o.status.success() => {
            let text = String::from_utf8_lossy(&o.stdout);
            for line in text.lines() {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                    list.push(ContainerInfo {
                        id: v["ID"].as_str().unwrap_or_default().to_string(),
                        name: v["Names"].as_str().unwrap_or_default().to_string(),
                        image: v["Image"].as_str().unwrap_or_default().to_string(),
                        state: v["State"].as_str().unwrap_or_default().to_string(),
                        status: v["Status"].as_str().unwrap_or_default().to_string(),
                    });
                }
            }
        }
        _ => return Json(CasaResult::err(500, "cannot reach docker daemon")),
    }
    Json(CasaResult::ok(list))
}

pub async fn inspect_container(Path(id): Path<String>) -> Json<CasaResult<serde_json::Value>> {
    let out = std::process::Command::new("docker").args(["inspect", &id]).output();
    match out {
        Ok(o) if o.status.success() => {
            match serde_json::from_slice::<serde_json::Value>(&o.stdout) {
                Ok(arr) => {
                    let mut obj = arr.get(0).cloned().unwrap_or(arr);
                    // container disk usage: docker ps -s gives "1.2GB (virtual 248MB)";
                    // merge as "_rustasa_size" so the frontend detail sheet can show it.
                    if let Ok(sz) = std::process::Command::new("docker")
                        .args(["ps","-a","-s","--filter",&format!("id={}",id),"--format","{{.Size}}"])
                        .output()
                    {
                        if sz.status.success() {
                            let s = String::from_utf8_lossy(&sz.stdout).trim().to_string();
                            if !s.is_empty() {
                                if let Some(map) = obj.as_object_mut() {
                                    map.insert("_rustasa_size".into(), serde_json::Value::String(s));
                                }
                            }
                        }
                    }
                    Json(CasaResult::ok(obj))
                }
                Err(e) => Json(CasaResult::err(500, &e.to_string())),
            }
        }
        _ => Json(CasaResult::err(500, "inspect failed")),
    }
}


pub async fn start_container(Path(id): Path<String>) -> Json<CasaResult<String>> {
    // resolve the container name so the crash-monitor can suppress its alarm
    let name = container_name_of(&id);
    crate::api::notify::mark_expected("container", &name);
    let ok = std::process::Command::new("docker")
        .args(["start", &id])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if ok {
        Json(CasaResult::ok("started".into()))
    } else {
        Json(CasaResult::err(500, "start failed"))
    }
}

pub async fn stop_container(Path(id): Path<String>) -> Json<CasaResult<String>> {
    let name = container_name_of(&id);
    crate::api::notify::mark_expected("container", &name);
    let ok = std::process::Command::new("docker")
        .args(["stop", &id])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if ok {
        Json(CasaResult::ok("stopped".into()))
    } else {
        Json(CasaResult::err(500, "stop failed"))
    }
}

pub async fn restart_container(Path(id): Path<String>) -> Json<CasaResult<String>> {
    let name = container_name_of(&id);
    crate::api::notify::mark_expected("container", &name);
    let ok = std::process::Command::new("docker")
        .args(["restart", &id])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if ok {
        Json(CasaResult::ok("restarted".into()))
    } else {
        Json(CasaResult::err(500, "restart failed"))
    }
}

/// POST /v1/docker/containers/:id/delete — remove the container, KEEPING data.
/// Running containers are stopped FIRST (no -f / SIGKILL: qBittorrent and
/// friends get a clean SIGTERM so in-flight writes flush). Plain `docker rm`
/// without -v: bind-mounted host dirs and named volumes survive; only the
/// container's writable layer goes. The host↔container mapping ends because
/// the container object itself is gone — exactly the qBittorrent case.
pub async fn delete_container(Path(id): Path<String>) -> Json<CasaResult<String>> {
    let name = container_name_of(&id);
    let out = tokio::task::spawn_blocking(move || {
        // stop first if running (docker rm refuses running containers)
        let running = std::process::Command::new("docker")
            .args(["inspect", "--format", "{{.State.Running}}", &id])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "true")
            .unwrap_or(false);
        if running {
            crate::api::notify::mark_expected_for("container", &name, 120);
            let st = std::process::Command::new("docker").args(["stop", &id]).output();
            if let Ok(o) = st {
                if !o.status.success() {
                    return (
                        false,
                        format!(
                            "停止容器失败: {}",
                            String::from_utf8_lossy(&o.stderr).trim()
                        ),
                    );
                }
            }
        }
        let rm = std::process::Command::new("docker")
            .args(["rm", &id]) // deliberately NO -v: never touch volumes
            .output();
        match rm {
            Ok(o) => {
                let all = format!(
                    "{}{}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                );
                (o.status.success(), all)
            }
            Err(e) => (false, e.to_string()),
        }
    })
    .await
    .unwrap_or((false, "docker rm failed".to_string()));
    let (ok, all) = out;
    if ok {
        Json(CasaResult::ok("deleted".into()))
    } else {
        let msg = all.lines().filter(|l| !l.trim().is_empty()).next_back()
            .unwrap_or("remove failed").to_string();
        Json(CasaResult::err(500, &msg))
    }
}

#[derive(Serialize)]
pub struct BackupResult {
    /// absolute path of the backup file inside the rustasa data volume
    pub path: String,
    /// how many containers were captured
    pub containers: usize,
    /// human-readable file size
    pub size: String,
    /// "YYYY-MM-DD HH:MM" (UTC-naive, same style as the rest of the UI)
    pub at: String,
}

fn fmt_bytes(n: u64) -> String {
    if n >= 1024 * 1024 {
        format!("{:.1} MB", n as f64 / 1024.0 / 1024.0)
    } else if n >= 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{} B", n)
    }
}

/// POST /v1/docker/backup — one-shot backup of EVERY container's config
/// (full `docker inspect` JSON: image, cmd, env, ports, mounts, restart policy),
/// written into the rustasa data volume. Data (bind mounts / volumes) is NOT
/// copied — that is the point: config only, so storage never balloons.
pub async fn backup_containers(headers: axum::http::HeaderMap) -> Json<CasaResult<BackupResult>> {
    if crate::api::auth::guard(&headers).is_err() {
        return Json(CasaResult::err(401, "未登录"));
    }
    let res = tokio::task::spawn_blocking(|| -> Result<BackupResult, String> {
        let ids_out = std::process::Command::new("docker")
            .args(["ps", "-aq"])
            .output()
            .map_err(|e| format!("docker 执行失败: {}", e))?;
        if !ids_out.status.success() {
            return Err("无法列出容器（docker daemon 无响应？）".into());
        }
        let ids: Vec<String> = String::from_utf8_lossy(&ids_out.stdout)
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        if ids.is_empty() {
            return Err("当前没有任何容器，无需备份".into());
        }
        let insp = std::process::Command::new("docker")
            .arg("inspect")
            .args(&ids)
            .output()
            .map_err(|e| format!("docker inspect 失败: {}", e))?;
        if !insp.status.success() {
            return Err("docker inspect 失败".into());
        }
        // pretty-print for readability; trivial extra bytes
        let raw: serde_json::Value = serde_json::from_slice(&insp.stdout)
            .map_err(|e| format!("解析 inspect 输出失败: {}", e))?;
        let json = serde_json::to_string_pretty(&raw).unwrap_or_else(|_| "{}".into());
        let ts = crate::api::notify::now_secs();
        let dir = "/var/lib/rustasa/backups";
        std::fs::create_dir_all(dir).map_err(|e| format!("创建备份目录失败: {}", e))?;
        let path = format!("{}/docker-configs-{}.json", dir, ts);
        std::fs::write(&path, &json).map_err(|e| format!("写入备份失败: {}", e))?;
        let n = raw.as_array().map(|a| a.len()).unwrap_or(ids.len());
        Ok(BackupResult {
            path,
            containers: n,
            size: fmt_bytes(json.len() as u64),
            // epoch seconds as string — the UI localizes it (B14)
            at: ts.to_string(),
        })
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));
    match res {
        Ok(r) => {
            // persistent notification so the bell shows where the file landed
            crate::api::notify::push_info(
                "容器配置已备份",
                vec![
                    format!("已保存 {} 个容器的完整配置（不含数据）", r.containers),
                    format!("备份文件：{}", r.path),
                    format!("大小：{}（文件名时间戳即备份时刻）", r.size),
                    "恢复提示：文件为 docker inspect 原始 JSON，可用 docker run 参数或 compose 对照重建容器".into(),
                ],
            );
            Json(CasaResult::ok(r))
        }
        Err(e) => Json(CasaResult::err(500, &e)),
    }
}

/// Resolve a container id (prefix ok) to its name for the notification center.
fn container_name_of(id: &str) -> String {
    let out = std::process::Command::new("docker")
        .args(["inspect", "--format", "{{.Name}}", id])
        .output();
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .trim()
            .trim_start_matches('/')
            .to_string(),
        _ => id.to_string(),
    }
}

#[derive(Serialize)]
pub struct UpdateResult {
    pub name: String,
    pub log: String,
}

/// One-shot upgrade of a single container via Watchtower:
/// `docker run --rm ... containrrr/watchtower --run-once --cleanup <name>`
pub async fn update_container(Path(id): Path<String>) -> Json<CasaResult<UpdateResult>> {
    let name = match std::process::Command::new("docker")
        .args(["inspect", "--format", "{{.Name}}", &id])
        .output()
    {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .trim()
            .trim_start_matches('/')
            .to_string(),
        _ => return Json(CasaResult::err(500, "cannot inspect container")),
    };
    // watchtower stops/recreates the container — suppress the crash alarm for
    // the whole pull+recreate duration
    crate::api::notify::mark_expected_for("container", &name, 600);
    if name.is_empty() {
        return Json(CasaResult::err(500, "container name is empty"));
    }
    // --include-stopped is only needed (and only understood by newer watchtower)
    // when the target container is stopped; passing it for a running container
    // makes old watchtower versions fail with "flag provided but not defined".
    let stopped = match std::process::Command::new("docker")
        .args(["inspect", "--format", "{{.State.Running}}", &id])
        .output()
    {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim() == "false",
        _ => false,
    };
    let name2 = name.clone();
    let out = tokio::task::spawn_blocking(move || {
        let mut extra: Vec<String> = vec![
            "run".into(), "--rm".into(),
            "-v".into(), "/var/run/docker.sock:/var/run/docker.sock".into(),
            "containrrr/watchtower:latest".into(),
            "--run-once".into(), "--cleanup".into(),
        ];
        if stopped {
            extra.push("--include-stopped".into());
        }
        extra.push(name2.clone());
        let mut out = std::process::Command::new("docker").args(&extra).output();
        // old watchtower rejects --include-stopped entirely: retry once without it
        if let Ok(o) = &out {
            if !o.status.success() {
                let text = format!(
                    "{}{}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                );
                if stopped && text.contains("flag provided but not defined") {
                    let mut retry: Vec<String> = extra.clone();
                    retry.retain(|a| a != "--include-stopped");
                    out = std::process::Command::new("docker").args(&retry).output();
                }
            }
        }
        out
    })
    .await;
    let (ok, all) = match out {
        Ok(Ok(o)) => (
            o.status.success(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
        ),
        Ok(Err(e)) => return Json(CasaResult::err(500, &e.to_string())),
        Err(e) => return Json(CasaResult::err(500, &e.to_string())),
    };
    let lines: Vec<&str> = all.lines().filter(|l| !l.trim().is_empty()).collect();
    let log = lines.last().copied().unwrap_or("done").to_string();
    if ok {
        Json(CasaResult::ok(UpdateResult { name, log }))
    } else {
        Json(CasaResult::err(500, &format!("update failed: {}", log)))
    }
}
#[derive(Serialize)]
pub struct ImageInfo {
    /// image ID (sha256…, short form) — one row per image, tags merged
    pub id: String,
    /// all repo:tag refs pointing at this image ID, comma-joined
    pub refs: String,
    /// true when any tag is referenced by a container
    pub used: bool,
    pub size: String,
}

pub async fn list_images() -> Json<CasaResult<Vec<ImageInfo>>> {
    let img_out = std::process::Command::new("docker")
        .args(["images", "--format", "{{json .}}"]).output();
    let con_out = std::process::Command::new("docker")
        .args(["ps", "-a", "--format", "{{.Image}}"]).output();
    let mut used_set = std::collections::HashSet::new();
    if let Ok(o) = con_out {
        if o.status.success() {
            for line in String::from_utf8_lossy(&o.stdout).lines() {
                used_set.insert(line.trim().to_string());
            }
        }
    }
    let mut list: Vec<ImageInfo> = Vec::new();
    match img_out {
        Ok(o) if o.status.success() => {
            let text = String::from_utf8_lossy(&o.stdout);
            for line in text.lines() {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                    let repo = v["Repository"].as_str().unwrap_or_default().to_string();
                    let tag = v["Tag"].as_str().unwrap_or_default().to_string();
                    let id = v["ID"].as_str().unwrap_or_default().to_string();
                    let size = v["Size"].as_str().unwrap_or_default().to_string();
                    let refstr = if tag.is_empty() || tag == "<none>" {
                        repo.clone()
                    } else {
                        format!("{}:{}", repo, tag)
                    };
                    // a container may reference the image by bare repo name ("nginx") vs "nginx:latest"
                    let this_used = used_set.contains(&refstr)
                        || (!repo.is_empty() && used_set.iter().any(|u| {
                            u == &repo || u.strip_prefix(&format!("{}:", repo)).is_some()
                        }));
                    // merge rows pointing at the same image ID (e.g. :v0.7 and :latest)
                    if let Some(existing) = list.iter_mut().find(|e| e.id == id) {
                        if !refstr.is_empty() {
                            if existing.refs.is_empty() {
                                existing.refs = refstr;
                            } else if !existing.refs.contains(&refstr) {
                                existing.refs = format!("{}, {}", existing.refs, refstr);
                            }
                        }
                        existing.used = existing.used || this_used;
                    } else {
                        list.push(ImageInfo { id, refs: refstr, used: this_used, size });
                    }
                }
            }
        }
        _ => return Json(CasaResult::err(500, "cannot reach docker daemon")),
    }
    Json(CasaResult::ok(list))
}

/// DELETE /v1/docker/images/:id — remove an image (all its tags). `force=false`
/// so docker itself refuses when any container (even stopped) references it.
pub async fn delete_image(Path(id): Path<String>) -> Json<CasaResult<String>> {
    let out = tokio::task::spawn_blocking(move || {
        std::process::Command::new("docker")
            .args(["rmi", &id])
            .output()
    })
    .await;
    let (ok, all) = match out {
        Ok(Ok(o)) => (
            o.status.success(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
        ),
        _ => return Json(CasaResult::err(500, "docker rmi failed")),
    };
    if ok {
        Json(CasaResult::ok("removed".into()))
    } else {
        let msg = all.lines().filter(|l| !l.trim().is_empty()).next_back()
            .unwrap_or("image is in use").to_string();
        Json(CasaResult::err(500, &msg))
    }
}
