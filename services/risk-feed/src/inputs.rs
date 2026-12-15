use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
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

use crate::{
    Latest, Quote,
    funding::{Book, Books},
};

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
        let requested_at = Instant::now();
        let mut next = match client
            .get_bbos(GetBbosRequest {
                markets: requested.clone(),
            })
            .await
        {
            Ok(response) => {
                failed = false;
                let received = Instant::now();
                let round_trip_ms = received.duration_since(requested_at).as_millis() as u64;
                response
                    .into_inner()
                    .quotes
                    .into_iter()
                    .filter_map(|bbo| {
                        let market = Market::from_proto(bbo.market?)?;
                        let age = Duration::from_millis(bbo.age_ms?.saturating_add(round_trip_ms));
                        let quote = Quote::new(
                            bbo.bid_price_atoms,
                            bbo.ask_price_atoms,
                            bbo.observed_at_unix_ms,
                            received.checked_sub(age)?,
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
        let mut latest = latest.lock().unwrap();
        for (market, quote) in &mut next {
            if let Some(previous) = latest
                .get(market)
                .filter(|previous| previous.same_observation(*quote))
            {
                *quote = *previous;
            }
        }
        *latest = next;
    }
}

#[derive(Deserialize)]
struct GatewayQuote {
    symbol: String,
    bid: Option<f64>,
    ask: Option<f64>,
    #[serde(default)]
    bids: Vec<(f64, f64)>,
    #[serde(default)]
    asks: Vec<(f64, f64)>,
    observed_at_unix_us: u64,
    age_ms: u64,
}

pub(crate) async fn receive_internal(
    url: String,
    symbols: HashSet<String>,
    latest: Latest<String>,
    depth: Books,
) {
    let channels: Vec<_> = symbols
        .iter()
        .map(|symbol| format!("bbo.{symbol}"))
        .collect();
    let subscribe = json!({"type":"subscribe","channels":channels}).to_string();
    loop {
        if let Err(error) = receive_gateway(&url, &subscribe, &symbols, &latest, &depth).await {
            tracing::warn!(%error, "public gateway BBO WebSocket disconnected");
        }
        latest.lock().unwrap().clear();
        depth.lock().unwrap().clear();
        sleep(Duration::from_secs(1)).await;
    }
}

async fn receive_gateway(
    url: &str,
    subscribe: &str,
    symbols: &HashSet<String>,
    latest: &Latest<String>,
    depth: &Books,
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
            let received = Instant::now();
            let mut book = latest.lock().unwrap();
            let mut depth = depth.lock().unwrap();
            for quote in quotes
                .into_iter()
                .filter(|quote| symbols.contains(&quote.symbol))
            {
                if let Some(bbo) = to_quote(&quote, received) {
                    depth.insert(
                        quote.symbol.clone(),
                        Book {
                            observed: bbo.observed_at,
                            bids: quote.bids,
                            asks: quote.asks,
                        },
                    );
                    book.insert(quote.symbol, bbo);
                } else {
                    book.remove(&quote.symbol);
                    depth.remove(&quote.symbol);
                }
            }
        },
    )
    .await
}

fn to_quote(quote: &GatewayQuote, received: Instant) -> Option<Quote> {
    let bid = AmountAtoms::from_f64_round(quote.bid?).ok()?.atoms();
    let ask = AmountAtoms::from_f64_round(quote.ask?).ok()?.atoms();
    Quote::new(
        bid,
        ask,
        quote.observed_at_unix_us,
        received.checked_sub(Duration::from_millis(quote.age_ms))?,
    )
}
