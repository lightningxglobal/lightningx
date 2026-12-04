fn main() -> anyhow::Result<()> {
    let config = lightning_oms::gateway_link::Config::from_env()?;
    lightning_oms::runtime::run(Some(config))
}
