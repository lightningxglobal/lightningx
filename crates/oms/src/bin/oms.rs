#[path = "desk_server.rs"]
mod trading_runtime;

fn main() -> anyhow::Result<()> {
    let config = lightning_exchange_runtime::oms::Config::from_env()?;
    trading_runtime::run(Some(config))
}
