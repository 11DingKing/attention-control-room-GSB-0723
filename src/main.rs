mod api;
mod engine;
mod storage;

use std::net::SocketAddr;
use tower_http::cors::CorsLayer;
use tracing_subscriber::EnvFilter;

use api::create_router;
use storage::Storage;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();

    let db_path = std::env::var("ACR_DB_PATH").unwrap_or_else(|_| "attention_control.db".to_string());

    let storage = Storage::new(&db_path).expect("Failed to initialize database");
    let app = create_router(storage).layer(CorsLayer::permissive());

    let addr: SocketAddr = std::env::var("ACR_ADDR")
        .unwrap_or_else(|_| "0.0.0.0:3000".to_string())
        .parse()
        .expect("Invalid address");

    tracing::info!("Attention Control Room server starting on {}", addr);
    tracing::info!("DISCLAIMER: Output is for health education only, not medical diagnosis.");

    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    axum::serve(listener, app).await.unwrap();
}
