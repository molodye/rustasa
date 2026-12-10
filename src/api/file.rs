use crate::state::Result as CasaResult;
use axum::{
    extract::{Query, State},
    Json,
};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::PathBuf;
use tokio::io::AsyncReadExt;
use walkdir::WalkDir;

const WRITE_ROOT: &str = "/host";
const READ_ROOT: &str = "/host";

/// Path convention: paths received/returned externally are always unified as "host paths" (e.g. /, /DATA),
/// and are converted to container paths (prefixed with /host) when actually accessed internally in the container.
/// Normalize the externally passed-in path: compatible with the legacy /host prefix, and filter out ".." path segments
/// (per-segment filtering does not corrupt legitimate names containing "..", such as a..b.txt).
pub fn normalize_host_path(req: &str) -> String {
    let s = req.trim().to_string();
    let s = if s == "/host" {
        "/".to_string()
    } else if let Some(r) = s.strip_prefix("/host/") {
        format!("/{}", r)
    } else if s.starts_with('/') {
        s
    } else {
        format!("/{}", s)
    };
    let mut segs: Vec<&str> = Vec::new();
    for seg in s.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                segs.pop();
            }
            x => segs.push(x),
        }
    }
    format!("/{}", segs.join("/"))
}

/// Container path → host path: /host/DATA -> /DATA, /host -> /
fn to_host_path(p: &std::path::Path) -> String {
    normalize_host_path(&p.to_string_lossy())
}

fn resolve_path(req: &str, writable: bool) -> Result<PathBuf, String> {
    let root = if writable { WRITE_ROOT } else { READ_ROOT };
    let base = PathBuf::from(root);

    let clean = normalize_host_path(req);

    let joined = if clean == "/" {
        base.clone()
    } else {
        base.join(&clean[1..])
    };

    match std::fs::canonicalize(&joined) {
        Ok(c) => {
            let root_c = std::fs::canonicalize(&base).unwrap_or_else(|_| base);
            if c.starts_with(&root_c) {
                Ok(c)
            } else {
                Err("path traversal detected".into())
            }
        }
        Err(_) => {
            if joined.starts_with(&base) {
                Ok(joined)
            } else {
                Err("path traversal detected".into())
            }
        }
    }
}

#[derive(Deserialize)]
pub struct ListReq {
    pub path: Option<String>,
    pub index: Option<usize>,
    pub size: Option<usize>,
}

#[derive(Serialize, Clone)]
pub struct ObjResp {
    pub name: String,
    pub isdir: bool,
    pub path: String,
    pub size: u64,
    pub modified: String,
    pub extensions: serde_json::Value,
}

#[derive(Serialize)]
pub struct FsListResp {
    pub content: Vec<ObjResp>,
    pub total: usize,
    pub index: usize,
    pub size: usize,
}

pub async fn dir_path(
    State(state): State<std::sync::Arc<crate::api::router::AppState>>,
    Query(q): Query<ListReq>,
) -> Json<CasaResult<FsListResp>> {
    let req = q.path.unwrap_or_else(|| "/".to_string());
    let index = q.index.unwrap_or(1).max(1);
    let size = q.size.unwrap_or(100).max(1);

    let path = match resolve_path(&req, false) {
        Ok(p) => p,
        Err(e) => return Json(CasaResult::err(400, &e)),
    };

    let mut items: Vec<ObjResp> = Vec::new();
    match std::fs::read_dir(&path) {
        Ok(entries) => {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                let p = e.path();
                let isdir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
                let meta = e.metadata().ok();
                let size = if isdir { 0 } else { meta.as_ref().map(|m| m.len()).unwrap_or(0) };
                let modified = meta
                    .as_ref()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs().to_string())
                    .unwrap_or_else(|| "0".to_string());

                // Externally returned host path (unified handle used by UI for read/write/share/download)
                let p_str = to_host_path(&p);
                let shares = state.shares.lock().unwrap();
                let share = shares.iter().find(|s| s.path == p_str);
                let ext = serde_json::json!({
                    "share": if let Some(s) = share {
                        serde_json::json!({"shared": true, "id": s.id})
                    } else {
                        serde_json::Value::Null
                    },
                    "mounted": false
                });

                items.push(ObjResp {
                    name,
                    isdir,
                    path: p_str,
                    size,
                    modified,
                    extensions: ext,
                });
            }
        }
        Err(e) => return Json(CasaResult::err(500, &format!("read_dir failed: {}", e))),
    }

    items.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));

    let total = items.len();
    let start = ((index - 1) * size).min(total);
    let end = (start + size).min(total);
    let content = items[start..end].to_vec();

    Json(CasaResult::ok(FsListResp { content, total, index, size }))
}

pub async fn get_content(Query(q): Query<ListReq>) -> Json<CasaResult<String>> {
    let req = q.path.unwrap_or_default();
    let path = match resolve_path(&req, false) {
        Ok(p) => p,
        Err(e) => return Json(CasaResult::err(400, &e)),
    };
    let mut f = match tokio::fs::File::open(&path).await {
        Ok(f) => f,
        Err(e) => return Json(CasaResult::err(500, &e.to_string())),
    };
    let mut buf = String::new();
    if f.read_to_string(&mut buf).await.is_err() {
        return Json(CasaResult::err(500, "not a text file"));
    }
    Json(CasaResult::ok(buf))
}

pub async fn put_content(Query(q): Query<ListReq>, body: String) -> Json<CasaResult<String>> {
    let req = q.path.unwrap_or_default();
    let path = match resolve_path(&req, true) {
        Ok(p) => p,
        Err(e) => return Json(CasaResult::err(400, &e)),
    };
    if let Err(e) = tokio::fs::write(&path, body.as_bytes()).await {
        return Json(CasaResult::err(500, &e.to_string()));
    }
    Json(CasaResult::ok("ok".into()))
}

#[derive(Deserialize)]
pub struct CreateDirReq {
    pub path: Option<String>,
}

pub async fn create_dir(Json(body): Json<CreateDirReq>) -> Json<CasaResult<String>> {
    let req = body.path.unwrap_or_default();
    let path = match resolve_path(&req, true) {
        Ok(p) => p,
        Err(e) => return Json(CasaResult::err(400, &e)),
    };
    if let Err(e) = std::fs::create_dir_all(&path) {
        return Json(CasaResult::err(500, &e.to_string()));
    }
    Json(CasaResult::ok("ok".into()))
}

pub async fn download(Query(q): Query<ListReq>) -> axum::response::Response {
    let req = q.path.unwrap_or_default();
    let path = match resolve_path(&req, false) {
        Ok(p) => p,
        Err(_) => return axum::response::Response::builder()
            .status(400).body(axum::body::Body::from("bad path")).unwrap(),
    };
    // Directory → zip the whole tree. zip 0.6's ZipWriter requires Write+Seek, so
    // a fully streaming pipe isn't possible; instead we write the archive to a
    // temp file (bounded by the 1 GB input cap) and stream it to the client via
    // ReaderStream. Peak RSS stays at the copy-buffer size (~KBs), so concurrent
    // large downloads can't OOM the box. The temp file self-deletes after 15 min.
    if path.is_dir() {
        let fname = path.file_name().map(|n| format!("{}.zip", n.to_string_lossy()))
            .unwrap_or_else(|| "folder.zip".to_string());
        let cap: u64 = 1024 * 1024 * 1024; // 1 GB uncompressed-input cap
        let result = tokio::task::spawn_blocking(move || zip_dir(&path, cap)).await;
        let tmp_path = match result {
            Ok(Ok(p)) => p,
            Ok(Err(e)) => return axum::response::Response::builder()
                .status(500).body(axum::body::Body::from(e)).unwrap(),
            Err(e) => return axum::response::Response::builder()
                .status(500).body(axum::body::Body::from(e.to_string())).unwrap(),
        };
        let file = match tokio::fs::File::open(&tmp_path).await {
            Ok(f) => f,
            Err(e) => return axum::response::Response::builder()
                .status(500).body(axum::body::Body::from(e.to_string())).unwrap(),
        };
        // background cleanup: drop the temp file after 15 min (download surely done)
        let cleaner = tmp_path.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(900)).await;
            let _ = tokio::fs::remove_file(&cleaner).await;
        });
        let stream = tokio_util::io::ReaderStream::new(file);
        return axum::response::Response::builder()
            .status(200)
            .header("Content-Type", "application/zip")
            .header("Content-Disposition", format!("attachment; filename=\"{}\"", fname.replace('"', "")))
            .body(axum::body::Body::from_stream(stream))
            .unwrap();
    }
    match tokio::fs::File::open(&path).await {
        Ok(f) => {
            let stream = tokio_util::io::ReaderStream::new(f);
            axum::response::Response::builder()
                .header("Content-Type", "application/octet-stream")
                .body(axum::body::Body::from_stream(stream)).unwrap()
        }
        Err(e) => axum::response::Response::builder()
            .status(500).body(axum::body::Body::from(e.to_string())).unwrap(),
    }
}

/// Zip a directory tree into a temp file (spawn_blocking context).
/// `cap` limits total file bytes fed into the archive (uncompressed input).
/// Exceeding it aborts with an error message. Returns the temp file path;
/// the caller streams it to the client and deletes it afterwards.
fn zip_dir(dir: &PathBuf, cap: u64) -> Result<PathBuf, String> {
    use std::io::Write;
    let tmp = std::env::temp_dir().join(format!(
        "rustasa-zip-{}-{}.zip",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    ));
    let mut written: u64 = 0;
    {
        let f = std::fs::File::create(&tmp).map_err(|e| format!("temp file: {}", e))?;
        let mut w = zip::ZipWriter::new(f);
        let opts = zip::write::FileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        let base = dir.parent().unwrap_or(dir).to_path_buf();
        let it = WalkDir::new(dir).follow_links(false);
        for entry in it {
            if written > cap {
                drop(w);
                let _ = std::fs::remove_file(&tmp);
                return Err("folder too large to zip (>1GB uncompressed). Please download subfolders or single files.".into());
            }
            let entry = match entry {
                Ok(e) => e,
                Err(_) => continue,
            };
            let rel = entry.path().strip_prefix(&base).unwrap_or(entry.path());
            let rels = rel.to_string_lossy().replace('\\', "/");
            if rels.is_empty() || rels == "/" {
                continue;
            }
            if entry.file_type().is_dir() {
                if w.add_directory(&rels, opts).is_err() {
                    continue;
                }
            } else if entry.file_type().is_dir() {
                if w.add_directory(&rels, opts).is_err() {
                    continue;
                }
            } else {
                // pre-check the file size: a single huge file must not slip past
                // the cap (the old code only checked BETWEEN entries)
                let flen = entry.metadata().map(|m| m.len()).unwrap_or(0);
                if written.saturating_add(flen) > cap {
                    drop(w);
                    let _ = std::fs::remove_file(&tmp);
                    return Err("folder too large to zip (>1GB uncompressed). Please download subfolders or single files.".into());
                }
                let mut f = match std::fs::File::open(entry.path()) {
                    Ok(f) => f,
                    Err(_) => continue,
                };
                if w.start_file(&rels, opts).is_err() {
                    continue;
                }
                match std::io::copy(&mut f, &mut w) {
                    Ok(n) => {
                        written += n;
                        if written > cap {
                            drop(w);
                            let _ = std::fs::remove_file(&tmp);
                            return Err("folder too large to zip (>1GB uncompressed). Please download subfolders or single files.".into());
                        }
                    }
                    Err(_) => continue,
                }
            }
        }
        if w.finish().is_err() {
            let _ = std::fs::remove_file(&tmp);
            return Err("zip failed".into());
        }
    }
    Ok(tmp)
}

pub async fn upload(
    Query(q): Query<ListReq>,
    mut multipart: axum::extract::Multipart,
) -> Json<CasaResult<String>> {
    let dir = q.path.unwrap_or_else(|| "/".to_string());
    let dir = match resolve_path(&dir, true) {
        Ok(p) => p,
        Err(e) => return Json(CasaResult::err(400, &e)),
    };
    let mut count = 0;
    while let Ok(Some(field)) = multipart.next_field().await {
        let name = field.file_name().map(|s| s.to_string()).unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let data = match field.bytes().await {
            Ok(b) => b,
            Err(_) => continue,
        };
        let target = dir.join(sanitize_filename(&name));
        if let Err(e) = std::fs::write(&target, data.as_ref()) {
            return Json(CasaResult::err(500, &e.to_string()));
        }
        count += 1;
    }
    Json(CasaResult::ok(format!("uploaded {}", count)))
}

fn sanitize_filename(name: &str) -> String {
    use std::path::Path;
    let n = Path::new(name).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    if n.is_empty() { "file".into() } else { n }
}

#[derive(Deserialize)]
pub struct BatchReq {
    pub items: Option<Vec<serde_json::Value>>,
}

pub async fn batch_delete(Json(body): Json<BatchReq>) -> Json<CasaResult<String>> {
    let mut deleted = 0;
    if let Some(items) = body.items {
        for it in items {
            let p = it.get("path").and_then(|v| v.as_str()).unwrap_or_default();
            if let Ok(path) = resolve_path(p, true) {
                if path.is_dir() {
                    let _ = std::fs::remove_dir_all(&path);
                } else {
                    let _ = std::fs::remove_file(&path);
                }
                deleted += 1;
            }
        }
    }
    Json(CasaResult::ok(format!("deleted {}", deleted)))
}

#[derive(Deserialize)]
pub struct CopyMoveReq {
    pub from: Option<String>,
    pub to: Option<String>,
}

pub async fn batch_copy(Json(body): Json<CopyMoveReq>) -> Json<CasaResult<String>> {
    let (from, to) = match (body.from, body.to) {
        (Some(f), Some(t)) => (f, t),
        _ => return Json(CasaResult::err(400, "from/to required")),
    };
    let from = match resolve_path(&from, false) {
        Ok(p) => p,
        Err(e) => return Json(CasaResult::err(400, &e)),
    };
    let to = match resolve_path(&to, true) {
        Ok(p) => p,
        Err(e) => return Json(CasaResult::err(400, &e)),
    };
    if from.is_dir() {
        copy_dir(&from, &to);
    } else {
        let _ = std::fs::copy(&from, &to);
    }
    Json(CasaResult::ok("copied".into()))
}

pub async fn batch_move(Json(body): Json<CopyMoveReq>) -> Json<CasaResult<String>> {
    let (from, to) = match (body.from, body.to) {
        (Some(f), Some(t)) => (f, t),
        _ => return Json(CasaResult::err(400, "from/to required")),
    };
    let from = match resolve_path(&from, false) {
        Ok(p) => p,
        Err(e) => return Json(CasaResult::err(400, &e)),
    };
    let to = match resolve_path(&to, true) {
        Ok(p) => p,
        Err(e) => return Json(CasaResult::err(400, &e)),
    };
    if from.is_dir() {
        if std::fs::rename(&from, &to).is_err() {
            copy_dir(&from, &to);
            let _ = std::fs::remove_dir_all(&from);
        }
    } else {
        let _ = std::fs::rename(&from, &to);
    }
    Json(CasaResult::ok("moved".into()))
}

fn copy_dir(src: &PathBuf, dst: &PathBuf) {
    for entry in WalkDir::new(src) {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };
        let rel = entry.path().strip_prefix(src).unwrap_or(entry.path());
        let target = dst.join(rel);
        if entry.file_type().is_dir() {
            let _ = std::fs::create_dir_all(&target);
        } else {
            let _ = std::fs::create_dir_all(target.parent().unwrap_or(dst));
            let _ = std::fs::copy(entry.path(), &target);
        }
    }
}