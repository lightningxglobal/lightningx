use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use anyhow::Result;
use external_data::{
    Market,
    proto::{GetBbosRequest, bbo_feed_client::BboFeedClient},
    websocket,
};
use lightning_domain::money::AmountAtoms;
use serde::Deserialize;
use serde_json::json;
use tokio::time::{MissedTickBehavior, sleep};
use tonic::transport::Endpoint;

use crate::{Latest, Quote};

pub(crate) async fn receive_external(
    endpoint: Endpoint,
    markets: HashSet<Market>,
    latest: Latest<Market>,
) {
    let mut client = BboFeedClient::new(endpoint.connect_lazy());
    let requested = markets.iter().map(Market::to_proto).collect::<Vec<_>>();
    let mut tick = tokio::time::interval(Duration::from_millis(50));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut failed = false;
    loop {
        tick.tick().await;
        let next = match client
            .get_bbos(GetBbosRequest {
                markets: requested.clone(),
            })
            .await
        {
            Ok(response) => {
                failed = false;
                response
                    .into_inner()
                    .quotes
                    .into_iter()
                    .filter_map(|bbo| {
                        let market = Market::from_proto(bbo.market?)?;
                        let quote = Quote::new(
                            bbo.bid_price_atoms,
                            bbo.ask_price_atoms,
                            bbo.observed_at_unix_ms,
                        )?;
                        markets.contains(&market).then_some((market, quote))
                    })
                    .collect()
            }
            Err(error) => {
                if !failed {
                    tracing::warn!(%error, "external BBO gRPC unavailable");
                    failed = true;
                }
                HashMap::new()
            }
        };
        *latest.lock().unwrap() = next;
    }
}

#[derive(Deserialize)]
struct GatewayQuote {
    symbol: String,
    bid: Option<f64>,
    ask: Option<f64>,
    observed_at_unix_us: u64,
}

pub(crate) async fn receive_internal(
    url: String,
    symbols: HashSet<String>,
    latest: Latest<String>,
) {
    let channels: Vec<_> = symbols
        .iter()
        .map(|symbol| format!("bbo.{symbol}"))
        .collect();
    let subscribe = json!({"type":"subscribe","channels":channels}).to_string();
    loop {
        if let Err(error) = receive_gateway(&url, &subscribe, &symbols, &latest).await {
            tracing::warn!(%error, "public gateway BBO WebSocket disconnected");
        }
        latest.lock().unwrap().clear();
        sleep(Duration::from_secs(1)).await;
    }
}

async fn receive_gateway(
    url: &str,
    subscribe: &str,
    symbols: &HashSet<String>,
    latest: &Latest<String>,
) -> Result<()> {
    let mut socket = websocket::connect(url).await?;
    websocket::send_text(&mut socket, subscribe).await?;
    websocket::receive_text(
        socket,
        Duration::from_secs(20),
        websocket::Heartbeat::WebSocket,
        |payload| {
            let Ok(quotes) = serde_json::from_slice::<Vec<GatewayQuote>>(payload) else {
                return;
            };
            let mut book = latest.lock().unwrap();
            for quote in quotes
                .into_iter()
                .filter(|quote| symbols.contains(&quote.symbol))
            {
                if let Some(bbo) = to_quote(&quote) {
                    book.insert(quote.symbol, bbo);
                } else {
                    book.remove(&quote.symbol);
                }
            }
        },
    )
    .await
}

fn to_quote(quote: &GatewayQuote) -> Option<Quote> {
    let bid = AmountAtoms::from_f64_round(quote.bid?).ok()?.atoms();
    let ask = AmountAtoms::from_f64_round(quote.ask?).ok()?.atoms();
    Quote::new(bid, ask, quote.observed_at_unix_us / 1000)
}
