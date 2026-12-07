use axum::Router;
use rustasa::api::router::build_router;
use rustasa::service::shares::{ensure_dav_listen, init_samba_main};

#[tokio::main]
async fn main() {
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

    let app: Router = build_router();
    let addr = "0.0.0.0:8084";

    tracing::info!("Rustasa listening on {}", addr);

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("bind failed");
    axum::serve(listener, app).await.unwrap();
}