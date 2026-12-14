use anyhow::{Context, Result};
use std::{
    env,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::watch,
    time::{self, timeout},
};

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
    let path = env::var("MARKET_MAKER_BOT_CONFIG")?;
    let cfg = Config::parse(&std::fs::read_to_string(path)?)?;
    let token = env::var("MARKET_MAKER_BOT_TOKEN")?;
    let mut feed = feed::subscribe(&cfg)?;
    let mut seq = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos())?;
    let (stop, mut stopping) = watch::channel(false);
    let run = async {
        loop {
            match gateway::session(&cfg, &token, &mut feed, &mut stopping, &mut seq).await {
                Ok(()) => return Ok(()),
                Err(error) => {
                    eprintln!("gateway session: {error:#}");
                    time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    };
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
