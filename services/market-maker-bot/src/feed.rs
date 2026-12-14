use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::config::Config;
use anyhow::Result;
use external_data::{
    Market,
    proto::{Bbo, GetBbosRequest, bbo_feed_client::BboFeedClient},
};
use tokio::{
    sync::watch,
    time::{self, MissedTickBehavior},
};
use tonic::transport::Endpoint;

#[derive(Default)]
pub struct Snapshot {
    quotes: HashMap<Market, Bbo>,
    pub requested: Option<Instant>,
}

impl Snapshot {
    pub fn prices(&self, market: &Market, max_age_ms: u64) -> Option<(i64, i64)> {
        let bbo = self.quotes.get(market)?;
        let age = Duration::from_millis(bbo.age_ms?).saturating_add(self.requested?.elapsed());
        (age < Duration::from_millis(max_age_ms))
            .then_some((bbo.bid_price_atoms, bbo.ask_price_atoms))
    }
}

pub fn subscribe(cfg: &Config) -> Result<watch::Receiver<Snapshot>> {
    let interval = Duration::from_millis(cfg.poll_ms);
    let deadline = Duration::from_millis(cfg.max_age_ms);
    let channel = Endpoint::from_shared(cfg.external_data_url.clone())?.connect_lazy();
    let mut client = BboFeedClient::new(channel);
    let markets: HashSet<_> = cfg.pairs.iter().map(|p| &p.external).collect();
    let request = GetBbosRequest {
        markets: markets.into_iter().map(Market::to_proto).collect(),
    };
    let (tx, rx) = watch::channel(Snapshot::default());
    tokio::spawn(async move {
        let mut timer = time::interval(interval);
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            timer.tick().await;
            let requested = Some(Instant::now());
            let snapshot = match time::timeout(deadline, client.get_bbos(request.clone())).await {
                Ok(Ok(reply)) => {
                    let quotes = reply
                        .into_inner()
                        .quotes
                        .into_iter()
                        .filter_map(|mut quote| {
                            Some((Market::from_proto(quote.market.take()?)?, quote))
                        })
                        .collect();
                    Snapshot { quotes, requested }
                }
                error => {
                    eprintln!("external-data unavailable: {error:?}");
                    tx.send_replace(Snapshot::default());
                    time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
            };
            if tx.send(snapshot).is_err() {
                break;
            }
        }
    });
    Ok(rx)
}

#[test]
fn only_matching_fresh_sources_are_used() {
    const BID: i64 = 5_000_000_000_000;
    const TICK: i64 = 1_000_000;
    let cfg = crate::config::example();
    let market = &cfg.pairs[0].external;
    let mut snapshot = Snapshot {
        requested: Some(std::time::Instant::now()),
        ..Default::default()
    };
    snapshot.quotes.insert(
        market.clone(),
        external_data::proto::Bbo {
            age_ms: Some(1500),
            bid_price_atoms: BID,
            ask_price_atoms: BID + TICK,
            ..Default::default()
        },
    );
    assert_eq!(snapshot.prices(market, 2000), Some((BID, BID + TICK)));
    assert_eq!(snapshot.prices(market, 1500), None);
    assert_eq!(snapshot.prices(&cfg.pairs[1].external, 2000), None);
    snapshot.requested = Some(std::time::Instant::now() - Duration::from_secs(1));
    assert_eq!(snapshot.prices(market, 2000), None);
}
