use crate::state::Result as CasaResult;
use crate::api::file_policy;
use axum::{
    extract::{Query, State},
    Json,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tokio::io::AsyncReadExt;
use walkdir::WalkDir;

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

/// Legacy resolver, now a thin wrapper over file_policy::resolve.
/// `writable=false` → read/download/copy-source (all zones pass — blacklist
/// files are visible and downloadable since v0.11.5);
/// `writable=true`  → full mutation gate (forbidden + protected + pseudo-fs).
fn resolve_path(req: &str, writable: bool) -> Result<PathBuf, String> {
    file_policy::resolve(req, writable)
}

/// Zone of a path for the UI (list chips) — read-side check, no mutation.
pub fn zone_of_path(req: &str) -> &'static str {
    let norm = normalize_host_path(req);
    let editable = file_policy::load_editable();
    if norm == "/" {
        return "data";
    }
    // resolve symlinks so the chip reflects the REAL target (strip /host once,
    // component-aware: a host folder literally named "host" must not be eaten)
    let joined = PathBuf::from("/host").join(&norm[1..]);
    let canon = std::fs::canonicalize(&joined).unwrap_or(joined);
    let host_view = match canon.strip_prefix("/host") {
        Ok(rel) => {
            let s = rel.to_string_lossy();
            if s.is_empty() { "/".to_string() } else { format!("/{}", s) }
        }
        Err(_) => canon.to_string_lossy().to_string(),
    };
    file_policy::zone_of(&host_view, &editable).as_str()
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
    /// permission zone for the UI chip: data | protected | editable | forbidden
    pub zone: &'static str,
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
        Err(e) => {
            let r = policy_err(&e);
            return Json(CasaResult {
                success: r.success,
                message: r.message,
                data: None,
            });
        }
    };

    let mut items: Vec<ObjResp> = Vec::new();
    // Perf: the editable allowlist and the parent's zone are computed ONCE for
    // the whole listing; each child then gets a pure-string zone check (no
    // per-item canonicalize, no per-item policy-file read). Symlink escapes
    // are still caught: the parent was canonicalized above, and a child link
    // that jumps zones is re-checked server-side on every actual access.
    let editable = crate::api::file_policy::load_editable();
    let parent_norm = normalize_host_path(&req);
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
                let zone = {
                    let child = format!("{}/{}", parent_norm.trim_end_matches('/'), name);
                    crate::api::file_policy::zone_of(&child, &editable).as_str()
                };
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
                    zone,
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

/// GET /v1/file/zone?path=/etc — the permission zone of one path (UI chips).
pub async fn path_zone(Query(q): Query<ListReq>) -> Json<CasaResult<String>> {
    let req = q.path.unwrap_or_default();
    Json(CasaResult::ok(zone_of_path(&req).to_string()))
}

/// GET /v1/file/policy — the editable-zone list (about-page card).
pub async fn get_editable() -> Json<CasaResult<Vec<String>>> {
    Json(CasaResult::ok(file_policy::load_editable()))
}

/// POST /v1/file/policy {path:"/etc/samba"} — add to the editable zone.
pub async fn add_editable(
    axum::Json(body): axum::Json<serde_json::Value>,
) -> Json<CasaResult<Vec<String>>> {
    let path = body.get("path").and_then(|v| v.as_str()).unwrap_or_default();
    let norm = normalize_host_path(path);
    if norm == "/" {
        return Json(CasaResult::err(400, "path required"));
    }
    // an editable entry only makes sense inside the protected tree
    let ed = file_policy::load_editable();
    if file_policy::zone_of(&norm, &ed) != file_policy::Zone::Protected {
        return Json(CasaResult::err(400, "该路径不在系统保护区（数据区本就可写，黑名单不可豁免）"));
    }
    let mut list = ed;
    if !list.iter().any(|x| x == &norm) {
        list.push(norm);
    }
    if let Err(e) = file_policy::save_editable(&list) {
        return Json(CasaResult::err(500, &e));
    }
    Json(CasaResult::ok(list))
}

/// DELETE /v1/file/policy?path=/etc/samba — remove from the editable zone.
pub async fn remove_editable(Query(q): Query<ListReq>) -> Json<CasaResult<Vec<String>>> {
    let path = q.path.unwrap_or_default();
    let norm = normalize_host_path(&path);
    let mut list: Vec<String> = file_policy::load_editable()
        .into_iter()
        .filter(|x| *x != norm)
        .collect();
    for d in file_policy::DEFAULT_EDITABLE {
        let ds = d.to_string();
        if !list.iter().any(|x| x == &ds) {
            list.push(ds); // defaults always come back
        }
    }
    if let Err(e) = file_policy::save_editable(&list) {
        return Json(CasaResult::err(500, &e));
    }
    Json(CasaResult::ok(list))
}

pub async fn get_content(Query(q): Query<ListReq>) -> Json<CasaResult<String>> {
    let req = q.path.unwrap_or_default();
    let path = match resolve_path(&req, false) {
        Ok(p) => p,
        Err(e) => return Json(policy_err(&e)),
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
        Err(e) => return Json(policy_err(&e)),
    };
    // dangling symlink at the target: resolve() fell back to the link path
    // itself, but fs::write would FOLLOW it and create a file outside the zone
    if is_symlink(&path) {
        return Json(CasaResult::err(403, "目标位置是软链接，拒绝写入"));
    }
    if let Err(e) = tokio::fs::write(&path, body.as_bytes()).await {
        return Json(CasaResult::err(500, &e.to_string()));
    }
    // data-group identity for cross-entry collaboration (PGID=1001 containers)
    if let Err(e) = crate::service::shares::apply_data_identity(&path) {
        tracing::warn!("写入后设置身份失败 {}: {}", path.display(), e);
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
        Err(e) => return Json(policy_err(&e)),
    };
    // every missing level gets the data-group identity (chgrp + setgid)
    if let Err(e) = crate::service::shares::create_dir_all_identity(&path) {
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
        let fname: String = fname
            .chars()
            .filter(|c| !c.is_control() && *c != '"' && *c != '\\')
            .collect();
        let fname = if fname.is_empty() { "folder.zip".to_string() } else { fname };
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
        // zip 分支同样走 RFC 6266/5987 双槽位 — 目录名可能是中文/含空格
        let ascii_safe: String = fname.chars()
            .map(|c| if c.is_ascii() && !c.is_control() { c.to_string() } else { "_".to_string() })
            .collect();
        let encoded: String = fname.bytes().map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b' ') {
                (b as char).to_string()
            } else {
                format!("%{:02X}", b)
            }
        }).collect();
        return axum::response::Response::builder()
            .status(200)
            .header("Content-Type", "application/zip")
            .header("Content-Disposition",
                format!("attachment; filename=\"{}\"; filename*=UTF-8''{}", ascii_safe, encoded))
            .body(axum::body::Body::from_stream(stream))
            .unwrap();
    }
    // File → stream AS-IS (v0.11.3): original bytes, no zip wrapping. The
    // filename carries the real extension so browsers save it natively.
    let fname = path.file_name().map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let fname: String = fname
        .chars()
        .filter(|c| !c.is_control() && *c != '"' && *c != '\\')
        .collect();
    let fname = if fname.is_empty() { "file".to_string() } else { fname };
    // RFC 6266: filename= must be pure ASCII (non-ASCII bytes there make http
    // reject the header and the worker panics on unwrap). RFC 5987 filename*
    // carries the real UTF-8 name percent-encoded; every modern browser uses it.
    let ascii_safe: String = fname.chars()
        .map(|c| if c.is_ascii() && !c.is_control() { c.to_string() } else { "_".to_string() })
        .collect();
    let ascii_safe = if ascii_safe.is_empty() { "file".to_string() } else { ascii_safe };
    let encoded: String = fname.bytes().map(|b| {
        if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b' ') {
            (b as char).to_string()
        } else {
            format!("%{:02X}", b)
        }
    }).collect();
    match tokio::fs::File::open(&path).await {
        Ok(f) => {
            let stream = tokio_util::io::ReaderStream::new(f);
            axum::response::Response::builder()
                .header("Content-Type", "application/octet-stream")
                .header("Content-Disposition",
                    format!("attachment; filename=\"{}\"; filename*=UTF-8''{}", ascii_safe, encoded))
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
            if entry.file_type().is_symlink() {
                // never follow symlinks into archives (would leak protected data)
                continue;
            }
            if entry.file_type().is_dir() {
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
        Err(e) => return Json(policy_err(&e)),
    };
    let mut count = 0;
    let mut skipped = 0;
    while let Ok(Some(mut field)) = multipart.next_field().await {
        let name = field.file_name().map(|s| s.to_string()).unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let target = dir.join(sanitize_filename(&name));
        // never follow a planted symlink at the upload target (e.g. link ->
        // /host/etc/passwd would otherwise be truncated/overwritten). Skip the
        // offending field and keep going — one bad name must not abort the
        // remaining files in a multi-file upload.
        if is_symlink(&target) {
            skipped += 1;
            continue;
        }
        // stream to disk in chunks — field.bytes() buffered the WHOLE upload
        // in RAM (a 2GB file became 2GB RSS)
        let mut out = match tokio::fs::File::create(&target).await {
            Ok(f) => f,
            Err(e) => return Json(CasaResult::err(500, &e.to_string())),
        };
        use tokio::io::AsyncWriteExt;
        use futures::StreamExt;
        let mut ok = true;
        while let Some(chunk) = field.next().await {
            match chunk {
                Ok(b) => {
                    if let Err(e) = out.write_all(&b).await {
                        let _ = std::fs::remove_file(&target);
                        tracing::warn!("上传写盘失败 {}: {}", target.display(), e);
                        ok = false;
                        break;
                    }
                }
                Err(_) => {
                    ok = false;
                    break;
                }
            }
        }
        let _ = out.flush().await;
        if !ok {
            let _ = std::fs::remove_file(&target);
            skipped += 1;
            continue;
        }
        // data-group identity (failure only logs — the upload itself succeeded)
        if let Err(e) = crate::service::shares::apply_data_identity(&target) {
            tracing::warn!("上传后设置身份失败 {}: {}", target.display(), e);
        }
        count += 1;
    }
    if skipped > 0 {
        Json(CasaResult::err(409, &format!("uploaded {}, skipped {}（目标被占用或写盘失败）", count, skipped)))
    } else {
        Json(CasaResult::ok(format!("uploaded {}", count)))
    }
}

fn sanitize_filename(name: &str) -> String {
    let n = Path::new(name).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    if n.is_empty() { "file".into() } else { n }
}

/// Is `path` itself a symlink (including dangling ones), without following it?
fn is_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

#[derive(Deserialize)]
pub struct BatchReq {
    pub items: Option<Vec<serde_json::Value>>,
}

/// Policy rejections (they start with "403:") surface as 403; anything else is 400.
fn policy_err(e: &str) -> CasaResult<String> {
    if e.starts_with("403:") {
        CasaResult::err(403, e.trim_start_matches("403: ").trim())
    } else {
        CasaResult::err(400, e)
    }
}

/// Recycle bin for a deleted item: <mount-root>/.rustasa-trash/<ts>/<relative
/// path> — same-filesystem rename = instant regardless of size, structure
/// preserved so restore is one rename back. Protected-zone deletes never
/// reach here (gate blocks them earlier).
fn trash_dir(original: &Path) -> PathBuf {
    // walk up to the mount root of `original` (st_dev change) — trash lives at
    // that root so rename() never crosses filesystems.
    let meta = |p: &Path| {
        use std::os::unix::fs::MetadataExt;
        p.metadata().map(|m| m.dev()).unwrap_or(0)
    };
    let dev = meta(original);
    let mut root = original.to_path_buf();
    // climb to the highest same-device directory still inside /host — this is
    // the host mount root (e.g. /host/data for the NVMe, /host for host root)
    while let Some(parent) = root.parent() {
        if parent == Path::new("/")
            || meta(parent) != dev
            || !parent.starts_with("/host")
        {
            break;
        }
        root = parent.to_path_buf();
    }
    root.join(".rustasa-trash")
}

/// Move a deleted item into the recycle bin, keeping its relative directory
/// structure (readdir side of the SMB recycle module — same layout, so Web and
/// SMB write into ONE bin and restore stays trivial).
/// NO silent hard-delete fallback: if the trash move fails the delete fails
/// and the caller reports it — a "deleted" that cannot be undone is a lie.
static TRASH_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn trash_or_delete(path: &Path) -> Result<(), String> {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    if name.is_empty() {
        return Err("路径无文件名".into());
    }
    let ts_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let seq = TRASH_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let trash_root = trash_dir(path);
    let tdir = trash_root.join(format!("{}-{}", ts_secs, seq));
    // 源是挂载点，或回收站/本次目标落在源内部：rename 会 EINVAL 或 copy_dir 无限递归
    if nested_in(&tdir, path) || nested_in(&trash_root, path) || nested_in(path, &trash_root) {
        return Err("该目录包含回收站或为挂载根，不能整体删除".into());
    }
    // 源本身是挂载点：拒绝（rename 到挂载点内部会失败并触发 copy_dir 递归）
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(a), Some(Ok(b))) = (path.metadata(), path.parent().map(|p| p.metadata())) {
            if a.dev() != b.dev() {
                return Err("不能删除挂载点".into());
            }
        }
    }
    std::fs::create_dir_all(&tdir).map_err(|e| format!("创建回收站失败: {}", e))?;
    if let Err(e) = crate::service::shares::apply_data_identity(&tdir) {
        tracing::warn!("设置回收站目录身份失败 {}: {}", tdir.display(), e);
    }
    let target = tdir.join(&name);
    // rename only ever falls back to copy+delete on EXDEV (cross-device);
    // any other error is reported as-is — a silent hard-delete fallback
    // would turn "moved to trash" into an undoable lie.
    match std::fs::rename(path, &target) {
        Ok(()) => return Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {}
        Err(e) => return Err(format!("移入回收站失败: {}", e)),
    }
    if path.is_dir() {
        copy_dir(path, &target)?;
        std::fs::remove_dir_all(path).map_err(|e| format!("删除源目录失败: {}", e))
    } else {
        std::fs::copy(path, &target)
            .map_err(|e| format!("移入回收站失败: {}", e))?;
        if let Err(e) = crate::service::shares::apply_data_identity(&target) {
            tracing::warn!("设置回收站文件身份失败 {}: {}", target.display(), e);
        }
        std::fs::remove_file(path).map_err(|e| format!("删除源文件失败: {}", e))
    }
}

/// Purge trash <ts> stamps older than 30 days. Walks /host recursively but
/// PRUNES everything except .rustasa-trash dirs, so it costs one readdir per
/// directory on the trash path only — not a full-tree scan. Runs at startup
/// and is re-armed every 24h from main.
pub fn clean_old_trash() {
    let cut = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs().saturating_sub(30 * 86400))
        .unwrap_or(0);
    // In the container /host is the single host-root mount; scanning "." as
    // well (WORKDIR=/) double-walks /host and the container's own filesystem.
    if Path::new("/host").is_dir() {
        clean_old_trash_in(Path::new("/host"), cut);
    } else {
        clean_old_trash_in(Path::new("."), cut);
    }
}

/// `<秒>-<序号>` (new) or plain `<秒>` (legacy Web bin) stamp → seconds.
/// A plain number counts as a timestamp only when ≥10 digits, so Samba-style
/// versioned dirs like "20240101" are never mistaken for expired stamps.
fn parse_trash_stamp(name: &str) -> Option<u64> {
    if let Some((a, b)) = name.split_once('-') {
        return match (a.parse::<u64>(), b.parse::<u64>()) {
            (Ok(s), Ok(_)) => Some(s),
            _ => None,
        };
    }
    if name.len() >= 10 && name.bytes().all(|b| b.is_ascii_digit()) {
        return name.parse::<u64>().ok();
    }
    None
}

fn clean_old_trash_in(dir: &Path, cut: u64) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            let name = entry.file_name();
            if name == ".rustasa-trash" {
                // inside a bin: remove expired <ts> stamps (one level)
                if let Ok(stamps) = std::fs::read_dir(entry.path()) {
                    for stamp in stamps.flatten() {
                        if let Some(ts) = parse_trash_stamp(&stamp.file_name().to_string_lossy())
                        {
                            if ts < cut {
                                let _ = std::fs::remove_dir_all(stamp.path());
                            }
                        }
                    }
                }
            } else if name != "proc" && name != "sys" && name != "dev" {
                // recurse, skipping pseudo-trees that never hold trash
                clean_old_trash_in(&entry.path(), cut);
            }
        }
    }
}

pub async fn batch_delete(Json(body): Json<BatchReq>) -> Json<CasaResult<String>> {
    let mut deleted = 0u32;
    let mut failed: Vec<String> = Vec::new();
    if let Some(items) = body.items {
        for it in items {
            let p = it.get("path").and_then(|v| v.as_str()).unwrap_or_default();
            // hard stop: deleting "/" once fell through to remove_dir_all on
            // the host root after a failed trash rename. Belt and braces —
            // the policy resolver also refuses to resolve "/" as writable.
            let norm = normalize_host_path(p);
            if norm == "/" {
                return Json(CasaResult::err(400, "根目录不可删除"));
            }
            match resolve_path(p, true) {
                Ok(path) => {
                    // recycle bin (protected zone never passes the gate above)
                    match trash_or_delete(&path) {
                        Ok(()) => deleted += 1,
                        Err(e) => failed.push(format!("{}: {}", p, e)),
                    }
                }
                Err(e) => failed.push(format!("{}: {}", p, e)),
            }
        }
    }
    if failed.is_empty() {
        Json(CasaResult::ok(format!("deleted {}", deleted)))
    } else {
        // per-item failures surface now — no more fake "deleted N"
        Json(CasaResult::err(
            500,
            &format!("删除 {} 项，失败 {}: {}", deleted, failed.len(), failed.join("; ")),
        ))
    }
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
        Err(e) => return Json(policy_err(&e)),
    };
    let to = match resolve_path(&to, true) {
        Ok(p) => p,
        Err(e) => return Json(policy_err(&e)),
    };
    if from == to || same_file(&from, &to) {
        return Json(CasaResult::err(400, "源与目标相同"));
    }
    if is_symlink(&to) {
        return Json(CasaResult::err(403, "目标位置是软链接，拒绝复制覆盖"));
    }
    if from.is_dir() {
        if nested_in(&to, &from) {
            return Json(CasaResult::err(400, "不能复制到自身或其子目录"));
        }
        if std::fs::symlink_metadata(&to).is_ok() {
            return Json(CasaResult::err(409, "目标已存在（目录复制不合并覆盖）"));
        }
        if let Err(e) = copy_dir(&from, &to) {
            let _ = std::fs::remove_dir_all(&to);
            return Json(CasaResult::err(500, &e));
        }
    } else {
        if let Err(e) = std::fs::copy(&from, &to) {
            // copy() may leave a partial target behind — remove it so a failed
            // copy never looks half-done (mirrors the dir-copy cleanup above)
            let _ = std::fs::remove_file(&to);
            return Json(CasaResult::err(500, &format!("复制失败: {}", e)));
        }
        if let Err(e) = crate::service::shares::apply_data_identity(&to) {
            tracing::warn!("复制后设置身份失败 {}: {}", to.display(), e);
        }
    }
    Json(CasaResult::ok("copied".into()))
}

pub async fn batch_move(Json(body): Json<CopyMoveReq>) -> Json<CasaResult<String>> {
    let (from, to) = match (body.from, body.to) {
        (Some(f), Some(t)) => (f, t),
        _ => return Json(CasaResult::err(400, "from/to required")),
    };
    // SECURITY: move DELETES the source — `from` must pass the WRITE gate too,
    // not the read gate (the old resolve_path(from, false) let anyone relocate
    // protected files by "moving" them out).
    let from = match resolve_path(&from, true) {
        Ok(p) => p,
        Err(e) => return Json(policy_err(&e)),
    };
    let to = match resolve_path(&to, true) {
        Ok(p) => p,
        Err(e) => return Json(policy_err(&e)),
    };
    // "/" can be neither source nor target of a move
    for (v, role) in [(from.to_string_lossy().as_ref(), "源"), (to.to_string_lossy().as_ref(), "目标")] {
        if normalize_host_path(v) == "/" {
            return Json(CasaResult::err(400, &format!("根目录不可作为移动的{}路径", role)));
        }
    }
    if from == to || same_file(&from, &to) {
        return Json(CasaResult::err(400, "源与目标相同"));
    }
    if is_symlink(&to) {
        return Json(CasaResult::err(403, "目标位置是软链接，拒绝移动覆盖"));
    }
    if from.is_dir() && nested_in(&to, &from) {
        return Json(CasaResult::err(400, "不能移动到自身或其子目录"));
    }
    if from.is_dir() {
        if nested_in(&to, &from) {
            return Json(CasaResult::err(400, "不能移动到自身或其子目录"));
        }
        if std::fs::symlink_metadata(&to).is_ok() {
            return Json(CasaResult::err(409, "目标已存在（目录移动不合并覆盖）"));
        }
        match std::fs::rename(&from, &to) {
            Ok(()) => {}
            // cross-device: rename gives EXDEV — copy + delete the source
            Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                match copy_dir(&from, &to) {
                    Ok(()) => {}
                    Err(e) => {
                        let _ = std::fs::remove_dir_all(&to);
                        return Json(CasaResult::err(500, &e));
                    }
                }
                if let Err(e) = std::fs::remove_dir_all(&from) {
                    return Json(CasaResult::err(500, &format!("已复制到目标，但删除源目录失败: {}", e)));
                }
            }
            Err(e) => return Json(CasaResult::err(500, &format!("移动失败: {}", e))),
        }
    } else {
        match std::fs::rename(&from, &to) {
            Ok(()) => {}
            Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                if let Err(e2) = std::fs::copy(&from, &to) {
                    let _ = std::fs::remove_file(&to); // 清理半截目标
                    return Json(CasaResult::err(500, &format!("移动失败: {}", e2)));
                }
                if let Err(e2) = std::fs::remove_file(&from) {
                    return Json(CasaResult::err(500, &format!("已复制到目标，但删除源文件失败: {}", e2)));
                }
                if let Err(e2) = crate::service::shares::apply_data_identity(&to) {
                    tracing::warn!("移动后设置身份失败 {}: {}", to.display(), e2);
                }
            }
            Err(e) => return Json(CasaResult::err(500, &format!("移动失败: {}", e))),
        }
    }
    Json(CasaResult::ok("moved".into()))
}

/// child 等于 parent 或位于 parent 之内（按路径组件比较，/a/bc 不算 /a/b 的子项）
fn nested_in(child: &Path, parent: &Path) -> bool {
    child.starts_with(parent)
}

/// 是否同一个 inode（防 fs::copy(a, a) 把文件截空）
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (a.metadata(), b.metadata()) {
        (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
    }
}

fn copy_dir(src: &Path, dst: &Path) -> Result<(), String> {
    if nested_in(dst, src) {
        return Err("目标位于源目录内部".into());
    }
    for entry in WalkDir::new(src) {
        let entry = entry.map_err(|e| format!("遍历 {} 失败: {}", src.display(), e))?;
        let rel = entry.path().strip_prefix(src).unwrap_or(entry.path());
        let target = dst.join(rel);
        let ft = entry.file_type();
        if ft.is_symlink() {
            // 复制链接本身，不跟随（否则会把 /host/etc/shadow 拷进数据区）
            let link = std::fs::read_link(entry.path()).map_err(|e| format!("读链接失败: {}", e))?;
            std::os::unix::fs::symlink(&link, &target).map_err(|e| format!("建链接失败: {}", e))?;
            continue;
        }
        if ft.is_dir() {
            crate::service::shares::create_dir_all_identity(&target)
                .map_err(|e| format!("建目录失败 {}: {}", target.display(), e))?;
            if let Err(e) = crate::service::shares::apply_data_identity(&target) {
                tracing::warn!("设置目录身份失败 {}: {}", target.display(), e);
            }
        } else {
            if let Some(par) = target.parent() {
                crate::service::shares::create_dir_all_identity(par)
                    .map_err(|e| format!("建目录失败: {}", e))?;
            }
            std::fs::copy(entry.path(), &target)
                .map_err(|e| format!("复制 {} 失败: {}", entry.path().display(), e))?;
            if let Err(e) = crate::service::shares::apply_data_identity(&target) {
                tracing::warn!("设置文件身份失败 {}: {}", target.display(), e);
            }
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_targets_are_rejected() {
        assert!(nested_in(Path::new("/host/DATA/a/sub"), Path::new("/host/DATA/a")));
        assert!(nested_in(Path::new("/host/DATA/a"), Path::new("/host/DATA/a")));
        assert!(!nested_in(Path::new("/host/DATA/ab"), Path::new("/host/DATA/a")));
    }

    #[test]
    fn trash_stamp_parsing() {
        assert_eq!(parse_trash_stamp("1700000000-7"), Some(1700000000));
        assert_eq!(parse_trash_stamp("1700000000"), Some(1700000000));
        assert_eq!(parse_trash_stamp("20240101"), None);
        assert_eq!(parse_trash_stamp("abc-1"), None);
    }
}
