use anyhow::{Context, Result};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt::init();
    let path =
        std::env::var("EXTERNAL_DATA_CONFIG").context("set EXTERNAL_DATA_CONFIG to a JSON file")?;
    let config = serde_json::from_slice(&std::fs::read(&path)?)
        .with_context(|| format!("invalid config {path}"))?;
    let addr =
        std::env::var("EXTERNAL_DATA_GRPC_ADDR").unwrap_or_else(|_| "127.0.0.1:50052".into());
    let listener = TcpListener::bind(&addr).await?;
    tracing::info!(addr = %listener.local_addr()?, "external-data gRPC listening");
    external_data::serve(listener, config, async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await
}
