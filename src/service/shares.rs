use std::fs;
use std::path::Path;

const SMBA_CONF: &str = "/etc/samba/smb.casa.conf";
const SMBA_MAIN: &str = "/etc/samba/smb.conf";
const DAV_CONF: &str = "/etc/apache2/conf-available/rustasa-dav.conf";

/// Generate the CasaOS samba shares config from the share list.
/// Share paths are host paths (/DATA); smbd runs inside this container, so
/// it must access them via the container path (/host/DATA).
pub fn write_samba_config(shares: &[(String, String)]) -> std::io::Result<()> {
    let mut conf = String::new();
    for (name, path) in shares {
        let container = format!("/host{}", crate::api::file::normalize_host_path(path));
        conf.push_str(&format!(
            r#"
[{name}]
comment = Rustasa share {name}
public = Yes
path = {path}
browseable = Yes
read only = No
guest ok = Yes
create mask = 0777
directory mask = 0777
force user = root

"#,
            name = name,
            path = container
        ));
    }
    fs::write(SMBA_CONF, conf)?;
    Ok(())
}

/// Ensure main smb.conf includes smb.casa.conf.
pub fn init_samba_main() {
    if !Path::new(SMBA_MAIN).exists() {
        let _ = fs::write(
            SMBA_MAIN,
            "[global]\nmap to guest = bad user\ninclude=/etc/samba/smb.casa.conf\n",
        );
        return;
    }
    let content = fs::read_to_string(SMBA_MAIN).unwrap_or_default();
    if !content.contains("smb.casa.conf") {
        let mut new = content.clone();
        if new.ends_with('\n') {
            new.push_str("include=/etc/samba/smb.casa.conf\n");
        } else {
            new.push_str("\ninclude=/etc/samba/smb.casa.conf\n");
        }
        let _ = fs::write(SMBA_MAIN, new);
    }
}

/// Reload samba (smbd). Returns Ok if reload command accepted.
pub fn reload_samba() -> std::io::Result<()> {
    // Prefer smbcontrol reload-config; fall back to restarting smbd.
    let ok = std::process::Command::new("smbcontrol")
        .args(["all", "reload-config"])
        .output();
    match ok {
        Ok(_) => Ok(()),
        Err(_) => {
            let _ = std::process::Command::new("service").args(["smbd", "reload"]).output();
            Ok(())
        }
    }
}

/// Write apache2 WebDAV site config enabling dav on each shared dir.
/// Same container-path conversion as write_samba_config.
pub fn write_dav_config(shares: &[(String, String)]) -> std::io::Result<()> {
    // dav/dav_fs modules are enabled via a2enmod in the Dockerfile, not here.
    let mut conf = String::from("# Rustasa WebDAV shares. Modules loaded via a2enmod.\n");
    for (name, path) in shares {
        let container = format!("/host{}", crate::api::file::normalize_host_path(path));
        conf.push_str(&format!(
            "Alias /dav/{name} {path}\n\
             <Directory {path}>\n\
               DAV on\n\
               Require all granted\n\
               Options Indexes FollowSymLinks\n\
             </Directory>\n",
            name = name,
            path = container
        ));
    }
    fs::write(DAV_CONF, conf)?;
    Ok(())
}

/// Ensure apache listens on the WebDAV port (8081) in addition to 80.
pub fn ensure_dav_listen() {
    const PORTS: &str = "/etc/apache2/ports.conf";
    let content = std::fs::read_to_string(PORTS).unwrap_or_default();
    if !content.contains("Listen 8081") {
        let mut new = content.trim_end().to_string();
        new.push_str("\nListen 8081\n");
        let _ = std::fs::write(PORTS, new);
    }
}

pub fn reload_dav() -> std::io::Result<()> {
    let _ = std::process::Command::new("a2enmod").args(["dav", "dav_fs"]).output();
    let _ = std::process::Command::new("a2enconf").arg("rustasa-dav").output();
    let _ = std::process::Command::new("service").args(["apache2", "reload"]).output();
    Ok(())
}