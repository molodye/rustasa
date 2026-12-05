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
                    let obj = arr.get(0).cloned().unwrap_or(arr);
                    Json(CasaResult::ok(obj))
                }
                Err(e) => Json(CasaResult::err(500, &e.to_string())),
            }
        }
        _ => Json(CasaResult::err(500, "inspect failed")),
    }
}


pub async fn start_container(Path(id): Path<String>) -> Json<CasaResult<String>> {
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
    if name.is_empty() {
        return Json(CasaResult::err(500, "container name is empty"));
    }
    let name2 = name.clone();
    let out = tokio::task::spawn_blocking(move || {
        std::process::Command::new("docker")
            .args([
                "run", "--rm",
                "-v", "/var/run/docker.sock:/var/run/docker.sock",
                "containrrr/watchtower:latest",
                "--run-once", "--cleanup", "--include-stopped", &name2,
            ])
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
    pub id: String,
    pub repo: String,
    pub tag: String,
    pub size: String,
    pub used: bool,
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
    let mut list = Vec::new();
    match img_out {
        Ok(o) if o.status.success() => {
            let text = String::from_utf8_lossy(&o.stdout);
            for line in text.lines() {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                    let repo = v["Repository"].as_str().unwrap_or_default().to_string();
                    let tag = v["Tag"].as_str().unwrap_or_default().to_string();
                    let id = v["ID"].as_str().unwrap_or_default().to_string();
                    let size = v["Size"].as_str().unwrap_or_default().to_string();
                    let refstr = if tag.is_empty() { repo.clone() } else { format!("{}:{}", repo, tag) };
                    // fallback: a container created from a bare image name ("nginx") vs image row "nginx:latest"
                    let used = used_set.contains(&refstr)
                        || (!repo.is_empty() && used_set.iter().any(|u| {
                            u == &repo || u.strip_prefix(&format!("{}:", repo)).is_some()
                        }));
                    list.push(ImageInfo { id, repo, tag, size, used });
                }
            }
        }
        _ => return Json(CasaResult::err(500, "cannot reach docker daemon")),
    }
    Json(CasaResult::ok(list))
}
