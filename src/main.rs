//! Binary entry point: wire up the store, router, and Tokio server.

use std::net::SocketAddr;

use attention_control_room::api::{router, AppState};
use attention_control_room::store::Store;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let db_path = std::env::var("ACR_DB").unwrap_or_else(|_| "attention.sqlite".to_string());
    let store = Store::open(&db_path)?;
    let state = AppState::new(store);
    let app = router(state);

    let addr: SocketAddr = std::env::var("ACR_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:8080".to_string())
        .parse()?;

    tracing::info!("attention-control-room listening on {addr} (db: {db_path})");
    tracing::info!("Health-education only — not a medical device, no diagnosis.");

    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    tracing::info!("shutdown signal received");
}
