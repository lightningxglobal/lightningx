mod catalog;
use anyhow::{Context, Result};
use std::{env, time::Duration};
use tokio::{sync::watch, time::timeout};

mod book;
mod config;
mod feed;
mod gateway;
mod ladder;

use config::Config;

async fn shutdown() -> Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result?,
            _ = term.recv() => (),
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await?;
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_ansi(false).init();
    let path = env::var("MARKET_MAKER_BOT_CONFIG")?;
    let cfg = Config::parse(&std::fs::read_to_string(path)?)?;
    let credentials = cfg.auth_mode.from_env("MARKET_MAKER_BOT")?;
    crate::catalog::subscribe(
        &cfg.public_gateway_url,
        cfg.pairs
            .iter()
            .map(|p| (p.symbol.clone(), p.market.clone()))
            .collect(),
    )?;
    let mut feed = feed::subscribe(&cfg)?;
    let (stop, stopping) = watch::channel(false);
    let run = gateway::run(&cfg, &credentials, &mut feed, stopping);
    tokio::pin!(run);
    tokio::select! {
        result = &mut run => result,
        result = shutdown() => {
            result?;
            stop.send_replace(true);
            timeout(Duration::from_secs(10),run).await.context("shutdown timed out, check remaining orders")?
        }
    }
}
