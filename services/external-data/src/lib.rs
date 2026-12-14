use std::{
    collections::{BTreeMap, HashMap, HashSet},
    future::Future,
    sync::{Arc, OnceLock, RwLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use lightning_domain::money::AmountAtoms;
use serde::Deserialize;
use tokio::{net::TcpListener, task::JoinSet, time::sleep};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status, transport::Server};

mod adapters;
pub mod websocket;

pub mod proto {
    tonic::include_proto!("externaldata.v1");
}

use adapters::{Event, Levels, Route};
use proto::{
    Bbo, GetBbosRequest, GetBbosResponse, InstrumentType,
    bbo_feed_server::{BboFeed, BboFeedServer},
};

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Market {
    pub exchange: String,
    pub symbol: String,
    pub instrument_type: InstrumentType,
}

impl Market {
    pub fn to_proto(&self) -> proto::Market {
        proto::Market {
            exchange: self.exchange.clone(),
            symbol: self.symbol.clone(),
            instrument_type: self.instrument_type as i32,
        }
    }

    pub fn from_proto(market: proto::Market) -> Option<Self> {
        let instrument_type = market.instrument_type();
        if instrument_type == InstrumentType::Unspecified {
            return None;
        }
        Some(Self {
            exchange: market.exchange,
            symbol: market.symbol,
            instrument_type,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub markets: Vec<Market>,
    #[serde(default)]
    pub endpoints: BTreeMap<String, String>,
}

#[derive(Default, Clone)]
struct Quotes(Arc<RwLock<HashMap<Market, Observation>>>);

struct Observation {
    bbo: Bbo,
    received: Instant,
}

impl Observation {
    fn snapshot(&self, now: Instant) -> Bbo {
        let mut bbo = self.bbo.clone();
        bbo.age_ms = Some(now.duration_since(self.received).as_millis() as u64);
        bbo
    }
}

#[tonic::async_trait]
impl BboFeed for Quotes {
    async fn get_bbos(
        &self,
        request: Request<GetBbosRequest>,
    ) -> Result<Response<GetBbosResponse>, Status> {
        let quotes = self.0.read().unwrap();
        let selected = request.into_inner().markets;
        let now = Instant::now();
        let quotes = if selected.is_empty() {
            quotes.values().map(|quote| quote.snapshot(now)).collect()
        } else {
            selected
                .into_iter()
                .filter_map(Market::from_proto)
                .collect::<HashSet<_>>()
                .iter()
                .filter_map(|market| quotes.get(market).map(|quote| quote.snapshot(now)))
                .collect()
        };
        Ok(Response::new(GetBbosResponse { quotes }))
    }
}

pub async fn serve(
    listener: TcpListener,
    config: Config,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<()> {
    let routes = connections(config)?;
    let quotes = Quotes::default();
    let mut tasks = JoinSet::new();
    for (route, url, markets) in routes {
        tasks.spawn(run_connection(route, url, markets, quotes.clone()));
    }
    Server::builder()
        .add_service(BboFeedServer::new(quotes))
        .serve_with_incoming_shutdown(TcpListenerStream::new(listener), shutdown)
        .await?;
    Ok(())
}

type Connection = (Route, String, Vec<Market>);

fn connections(mut config: Config) -> Result<Vec<Connection>> {
    ensure!(
        !config.markets.is_empty(),
        "configure at least one external market"
    );
    let mut grouped = BTreeMap::<_, (Route, Vec<Market>)>::new();
    let mut native_ids = HashSet::new();
    for market in config.markets {
        let route =
            adapters::route(&market).with_context(|| format!("unsupported market {:?}", market))?;
        ensure!(
            !market.symbol.is_empty()
                && market.symbol.len() <= 64
                && market.symbol.bytes().all(|b| b.is_ascii_uppercase()
                    || b.is_ascii_digit()
                    || b == b'-'
                    || b == b'_'),
            "invalid native symbol {:?}",
            market.symbol
        );
        ensure!(
            native_ids.insert((route.name, market.symbol.clone())),
            "duplicate market on {}: {}",
            route.name,
            market.symbol
        );
        grouped
            .entry(route.name)
            .or_insert_with(|| (route, Vec::new()))
            .1
            .push(market);
    }
    let mut output = Vec::new();
    for (name, (route, markets)) in grouped {
        let url = config
            .endpoints
            .remove(name)
            .unwrap_or_else(|| route.url.to_owned());
        websocket::validate_url(&url).with_context(|| format!("invalid endpoint for {name}"))?;
        for batch in markets.chunks(route.max_symbols) {
            output.push((Route { name, ..route }, url.clone(), batch.to_vec()));
        }
    }
    ensure!(
        config.endpoints.is_empty(),
        "unused external endpoint override(s): {:?}",
        config.endpoints.keys()
    );
    Ok(output)
}

async fn run_connection(route: Route, url: String, markets: Vec<Market>, quotes: Quotes) {
    let by_symbol: HashMap<_, _> = markets
        .iter()
        .map(|market| (market.symbol.as_str(), market))
        .collect();
    let symbols: Vec<_> = markets
        .iter()
        .map(|market| market.symbol.as_str())
        .collect();
    let subscription = route.adapter.subscription(&symbols);
    let mut retry_ms = 1_000;
    loop {
        let started = Instant::now();
        let result = receive_connection(&route, &url, &subscription, &by_symbol, &quotes).await;
        {
            let mut current = quotes.0.write().unwrap();
            for market in &markets {
                current.remove(market);
            }
        }
        if let Err(error) = result {
            tracing::warn!(endpoint = route.name, %error, "exchange WebSocket disconnected");
        }
        if started.elapsed() >= Duration::from_secs(30) {
            retry_ms = 1_000;
        }
        let jitter_ms = rand::random::<u64>() % (retry_ms / 4 + 1);
        sleep(Duration::from_millis(retry_ms - jitter_ms)).await;
        retry_ms = (retry_ms * 2).min(30_000);
    }
}

async fn receive_connection(
    route: &Route,
    url: &str,
    subscription: &str,
    by_symbol: &HashMap<&str, &Market>,
    quotes: &Quotes,
) -> Result<()> {
    let mut socket = websocket::connect(url).await?;
    websocket::send_text(&mut socket, subscription).await?;
    let heartbeat = route
        .adapter
        .ping()
        .map_or(websocket::Heartbeat::None, websocket::Heartbeat::Text);
    websocket::receive_text(
        socket,
        route.adapter.idle_timeout(),
        heartbeat,
        |payload| match route.adapter.parse(payload) {
            Some(Event::Quote(symbol, levels)) => {
                let Some(market) = by_symbol.get(symbol) else {
                    return;
                };
                let received = Instant::now();
                let bbo = levels.and_then(|levels| normalize(market, levels));
                let mut current = quotes.0.write().unwrap();
                if let Some(bbo) = bbo {
                    current.insert((*market).clone(), Observation { bbo, received });
                } else {
                    current.remove(*market);
                }
            }
            Some(Event::Rejected) => tracing::warn!(
                endpoint = route.name,
                reply = %String::from_utf8_lossy(&payload[..payload.len().min(256)]),
                "exchange rejected BBO subscription"
            ),
            None => {}
        },
    )
    .await
}

fn normalize(market: &Market, levels: Levels<'_>) -> Option<Bbo> {
    let bid = decimal_atoms(levels.bid.0)?;
    let ask = decimal_atoms(levels.ask.0)?;
    if bid <= 0 || ask < bid || !positive_size(levels.bid.1) || !positive_size(levels.ask.1) {
        return None;
    }
    Some(Bbo {
        market: Some(market.to_proto()),
        bid_price_atoms: bid,
        ask_price_atoms: ask,
        bid_size: levels.bid.1.to_owned(),
        ask_size: levels.ask.1.to_owned(),
        observed_at_unix_ms: unix_ms(),
        age_ms: None,
    })
}

fn positive_size(size: &str) -> bool {
    size.parse::<f64>()
        .is_ok_and(|amount| amount.is_finite() && amount > 0.0)
}

fn decimal_atoms(price: &str) -> Option<i64> {
    if let Some((whole, frac)) = price.split_once('.').filter(|(_, frac)| frac.len() > 8) {
        if !frac.bytes().all(|b| b.is_ascii_digit()) || whole.starts_with('-') {
            return None;
        }
        let prefix = &price[..whole.len() + 9];
        let atoms = AmountAtoms::from_decimal_str(prefix).ok()?.atoms();
        atoms.checked_add(i64::from(frac.as_bytes()[8] >= b'5'))
    } else {
        AmountAtoms::from_decimal_str(price)
            .ok()
            .map(AmountAtoms::atoms)
    }
}

/// Wall-clock time anchored once to the monotonic clock. A backward wall-clock
/// adjustment cannot make a stale quote eligible again.
pub fn unix_ms() -> u64 {
    static CLOCK: OnceLock<ObservationClock> = OnceLock::new();
    let clock = CLOCK.get_or_init(|| ObservationClock {
        start: Instant::now(),
        unix_ms_at_start: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64,
    });
    clock.at(Instant::now())
}

struct ObservationClock {
    start: Instant,
    unix_ms_at_start: u64,
}

impl ObservationClock {
    fn at(&self, at: Instant) -> u64 {
        self.unix_ms_at_start + at.saturating_duration_since(self.start).as_millis() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn price_atoms_preserve_binary_independent_decimal_rounding() {
        assert_eq!(decimal_atoms("100.0012345700"), Some(10_000_123_457));
        assert_eq!(decimal_atoms("0.000000019"), Some(2));
        assert_eq!(decimal_atoms("1000.1234567890x"), None);
        assert_eq!(decimal_atoms("92233720368.547758075"), None);
    }

    #[test]
    fn quote_age_advances_with_elapsed_time_only() {
        let start = Instant::now();
        let clock = ObservationClock {
            start,
            unix_ms_at_start: 4000,
        };
        assert_eq!(clock.at(start), 4000);
        assert_eq!(clock.at(start + Duration::from_millis(500)), 4500);
        assert_eq!(clock.at(start + Duration::from_secs(2)), 6000);
    }

    #[test]
    fn rejects_unlisted_adapters_and_duplicate_native_keys() {
        for markets in [
            r#"[{"exchange":"unknown","symbol":"BTCUSDT","instrument_type":"spot"}]"#,
            r#"[{"exchange":"binance","symbol":"BTCUSDT","instrument_type":"spot"},{"exchange":"binance","symbol":"BTCUSDT","instrument_type":"spot"}]"#,
            r#"[{"exchange":"binance","symbol":"BTCUSDT","instrument_type":"unspecified"}]"#,
        ] {
            let config = serde_json::from_str(&format!(r#"{{"markets":{markets}}}"#)).unwrap();
            assert!(connections(config).is_err());
        }
    }
}
