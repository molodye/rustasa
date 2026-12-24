use axum::Router;
use rustasa::api::router::build_router;
use rustasa::service::shares::{ensure_dav_listen, init_samba_main};

#[tokio::main]
async fn main() {
    // CLI dispatch: `rustasa` alone = start the service (default),
    // `rustasa reset-password` = interactive account reset, then exit.
    // Used as: docker exec -it rustasa rustasa reset-password
    let mut args = std::env::args().skip(1);
    if let Some(cmd) = args.next() {
        match cmd.as_str() {
            "reset-password" => {
                rustasa::api::auth::cli_reset();
                return;
            }
            "reset-smb" => {
                rustasa::service::shares::cli_reset_smb();
                return;
            }
            "version" | "--version" => {
                // smoke-test entry: `docker run --rm img rustasa version` must
                // print and exit 0 — proves the binary runs on this arch/glibc
                println!("{}", rustasa::api::monitor::rustasa_version_pub());
                return;
            }
            other => {
                eprintln!("未知命令: {}\n用法: rustasa [reset-password | reset-smb | version]", other);
                std::process::exit(2);
            }
        }
    }

    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .init();

    // ensure /etc/samba/smb.conf includes smb.casa.conf before smbd starts
    init_samba_main();
    ensure_dav_listen();
    // /etc is not a volume: rebuild share configs from shares.json on every
    // boot (a rebuilt container would otherwise lose all SMB/DAV sharing)
    let boot_shares = rustasa::api::router::load_shares_for_bootstrap();
    rustasa::service::shares::ensure_apache_umask();
    rustasa::service::shares::sync_share_configs(&boot_shares);
    // permission model bootstrap (idempotent): data group + setgid on data
    // trees, `nas` SMB account (persisted in the samba volume), 30-day trash
    rustasa::service::shares::bootstrap_permissions();
    let _ = tokio::task::spawn_blocking(rustasa::api::file::clean_old_trash);
    // monthly disk checkup: load last snapshot, re-probe SMART every 30 days.
    // Page views NEVER touch the disks — they only ever read the cache.
    rustasa::api::monitor::spawn_disk_checkup_task();
    // re-arm trash purge every 24h (startup run alone would let bins grow
    // forever on always-on machines)
    tokio::spawn(async {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(24 * 3600)).await;
            let _ = tokio::task::spawn_blocking(rustasa::api::file::clean_old_trash).await;
        }
    });

    // temperature ring-buffer sampler (12s tick, in-memory only, never persisted)
    tokio::spawn(rustasa::api::monitor::temperature_task());
    // process tick sampler (5s tick, in-memory only, feeds /v1/processes)
    tokio::spawn(rustasa::api::monitor::processes_task());
    // crash/recover monitor (30s tick; restore persisted history first)
    rustasa::api::notify::init();
    tokio::spawn(rustasa::api::notify::sampler_tick());

    let app: Router = build_router();
    let addr = "0.0.0.0:8084";

    tracing::info!("Rustasa listening on {}", addr);

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("bind failed");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await
    .unwrap();
}