use std::{env, path::PathBuf};

use tokio::net::TcpListener;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = PathBuf::from(env::var("RISK_FEED_TEST_MARKS_FILE")?);
    let addr = env::var("RISK_FEED_GRPC_ADDR").unwrap_or_else(|_| "127.0.0.1:50051".to_string());
    let listener = TcpListener::bind(&addr).await?;
    eprintln!(
        "test risk-feed gRPC listening on {}",
        listener.local_addr()?
    );
    risk_feed::serve_fixture(listener, path, async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;
    Ok(())
}
