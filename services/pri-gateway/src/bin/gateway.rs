fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    let address = lightning_catalog::internal_addr(
        &std::env::var("GATEWAY_ADDR").unwrap_or_else(|_| "127.0.0.1:4003".into()),
    )?;
    let id = std::env::var("GATEWAY_ID")?.parse()?;
    let shards = std::env::var("OMS_SHARD_COUNT")?.parse()?;
    let workers = std::env::var("TOKIO_WORKER_THREADS")
        .unwrap_or_else(|_| "2".to_owned())
        .parse()?;
    let event_interval = std::env::var("TOKIO_EVENT_INTERVAL")
        .unwrap_or_else(|_| "7".to_owned())
        .parse()?;
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .event_interval(event_interval)
        .enable_all()
        .build()?
        .block_on(lightning_gateway::run(address, id, shards))
}
