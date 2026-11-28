use axum::Router;
use rustasa::api::router::build_router     ;
use rustasa::service::shares::{ensure_dav_listen, init_samba_main};

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .init();

    // ensure /etc/samba/smb.conf includes smb.casa.conf before smbd starts
    init_samba_main();
    ensure_dav_listen();

    let app: Router = build_router();
    let addr = "0.0.0.0:8084";

    tracing::info!("Rustasa listening on {}", addr);

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("bind failed");
    axum::serve(listener, app).await.unwrap();
}