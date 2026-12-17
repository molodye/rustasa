//! Software panel classification policy (v0.10.4; editable-zone policy file lives in file_policy).
//!
//! The single question this module answers: is a dpkg package an APPLICATION
//! the user installed (`Kind::App` — show it, make it operable) or SYSTEM
//! plumbing (`Kind::System` — hide it behind a read-only fold)?
//!
//! Two gates, both required ("我安装的都要显示，而且显示的是软件，不是包或组件"):
//!   Gate 1 "is software":  parse_dpkg() already keeps only packages shipping
//!                          /usr/bin|/usr/sbin binaries and drops -dev/-doc/…
//!                          helper packages — nothing to do here.
//!   Gate 2 "you installed it": classify() below, in this exact order:
//!     1. user override          → wins over everything (pin/ignore)
//!     2. essential / high prio  → System (required/important/standard)
//!     3. BUILTIN_APPS           → App
//!     4. INFRA_PACKAGES         → System (even when it ships a unit)
//!     5. has_unit               → App (installed services are user-facing)
//!     6. anything else          → System
//!
//! Matching is exact, or prefix when the pattern ends in `*` (the only
//! wildcard; used for the cockpit-* family).
//!
//! User overrides persist in POLICY_FILE (atomic tmp+rename write; corrupt or
//! missing file degrades to an empty map — never an error surfaced to the UI).

use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    App,
    System,
}

/// The facts classify() needs — all cheap file reads on already-parsed data.
pub struct PkgFacts<'a> {
    pub pkg: &'a str,
    pub essential: bool,
    pub priority: &'a str,
    pub has_unit: bool,
}

/// Known NAS / home-server applications (carried over from the old
/// APP_WHITELIST, verbatim, plus "v2raya" confirmed user-installed on T4).
pub const BUILTIN_APPS: &[&str] = &[
    "qbittorrent-nox", "qbittorrent", "transmission-daemon", "transmission-cli",
    "syncthing", "jellyfin", "jellyfin-server", "emby-server", "plexmediaserver",
    "minidlna", "readymediaproxy", "aria2", "nzbget", "sabnzbdplus",
    "sonarr", "radarr", "prowlarr", "lidarr", "bazarr", "jackett",
    "navidrome", "airsonic", "gonic", "koel", "komga", "calibre-web", "kavita",
    "nextcloud", "owncloud", "seafile", "filebrowser", "minio",
    "gitea", "forgejo", "gitlab", "woodpecker", "drone",
    "vaultwarden", "bitwarden", "nzbhydra2", "overseerr", "jellyseerr",
    "tautulli", "uptime-kuma", "homeassistant", "homebridge", "zigbee2mqtt",
    "node-red", "grafana", "prometheus", "influxdb", "loki", "cockpit",
    "webmin", "cockpit-*", "zfsutils-linux", "mergerfs", "snapraid",
    "samba", "nfs-kernel-server", "proftpd-basic",
    "vsftpd", "pure-ftpd", "nginx", "apache2", "caddy", "lighttpd",
    "mariadb-server", "postgresql", "redis-server", "memcached",
    "frp", "rathole", "n2n", "wireguard", "tailscale", "zerotier-one",
    "openvpn", "xmrig", "fluent-bit", "netdata", "glances", "vnstat",
    "v2raya",
];

/// System infrastructure packages: ship units / binaries but are OS plumbing,
/// never "software the user installed". Cost of a missing entry is one extra
/// visible row — cheap; cost of a wrong entry is a hidden application — so
/// this list only ever HIDES packages that are unambiguously infra.
pub const INFRA_PACKAGES: &[&str] = &[
    "docker.io", "docker-ce", "docker-ce-cli", "docker-buildx-plugin", "docker-compose-plugin",
    "containerd.io", "containerd", "runc", "openssh-server", "openssh-sftp-server",
    "cron", "rsyslog", "avahi-daemon", "alsa-utils", "console-setup", "cpufrequtils",
    "ntp", "ntpsec", "chrony", "gpg-wks-server", "systemd-resolved", "systemd-timesyncd",
    "udisks2", "polkitd", "packagekit", "unattended-upgrades", "wpa_supplicant",
    "bluetooth", "bluez", "modemmanager", "network-manager", "smartmontools", "mdadm",
    "lvm2", "irqbalance", "thermald", "fancontrol", "lm-sensors", "ufw", "apparmor",
    "auditd", "netfilter-persistent", "iptables-persistent", "open-iscsi",
    "multipath-tools", "kdump-tools", "sysstat", "snapd",
];

/// User overrides persist here (inside the rustasa data volume → survives
/// container rebuilds).
pub const POLICY_FILE: &str = "/var/lib/rustasa/software-policy.json";

/// Exact match, or prefix match when the pattern ends with `*`.
fn pattern_match(pattern: &str, name: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => pattern == name,
    }
}

fn list_matches(list: &[&str], name: &str) -> bool {
    list.iter().any(|p| pattern_match(p, name))
}

/// Classify one package. Pure function — filesystem access stays in the
/// caller (tests run without touching POLICY_FILE).
pub fn classify(facts: &PkgFacts, overrides: &BTreeMap<String, String>) -> Kind {
    // 1. explicit user decision wins over every built-in rule
    match overrides.get(facts.pkg).map(|s| s.as_str()) {
        Some("app") => return Kind::App,
        Some("system") => return Kind::System,
        _ => {}
    }
    // 2. OS core: essential or required/important/standard priority
    if facts.essential
        || matches!(facts.priority, "required" | "important" | "standard")
    {
        return Kind::System;
    }
    // 3. known NAS / home-server applications
    if list_matches(BUILTIN_APPS, facts.pkg) {
        return Kind::App;
    }
    // 4. known OS infrastructure — hides even unit-shipping packages
    if list_matches(INFRA_PACKAGES, facts.pkg) {
        return Kind::System;
    }
    // 5. an installed service is user-facing enough to manage
    if facts.has_unit {
        return Kind::App;
    }
    // 6. CLI tools / libraries with no signal stay hidden
    Kind::System
}

/// True for packages apt must never purge on the user's behalf: essential or
/// "required" priority. (important/standard are System but NOT protected —
/// an explicit `uninstall` on them is only blocked by the kind gate.)
pub fn is_protected(facts: &PkgFacts) -> bool {
    facts.essential || facts.priority == "required"
}

pub fn load_overrides() -> BTreeMap<String, String> {
    let raw = match std::fs::read_to_string(POLICY_FILE) {
        Ok(s) => s,
        Err(_) => return BTreeMap::new(), // missing file = no overrides (normal)
    };
    match serde_json::from_str::<PolicyDoc>(&raw) {
        Ok(doc) => doc.overrides,
        Err(e) => {
            // corrupt file: degrade to empty, never panic, never error the UI
            tracing::warn!("software-policy 文件损坏，忽略自定义分类: {}", e);
            BTreeMap::new()
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct PolicyDoc {
    version: u32,
    overrides: BTreeMap<String, String>,
}

pub fn valid_pkg_name(pkg: &str) -> bool {
    !pkg.is_empty()
        && pkg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '+' || c == '_')
}

/// value: Some("app") | Some("system") | None (= clear the override).
pub fn set_override(pkg: &str, value: Option<&str>) -> Result<(), String> {
    if !valid_pkg_name(pkg) {
        return Err("非法包名".into());
    }
    if let Some(v) = value {
        if v != "app" && v != "system" {
            return Err("非法覆盖值（只接受 app / system）".into());
        }
    }
    let mut overrides = load_overrides();
    match value {
        Some(v) => {
            overrides.insert(pkg.to_string(), v.to_string());
        }
        None => {
            overrides.remove(pkg);
        }
    }
    std::fs::create_dir_all(
        std::path::Path::new(POLICY_FILE).parent().unwrap_or_else(|| std::path::Path::new("/")),
    )
    .map_err(|e| format!("创建配置目录失败: {}", e))?;
    let doc = PolicyDoc { version: 1, overrides };
    let body = serde_json::to_string(&doc).map_err(|e| format!("序列化失败: {}", e))?;
    let tmp = format!("{}.tmp", POLICY_FILE);
    std::fs::write(&tmp, body).map_err(|e| format!("写入策略文件失败: {}", e))?;
    std::fs::rename(&tmp, POLICY_FILE).map_err(|e| format!("替换策略文件失败: {}", e))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f<'a>(pkg: &'a str, essential: bool, priority: &'a str, has_unit: bool) -> PkgFacts<'a> {
        PkgFacts { pkg, essential, priority, has_unit }
    }

    fn no_overrides() -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    fn with_override(pkg: &str, val: &str) -> BTreeMap<String, String> {
        let mut m = BTreeMap::new();
        m.insert(pkg.to_string(), val.to_string());
        m
    }

    #[test]
    fn builtin_app_is_app() {
        for pkg in ["qbittorrent-nox", "zerotier-one", "mergerfs", "v2raya"] {
            assert_eq!(
                classify(&f(pkg, false, "optional", false), &no_overrides()),
                Kind::App,
                "{pkg} should be App via BUILTIN_APPS"
            );
        }
    }

    #[test]
    fn installed_service_is_app() {
        // unbound / dnsmasq: optional priority, ships a service unit
        for pkg in ["unbound", "dnsmasq"] {
            assert_eq!(
                classify(&f(pkg, false, "optional", true), &no_overrides()),
                Kind::App,
                "{pkg} should be App via has_unit"
            );
        }
    }

    #[test]
    fn protected_priority_is_system() {
        for (pkg, prio) in [("nftables", "important"), ("libc6", "required")] {
            assert_eq!(
                classify(&f(pkg, false, prio, true), &no_overrides()),
                Kind::System,
                "{pkg} should be System via priority"
            );
        }
        assert_eq!(
            classify(&f("base-files", true, "required", false), &no_overrides()),
            Kind::System,
            "base-files should be System via essential"
        );
    }

    #[test]
    fn infra_is_system_even_with_unit() {
        for pkg in ["docker-ce", "openssh-server", "ntp"] {
            assert_eq!(
                classify(&f(pkg, false, "optional", true), &no_overrides()),
                Kind::System,
                "{pkg} should be System via INFRA_PACKAGES despite unit"
            );
        }
    }

    #[test]
    fn cli_tool_without_unit_is_system() {
        for pkg in ["tmux", "htop"] {
            assert_eq!(
                classify(&f(pkg, false, "optional", false), &no_overrides()),
                Kind::System,
                "{pkg} should be System (no whitelist, no unit)"
            );
        }
    }

    #[test]
    fn override_app_beats_everything() {
        // even a required-priority core lib becomes App when the user pins it
        assert_eq!(
            classify(&f("libc6", false, "required", false), &with_override("libc6", "app")),
            Kind::App,
            "override app must win over priority"
        );
        // essential=true is not consulted before the override either
        assert_eq!(
            classify(&f("libc6", true, "required", false), &with_override("libc6", "app")),
            Kind::App,
            "override app must win over essential"
        );
    }

    #[test]
    fn override_system_hides_builtin() {
        assert_eq!(
            classify(&f("samba", false, "optional", true), &with_override("samba", "system")),
            Kind::System,
            "override system must win over BUILTIN_APPS + unit"
        );
    }

    #[test]
    fn unknown_pkg_is_system() {
        assert_eq!(
            classify(&f("some-random-pkg", false, "optional", false), &no_overrides()),
            Kind::System
        );
    }

    #[test]
    fn t4_noise_is_system() {
        // the six false positives observed on the T4 (all have units — the old
        // rule showed them; priority/infra rules must hide them)
        for (pkg, prio) in [
            ("alsa-utils", "optional"),
            ("console-setup", "important"),
            ("cpufrequtils", "optional"),
            ("ntp", "important"),
            ("gpg-wks-server", "optional"),
        ] {
            assert_eq!(
                classify(&f(pkg, false, prio, true), &no_overrides()),
                Kind::System,
                "{pkg} should be System on T4"
            );
        }
        // nftables: important priority AND in the T4 noise set
        assert_eq!(
            classify(&f("nftables", false, "important", true), &no_overrides()),
            Kind::System
        );
    }

    #[test]
    fn protected_covers_essential_and_core_priorities() {
        assert!(is_protected(&f("a", true, "optional", false)), "essential → protected");
        assert!(is_protected(&f("a", false, "required", false)), "required → protected");
        assert!(!is_protected(&f("a", false, "important", false)), "important → NOT protected");
        assert!(!is_protected(&f("a", false, "standard", false)), "standard → NOT protected");
        assert!(!is_protected(&f("a", false, "optional", false)), "optional → NOT protected");
    }

    #[test]
    fn pattern_match_is_exact_or_prefix_star() {
        assert!(pattern_match("samba", "samba"));
        assert!(!pattern_match("samba", "samba-common"));
        assert!(pattern_match("cockpit-*", "cockpit-ws"));
        assert!(!pattern_match("cockpit-*", "xcockpit-ws"));
        assert!(!pattern_match("samba", "samb"));
        // interior wildcards are NOT supported (must not silently match)
        assert!(!pattern_match("docker*-cli", "docker-ce-cli"));
    }
}
