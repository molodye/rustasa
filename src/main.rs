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
            "version" | "--version" => {
                // smoke-test entry: `docker run --rm img rustasa version` must
                // print and exit 0 — proves the binary runs on this arch/glibc
                println!("{}", rustasa::api::monitor::rustasa_version_pub());
                return;
            }
            other => {
                eprintln!("未知命令: {}\n用法: rustasa [reset-password | version]", other);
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