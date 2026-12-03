#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    let address = std::env::var("GATEWAY_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:4003".into())
        .parse()?;
    let id = std::env::var("GATEWAY_ID")?.parse()?;
    let shards = std::env::var("OMS_SHARD_COUNT")?.parse()?;
    let backends = std::env::var("OMS_REST_ADDRS")?
        .split(',')
        .map(|address| address.trim().parse())
        .collect::<Result<Vec<_>, _>>()?;
    lightning_exchange::gateway::run(address, id, shards, backends).await
}
