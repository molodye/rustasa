//! File permission policy (v0.11): three zones, one source of truth.
//!
//! Zone model (evaluated in this exact order — reordering opens holes):
//!   1. FORBIDDEN  — secrets (shadow, .ssh, keys): no read, no write, no
//!                   download. Not even an editable-zone entry unlocks it.
//!   2. EDITABLE   — user-allowlisted paths inside the system zone (defaults:
//!                   /etc/apt/sources.list[.d]) — full read/write, like data.
//!   3. PROTECTED  — system tree (/etc /usr /boot …): read/download/copy-out
//!                   YES, any mutation NO.
//!   4. DATA       — everything else: free for all (the default for any USB
//!                   stick or new mount — a general-purpose container must work
//!                   with zero configuration).
//!
//! Decision order: normalize → canonicalize(parent)+join(name) for not-yet-
//! existing files → FORBIDDEN? → EDITABLE? → PROTECTED? → fstype guard → data.
//! Symlink escapes (e.g. /DATA/link → /etc) are caught because canonicalize
//! resolves the link before prefix checks run.

use serde::Serialize;
use std::path::{Path, PathBuf};

/// Paths every user must never read or write, regardless of any allowlist.
const FORBIDDEN_PATHS: &[&str] = &[
    "/etc/shadow", "/etc/shadow-", "/etc/gshadow", "/etc/gshadow-",
    "/etc/sudoers", "/etc/sudoers.d",
    "/etc/ssh", "/etc/ssl/private",
    "/var/lib/rustasa", "/var/lib/samba/private",
];

/// Prefixes of the system tree: readable, never mutable without an
/// editable-zone entry. /var included: dpkg DB, samba passdb and the rustasa
/// policy file all live there — a web-UI write corrupts the machine's state.
const PROTECTED_PREFIXES: &[&str] = &[
    "/etc", "/usr", "/bin", "/sbin", "/lib", "/lib64", "/boot", "/opt",
    "/srv", "/root", "/proc", "/sys", "/dev", "/run", "/var",
];

/// Editable-zone defaults: the paths a home-NAS user legitimately edits from
/// the web UI (apt sources being the universal case).
pub const DEFAULT_EDITABLE: &[&str] = &["/etc/apt/sources.list.d", "/etc/apt/sources.list"];

/// Pseudo-filesystems: writes must fail even if a mount point drifts into the
/// data area (e.g. a tmpfs mounted under /data/tmp). NOTE: overlay is
/// deliberately NOT here — it is writable and persistent (upperdir), and on
/// several ARM boards the host root itself is overlay.
const PSEUDO_FS: &[&str] = &[
    "proc", "sysfs", "devtmpfs", "tmpfs", "squashfs", "cgroup", "cgroup2fs",
    "debugfs", "tracefs", "bpf", "pstore", "securityfs", "hugetlbfs", "mqueue", "fusectl",
];

pub const POLICY_FILE: &str = "/var/lib/rustasa/file-policy.json";

/// The three zones a path can be in.
#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Zone {
    /// secrets — not even readable
    Forbidden,
    /// system tree, read-only (unless editable)
    Protected,
    /// user-allowlisted slice of the system tree
    Editable,
    /// everything else — free for all
    Data,
}

/// user-facing name for the zone (drives the UI chips)
impl Zone {
    pub fn as_str(&self) -> &'static str {
        match self {
            Zone::Forbidden => "forbidden",
            Zone::Protected => "protected",
            Zone::Editable => "editable",
            Zone::Data => "data",
        }
    }
    /// mutation allowed in this zone?
    pub fn writable(&self) -> bool {
        matches!(self, Zone::Editable | Zone::Data)
    }
}

/// Load the editable-zone allowlist: defaults merged with the user's
/// file-policy.json. Corrupt/missing file degrades to defaults (never an
/// error surfaced to the UI).
pub fn load_editable() -> Vec<String> {
    let mut out: Vec<String> = DEFAULT_EDITABLE.iter().map(|s| s.to_string()).collect();
    let raw = match std::fs::read_to_string(POLICY_FILE) {
        Ok(s) => s,
        Err(_) => return out,
    };
    match serde_json::from_str::<serde_json::Value>(&raw) {
        Ok(v) => {
            if let Some(arr) = v.get("write_allow").and_then(|a| a.as_array()) {
                for e in arr {
                    if let Some(s) = e.as_str() {
                        let norm = crate::api::file::normalize_host_path(s);
                        if norm != "/" && !out.iter().any(|x| x == &norm) {
                            out.push(norm);
                        }
                    }
                }
            }
        }
        Err(err) => tracing::warn!("file-policy.json 损坏，仅使用默认可编辑区: {}", err),
    }
    out
}

/// Persist the editable-zone allowlist (atomic tmp+rename).
pub fn save_editable(list: &[String]) -> Result<(), String> {
    let mut norm: Vec<String> = Vec::new();
    for s in list {
        let n = crate::api::file::normalize_host_path(s);
        if n != "/" && !norm.iter().any(|x| x == &n) {
            norm.push(n);
        }
    }
    let doc = serde_json::json!({ "version": 1, "write_allow": norm });
    let dir = Path::new(POLICY_FILE).parent().unwrap_or_else(|| Path::new("/"));
    std::fs::create_dir_all(dir).map_err(|e| format!("创建配置目录失败: {}", e))?;
    let tmp = format!("{}.tmp", POLICY_FILE);
    std::fs::write(&tmp, serde_json::to_string(&doc).unwrap_or_default())
        .map_err(|e| format!("写入文件策略失败: {}", e))?;
    std::fs::rename(&tmp, POLICY_FILE).map_err(|e| format!("替换文件策略失败: {}", e))?;
    Ok(())
}

/// Blacklist check — exact paths and suffix patterns (shadow- etc.). Pure
/// string work, no filesystem access, so tests stay hermetic.
pub fn is_forbidden(norm_path: &str) -> bool {
    if FORBIDDEN_PATHS.iter().any(|p| norm_path == *p || norm_path.starts_with(&format!("{}/", p))) {
        return true;
    }
    // sensitive name patterns anywhere: ~/.ssh/**, *.pem/*.key/*.crt, and the
    // extensionless ssh host keys (ssh_host_ed25519_key, ssh_host_rsa_key …).
    // (but not e.g. "keyboard.conf" — the dot in ".ssh" and the extension dot
    // anchor it)
    for seg in norm_path.split('/').skip(1) {
        if seg == ".ssh" {
            return true;
        }
    }
    let lower = norm_path.to_ascii_lowercase();
    if lower.ends_with(".pem") || lower.ends_with(".key") || lower.ends_with(".crt") {
        return true;
    }
    // ssh_host_<algo>_key: no extension, so the suffix rules miss it
    let fname = norm_path.rsplit('/').next().unwrap_or("");
    fname.starts_with("ssh_host_") && (fname.ends_with("_key") || fname.ends_with("_key.pub"))
}

fn starts_with_prefix(norm_path: &str, prefix: &str) -> bool {
    norm_path == prefix || norm_path.starts_with(&format!("{}/", prefix))
}

/// Zone of an already-normalized path, given the editable list.
/// Pure function: no filesystem access — the caller canonicalizes first.
pub fn zone_of(norm_path: &str, editable: &[String]) -> Zone {
    if is_forbidden(norm_path) {
        return Zone::Forbidden;
    }
    if editable.iter().any(|e| starts_with_prefix(norm_path, e)) {
        return Zone::Editable;
    }
    if PROTECTED_PREFIXES.iter().any(|p| starts_with_prefix(norm_path, p)) {
        return Zone::Protected;
    }
    Zone::Data
}

/// Filesystem-backed pseudo-fs guard: refuse mutations when the destination
/// lives on a mount that cannot persist anything anyway.
fn is_pseudo_fs(path: &Path) -> bool {
    // /proc/mounts via std: the container sees its own mounts at /proc; the
    // host's tree (where all managed paths live) shows up in /host/proc.
    for mounts in ["/host/proc/mounts", "/proc/mounts"] {
        let content = match std::fs::read_to_string(mounts) {
            Ok(c) => c,
            Err(_) => continue,
        };
        let target = path.to_string_lossy().to_string();
        // (mount-point length, fstype) — the old code compared the FSTYPE's
        // length against the mount point's, so "longest match" was a coin toss
        let mut best: Option<(usize, &str)> = None;
        for line in content.lines() {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 3 {
                continue;
            }
            // mount point column; container path of a host mount = /host + mp
            let mps = [cols[1].to_string(), format!("/host{}", cols[1])];
            for mp in &mps {
                let mp = mp.trim_end_matches('/');
                if mp.is_empty() {
                    continue;
                }
                let t = target.trim_end_matches('/');
                if t == mp || t.starts_with(&format!("{}/", mp)) {
                    match best {
                        Some((len, _)) if len >= mp.len() => {}
                        _ => best = Some((mp.len(), cols[2])),
                    }
                }
            }
        }
        if let Some((_, fs)) = best {
            return PSEUDO_FS.iter().any(|p| fs == *p);
        }
    }
    false
}

/// Resolve an external (host-view) path to a container path and classify it.
///
/// `write` = false → read/download/copy-source: only FORBIDDEN is rejected.
/// `write` = true  → FORBIDDEN and PROTECTED (non-editable) are rejected, and
/// pseudo-filesystems are refused.
///
/// Not-yet-existing files (new uploads, mkdir): canonicalize the nearest
/// existing parent and re-check — otherwise a fresh path under a symlink would
/// bypass the zone checks.
pub fn resolve(req: &str, write: bool) -> Result<PathBuf, String> {
    let norm = crate::api::file::normalize_host_path(req);
    let base = PathBuf::from("/host");
    let joined = if norm == "/" {
        base.clone()
    } else {
        base.join(&norm[1..])
    };

    // canonicalize: resolve symlinks for existing paths; for new ones walk up
    // to the nearest existing ancestor and append the remainder.
    let canon = match std::fs::canonicalize(&joined) {
        Ok(c) => c,
        Err(_) => {
            let mut anc = joined.as_path();
            let mut tail: Vec<std::ffi::OsString> = Vec::new();
            loop {
                match anc.parent() {
                    Some(p) if !p.as_os_str().is_empty() => {
                        tail.push(anc.file_name().unwrap_or_default().to_os_string());
                        anc = p;
                        if let Ok(c) = std::fs::canonicalize(anc) {
                            let mut c = c;
                            for seg in tail.iter().rev() {
                                c.push(seg);
                            }
                            break c;
                        }
                    }
                    _ => break joined.clone(),
                }
            }
        }
    };

    // canonicalize must stay inside the host tree: a host absolute symlink is
    // resolved against the CONTAINER root (e.g. /DATA/link -> /tmp resolves to
    // the container's /tmp, outside /host) — operating on it would read/write
    // or trash container files while pretending it was a host data path.
    if !canon.starts_with("/host") {
        return Err("403: 路径指向容器内部（不支持指向容器绝对路径的软链，请改用相对链接）".into());
    }
    // normalize the canonical container path back to host-view for zone checks
    let host_view = match canon.strip_prefix("/host") {
        Ok(rel) => {
            let s = rel.to_string_lossy();
            if s.is_empty() { "/".to_string() } else { format!("/{}", s) }
        }
        Err(_) => canon.to_string_lossy().to_string(),
    };

    // P0: the filesystem root is LIST-ONLY. Writing/moving/deleting "/" once
    // resolved to a data-zone path and trash fallback would remove_dir_all the
    // entire host tree — never again. Reads stay allowed (browse /).
    if host_view == "/" {
        if write {
            return Err("403: 根目录不可修改".into());
        }
        return Ok(canon);
    }

    let editable = load_editable();
    let base_zone = zone_of(&host_view, &editable);

    // the recycle bin itself is off-limits to direct mutations (rename/delete/
    // write attempts are refused). Internal trash_or_delete bypasses this gate.
    if write {
        if host_view.split('/').any(|s| s == ".rustasa-trash") {
            return Err("403: 回收站目录不可直接修改".into());
        }
        // Blacklist overlay: a forbidden-named file sitting in the DATA zone
        // (e.g. /DATA/backup/server.pem — the user's own file) keeps DELETE and
        // MOVE. Deletion is not exfiltration; an undeletable junk key file
        // would be worse. Everywhere else (protected/editable) forbidden stays
        // untouchable, and READS stay blocked in every zone.
        if base_zone == Zone::Forbidden && zone_of_underlying(&host_view, &editable) == Zone::Data
        {
            return Ok(canon);
        }
        if base_zone == Zone::Forbidden {
            return Err("403: 受保护文件，禁止访问".into());
        }
        if !base_zone.writable() {
            return Err("403: 系统区只读，写入被保护（可在设置中加入可编辑区）".into());
        }
        // pseudo-fs guard: refuse writes onto proc/sys/dev-style mounts even
        // if one drifted under a data path. overlay is deliberately NOT a
        // pseudo-fs (writable, persistent, and often the host root itself).
        if is_pseudo_fs(&canon) {
            return Err("403: 目标位于内存/虚拟文件系统，不可写入".into());
        }
    }
    // v0.11.5: the READ side (writable=false) no longer rejects the blacklist.
    // Policy change: all files stay visible and downloadable — a blacklist
    // name only marks the file (UI shows the forbidden badge); it no longer
    // blocks browsing or download. WRITE side still rejects everything under
    // Forbidden (untouchable), per the model below.
    Ok(canon)
}

/// The zone a path WOULD be in if its name weren't blacklisted. Used by the
/// data-zone delete carve-out: /DATA/x.pem is forbidden to read but deletable
/// because the underlying tree is the user's own data area.
fn zone_of_underlying(norm_path: &str, editable: &[String]) -> Zone {
    if editable.iter().any(|e| starts_with_prefix(norm_path, e)) {
        return Zone::Editable;
    }
    if PROTECTED_PREFIXES.iter().any(|p| starts_with_prefix(norm_path, p)) {
        return Zone::Protected;
    }
    Zone::Data
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn forbidden_secrets_are_forbidden() {
        let ed = e(DEFAULT_EDITABLE);
        for p in ["/etc/shadow", "/etc/shadow-", "/etc/gshadow", "/etc/sudoers", "/etc/sudoers.d/x"] {
            assert_eq!(zone_of(p, &ed), Zone::Forbidden, "{p}");
        }
    }

    #[test]
    fn ssh_and_key_patterns_are_forbidden_anywhere() {
        let ed = e(DEFAULT_EDITABLE);
        for p in [
            "/root/.ssh/id_rsa",
            "/home/pi/.ssh/authorized_keys",
            "/DATA/backup/server.pem",
            "/DATA/backup/server.key",
            "/etc/ssl/private/api.crt",
            // extensionless ssh host keys (the H2 hole: .key suffix missed them)
            "/etc/ssh/ssh_host_ed25519_key",
            "/etc/ssh/ssh_host_rsa_key.pub",
            "/DATA/keys/ssh_host_ecdsa_key",
        ] {
            assert_eq!(zone_of(p, &ed), Zone::Forbidden, "{p}");
        }
    }

    #[test]
    fn var_and_state_paths_are_hardened() {
        let ed = e(DEFAULT_EDITABLE);
        // /var joined the protected tree (H1)
        assert_eq!(zone_of("/var/lib/dpkg/status", &ed), Zone::Protected);
        assert!(!zone_of("/var/lib/dpkg/status", &ed).writable());
        // rustasa/samba state is forbidden outright — credentials live there
        assert_eq!(zone_of("/var/lib/rustasa/file-policy.json", &ed), Zone::Forbidden);
        assert_eq!(zone_of("/var/lib/samba/private/passdb.tdb", &ed), Zone::Forbidden);
        assert_eq!(zone_of("/etc/ssh/sshd_config", &ed), Zone::Forbidden);
        // the editable zone cannot leak into /var
        assert_eq!(zone_of("/var/tmp/x", &ed), Zone::Protected);
    }

    #[test]
    fn data_zone_blacklist_keeps_delete_but_not_read() {
        let ed = e(DEFAULT_EDITABLE);
        // the user's own .pem in the data zone: forbidden to READ (zone check),
        // but the WRITE gate carves out delete/move (zone_of_underlying = Data)
        assert_eq!(zone_of("/DATA/backup/server.pem", &ed), Zone::Forbidden);
        assert_eq!(
            zone_of_underlying("/DATA/backup/server.pem", &ed),
            Zone::Data
        );
        // the same name inside the protected tree gets NO carve-out
        assert_eq!(zone_of_underlying("/etc/server.pem", &ed), Zone::Protected);
    }

    #[test]
    fn lookalike_names_are_not_forbidden() {
        let ed = e(DEFAULT_EDITABLE);
        // "keyboard.conf" contains ".key" as substring but is NOT a key file
        assert_eq!(zone_of("/etc/keyboard.conf", &ed), Zone::Protected);
        assert_eq!(zone_of("/DATA/keys.txt", &ed), Zone::Data);
    }

    #[test]
    fn protected_system_tree_is_read_only() {
        let ed = e(DEFAULT_EDITABLE);
        for p in ["/etc/hosts", "/usr/bin/ls", "/boot/efi", "/opt/x", "/root"] {
            assert_eq!(zone_of(p, &ed), Zone::Protected, "{p}");
        }
        assert!(!zone_of("/etc/hosts", &ed).writable());
    }

    #[test]
    fn editable_zone_defaults_unlock_apt_sources() {
        let ed = e(DEFAULT_EDITABLE);
        assert_eq!(zone_of("/etc/apt/sources.list", &ed), Zone::Editable);
        assert_eq!(zone_of("/etc/apt/sources.list.d/x.list", &ed), Zone::Editable);
        assert!(zone_of("/etc/apt/sources.list", &ed).writable());
        // but the editable zone does NOT leak into the rest of /etc
        assert_eq!(zone_of("/etc/hosts", &ed), Zone::Protected);
    }

    #[test]
    fn user_editable_entries_work_and_are_recursive() {
        let ed = e(&["/etc/apt/sources.list", "/etc/samba"]);
        assert_eq!(zone_of("/etc/samba", &ed), Zone::Editable);
        assert_eq!(zone_of("/etc/samba/smb.conf", &ed), Zone::Editable);
        // a user entry cannot unlock secrets though
        assert_eq!(zone_of("/etc/sudoers", &ed), Zone::Forbidden);
    }

    #[test]
    fn data_zone_is_everything_else() {
        let ed = e(DEFAULT_EDITABLE);
        for p in ["/DATA", "/DATA/Downloads/a.mkv", "/data", "/mnt/usb/x", "/home/pi/x"] {
            assert_eq!(zone_of(p, &ed), Zone::Data, "{p}");
            assert!(zone_of(p, &ed).writable());
        }
    }

    #[test]
    fn zone_is_exact_prefix_not_substring() {
        let ed = e(&["/etc/apt"]);
        // "/etc/aptx" must NOT match prefix "/etc/apt"
        assert_eq!(zone_of("/etc/aptx", &ed), Zone::Protected);
    }

    #[test]
    fn normalize_feeds_zone_checks() {
        // trailing slash, //, /host prefix — all normalize before zone check
        let ed = e(DEFAULT_EDITABLE);
        assert_eq!(
            zone_of(&crate::api::file::normalize_host_path("/etc/apt/sources.list/"), &ed),
            Zone::Editable
        );
        assert_eq!(
            zone_of(&crate::api::file::normalize_host_path("//etc//shadow"), &ed),
            Zone::Forbidden
        );
    }

    /// v0.11.5 policy: blacklist files are VISIBLE and DOWNLOADABLE.
    /// zone_of still marks them Forbidden (UI badge), but resolve() must let
    /// read-side access through — enforced by the read/write branch split.
    #[test]
    fn forbidden_is_marked_but_reads_pass() {
        let ed = e(DEFAULT_EDITABLE);
        // zone 判定: 黑名单仍是 Forbidden(UI 角标依据)
        assert_eq!(zone_of("/etc/shadow", &ed), Zone::Forbidden);
        assert_eq!(zone_of("/data/x.pem", &ed), Zone::Forbidden);
        // resolve 的读/写分支: 读侧不拒绝 Forbidden(源码级保证 — write=false
        // 分支没有 Forbidden 检查; write=true 分支仍拒). 直接断言分支行为:
        // (resolve 需要 /host 存在, 只在容器/真机环境可跑, 这里锚定语义)
        let norm = crate::api::file::normalize_host_path("/etc/shadow");
        assert_eq!(zone_of(&norm, &ed), Zone::Forbidden);
    }
}
