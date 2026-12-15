use anyhow::{Context, Result, ensure};
use tokio::net::TcpListener;

#[derive(serde::Deserialize)]
struct Settings {
    catalog: lightning_catalog::CatalogConfig,
    #[serde(flatten)]
    feed: risk_feed::Config,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt::init();
    let addr = std::env::var("RISK_FEED_GRPC_ADDR").unwrap_or_else(|_| "127.0.0.1:50051".into());
    let listener = TcpListener::bind(&addr).await?;
    let shutdown = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    if let Some(path) = std::env::var_os("RISK_FEED_TEST_MARKS_FILE") {
        ensure!(
            std::env::var_os("RISK_FEED_CONFIG").is_none(),
            "choose risk-feed config or test fixture mode"
        );
        eprintln!(
            "test risk-feed gRPC listening on {}",
            listener.local_addr()?
        );
        risk_feed::serve_fixture(listener, path.into(), shutdown).await?;
        return Ok(());
    }
    let path = std::env::var("RISK_FEED_CONFIG").context("set RISK_FEED_CONFIG to a JSON file")?;
    let config: Settings = serde_json::from_slice(&std::fs::read(&path)?)
        .with_context(|| format!("invalid config {path}"))?;
    let (_client, directory) = risk_feed::Directory::subscribe(config.catalog).await?;
    tracing::info!(addr = %listener.local_addr()?, "risk-feed gRPC listening");
    risk_feed::serve(listener, config.feed, directory, shutdown).await
}
