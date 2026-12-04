#[path = "desk_server.rs"]
mod trading_runtime;

fn main() -> anyhow::Result<()> {
    let config = lightning_oms::gateway_link::Config::from_env()?;
    trading_runtime::run(Some(config))
}
