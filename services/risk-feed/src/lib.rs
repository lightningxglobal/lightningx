use std::{
    collections::{HashMap, HashSet},
    future::Future,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use external_data::{Market, unix_ms as mark_time_ms, websocket};
use serde::Deserialize;
use tokio::sync::watch;
use tokio::{net::TcpListener, task::JoinSet, time::MissedTickBehavior};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status, transport::Server};

mod catalog;
pub use catalog::Directory;
mod client;
mod fixture;
mod inputs;

pub use client::{Endpoint, observed_at, poll_prices, unix_ms};
pub use fixture::serve_fixture;
pub mod proto {
    tonic::include_proto!("riskfeed.v1");
}

use proto::{
    GetMarkPricesRequest, GetMarkPricesResponse, MarkPrice,
    mark_feed_server::{MarkFeed, MarkFeedServer},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub external_data_grpc_url: Option<String>,
    pub pub_gateway_bbo_url: Option<String>,
    pub marks: Vec<MarkConfig>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarkConfig {
    pub symbol: String,
    /// Fresh sources must carry at least this much of the configured weight,
    /// otherwise the mark is unavailable (price 0) instead of resting on a
    /// few survivors, such as this exchange's own book alone.
    pub min_weight_bps: u16,
    pub max_source_deviation_bps: u16,
    pub sources: Vec<SourceConfig>,
}

#[derive(Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum SourceConfig {
    Internal {
        weight_bps: u16,
        max_age_ms: u64,
    },
    External {
        market: Market,
        base_asset: String,
        quote_asset: String,
        weight_bps: u16,
        max_age_ms: u64,
    },
}

const WEIGHT_TOTAL: u32 = 10_000;
const SAME_PRICE_REFRESH_MS: u64 = 250;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Quote {
    bid: i64,
    ask: i64,
    source_stamp: u64,
    observed_at: Instant,
}

impl Quote {
    fn new(bid: i64, ask: i64, source_stamp: u64, observed_at: Instant) -> Option<Self> {
        (bid > 0 && ask >= bid && source_stamp != 0).then_some(Self {
            bid,
            ask,
            source_stamp,
            observed_at,
        })
    }

    fn mid_twice(self) -> i128 {
        i128::from(self.bid) + i128::from(self.ask)
    }

    fn same_observation(self, other: Self) -> bool {
        (self.source_stamp, self.bid, self.ask) == (other.source_stamp, other.bid, other.ask)
    }
}

struct Source {
    market: Option<Market>,
    weight: u16,
    max_age: u64,
    applied: Option<Quote>,
}

impl Target {
    fn record(&mut self, sequence: u64, price_atoms: i64, as_of_unix_ms: u64) {
        self.mark = Some(MarkPrice {
            sequence,
            symbol: self.symbol.clone(),
            price_atoms,
            source: "risk-feed".into(),
            source_sequence: sequence,
            as_of_unix_ms,
        });
    }
}

struct Target {
    pair: (String, String),
    symbol: String,
    min_weight: u32,
    max_deviation: u16,
    tick_atoms: i64,
    reprice: bool,
    sources: Vec<Source>,
    mark: Option<MarkPrice>,
}

type Latest<T> = Arc<Mutex<HashMap<T, Quote>>>;

struct Marks {
    directory: Arc<Directory>,
    targets: Vec<Target>,
    sequence: u64,
    epoch: u64,
}

type SharedMarks = Arc<Mutex<Marks>>;

#[derive(Clone)]
struct Service(SharedMarks);

#[tonic::async_trait]
impl MarkFeed for Service {
    async fn get_mark_prices(
        &self,
        request: Request<GetMarkPricesRequest>,
    ) -> Result<Response<GetMarkPricesResponse>, Status> {
        let request = request.into_inner();
        let state = self.0.lock().unwrap();
        let snapshot = request.after_sequence == 0
            || request.after_sequence > state.sequence
            || (request.instance_epoch != 0 && request.instance_epoch != state.epoch);
        let mut marks: Vec<_> = state
            .targets
            .iter()
            .filter_map(|target| target.mark.as_ref())
            .filter(|mark| {
                if snapshot {
                    mark.price_atoms > 0
                } else {
                    mark.sequence > request.after_sequence
                }
            })
            .cloned()
            .collect();
        marks.sort_unstable_by_key(|mark| mark.sequence);
        Ok(Response::new(GetMarkPricesResponse {
            snapshot,
            sequence: state.sequence,
            marks,
            instance_epoch: state.epoch,
        }))
    }
}

pub async fn serve(
    listener: TcpListener,
    config: Config,
    mut directory: watch::Receiver<Arc<Directory>>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<()> {
    let (targets, markets, symbols) = prepare(config.marks)?;
    let external_endpoint = if markets.is_empty() {
        None
    } else {
        Some(
            Endpoint::from_shared(
                config
                    .external_data_grpc_url
                    .context("external sources require external_data_grpc_url")?,
            )?
            .connect_timeout(Duration::from_secs(1))
            .timeout(Duration::from_millis(500)),
        )
    };
    let gateway = if symbols.is_empty() {
        None
    } else {
        let url = config
            .pub_gateway_bbo_url
            .context("internal sources require pub_gateway_bbo_url")?;
        websocket::validate_url(&url)?;
        Some(url)
    };

    let mut tasks = JoinSet::new();
    let external = Latest::default();
    let internal = Latest::default();
    if let Some(endpoint) = external_endpoint {
        tasks.spawn(inputs::receive_external(
            endpoint,
            markets,
            external.clone(),
        ));
    }
    if let Some(url) = gateway {
        tasks.spawn(inputs::receive_internal(url, symbols, internal.clone()));
    }
    let epoch = (SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64)
        .max(1);
    let mut marks = Marks {
        directory: Arc::default(),
        targets,
        sequence: 0,
        epoch,
    };
    marks.install(directory.borrow_and_update().clone(), mark_time_ms());
    let state = Arc::new(Mutex::new(marks));
    tasks.spawn(publish(state.clone(), external, internal, directory));

    Server::builder()
        .add_service(proto::mark_status_server::MarkStatusServer::new(Service(
            state.clone(),
        )))
        .add_service(MarkFeedServer::new(Service(state)))
        .serve_with_incoming_shutdown(TcpListenerStream::new(listener), shutdown)
        .await?;
    Ok(())
}

fn prepare(
    mark_configs: Vec<MarkConfig>,
) -> Result<(Vec<Target>, HashSet<Market>, HashSet<String>)> {
    let mut targets = Vec::new();
    let mut seen_targets = HashSet::new();
    let mut external = HashSet::new();
    let mut internal = HashSet::new();
    for MarkConfig {
        symbol,
        min_weight_bps,
        max_source_deviation_bps,
        sources,
    } in mark_configs
    {
        ensure!(
            min_weight_bps > 0 && u32::from(min_weight_bps) <= WEIGHT_TOTAL,
            "{symbol} min_weight_bps must be within 1..={WEIGHT_TOTAL}"
        );
        ensure!(
            (1..=10_000).contains(&max_source_deviation_bps),
            "{symbol} max_source_deviation_bps must be within 1..=10000"
        );
        ensure!(
            seen_targets.insert(symbol.clone()),
            "duplicate mark target {symbol}"
        );
        ensure!(!symbol.trim().is_empty(), "empty target symbol");
        let mut pair = None;
        let mut seen_sources = HashSet::new();
        let mut weight_total = 0u32;
        let mut selection = Vec::with_capacity(sources.len());
        for source in sources {
            let (market, weight, max_age) = match source {
                SourceConfig::Internal {
                    weight_bps,
                    max_age_ms,
                } => {
                    internal.insert(symbol.clone());
                    (None, weight_bps, max_age_ms)
                }
                SourceConfig::External {
                    market,
                    base_asset,
                    quote_asset,
                    weight_bps,
                    max_age_ms,
                } => {
                    ensure!(
                        !base_asset.is_empty()
                            && !quote_asset.is_empty()
                            && pair.as_ref().is_none_or(
                                |(base, quote)| base == &base_asset && quote == &quote_asset
                            ),
                        "{} {} uses {base_asset}/{quote_asset}, which does not match {symbol}",
                        market.exchange,
                        market.symbol
                    );
                    pair = Some((base_asset, quote_asset));
                    external.insert(market.clone());
                    (Some(market), weight_bps, max_age_ms)
                }
            };
            ensure!(
                weight > 0 && max_age > 0,
                "{symbol} requires positive weight_bps and max_age_ms"
            );
            ensure!(
                seen_sources.insert(market.clone()),
                "duplicate source for {symbol}: {market:?}"
            );
            weight_total += u32::from(weight);
            selection.push(Source {
                market,
                weight,
                max_age,
                applied: None,
            });
        }
        ensure!(
            weight_total == WEIGHT_TOTAL,
            "{symbol} source weights must sum to {WEIGHT_TOTAL} bps"
        );
        targets.push(Target {
            pair: pair
                .with_context(|| format!("{symbol} requires at least one external price source"))?,
            symbol,
            min_weight: u32::from(min_weight_bps),
            max_deviation: max_source_deviation_bps,
            tick_atoms: 0,
            reprice: false,
            sources: selection,
            mark: None,
        });
    }
    Ok((targets, external, internal))
}

async fn publish(
    state: SharedMarks,
    external: Latest<Market>,
    internal: Latest<String>,
    mut directory: watch::Receiver<Arc<Directory>>,
) {
    let mut tick = tokio::time::interval(Duration::from_millis(25));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let update = directory
            .has_changed()
            .unwrap_or(false)
            .then(|| directory.borrow_and_update().clone());
        let external = external.lock().unwrap();
        let internal = internal.lock().unwrap();
        let mut marks = state.lock().unwrap();
        let now = mark_time_ms();
        if let Some(next) = update {
            marks.install(next, now);
        }
        marks.refresh(&external, &internal, Instant::now(), now);
    }
}

impl Marks {
    fn refresh(
        &mut self,
        external: &HashMap<Market, Quote>,
        internal: &HashMap<String, Quote>,
        now: Instant,
        as_of_unix_ms: u64,
    ) {
        let mut external_mids = Vec::new();
        for target in &mut self.targets {
            if target.tick_atoms == 0 {
                continue;
            }
            let lookup = |source: &Source| {
                match &source.market {
                    Some(market) => external.get(market),
                    None => internal.get(&target.symbol),
                }
                .copied()
                .filter(|quote| {
                    now.duration_since(quote.observed_at) <= Duration::from_millis(source.max_age)
                })
            };
            external_mids.clear();
            external_mids.extend(
                target
                    .sources
                    .iter()
                    .filter(|s| s.market.is_some())
                    .filter_map(lookup)
                    .map(Quote::mid_twice),
            );
            let reference = external_reference(&mut external_mids, target.max_deviation);

            let mut changed = false;
            let mut membership_changed = false;
            let mut available = 0;
            let mut has_external = false;
            for source in &mut target.sources {
                let latest = lookup(source).filter(|quote| {
                    reference.is_some_and(|reference| {
                        within_deviation(quote.mid_twice(), reference, target.max_deviation)
                    })
                });
                changed |= source.applied != latest;
                membership_changed |= source.applied.is_some() != latest.is_some();
                source.applied = latest;
                if latest.is_some() {
                    available += u32::from(source.weight);
                    has_external |= source.market.is_some();
                }
            }
            if !std::mem::take(&mut target.reprice) && !changed {
                continue;
            }
            let price_atoms = if !has_external || available < target.min_weight {
                0
            } else {
                weighted_mark(
                    target.sources.iter().filter_map(|source| {
                        let quote = source.applied?;
                        Some((source.weight, quote.bid, quote.ask))
                    }),
                    target.tick_atoms,
                )
                .unwrap_or_default()
            };
            let previous_price = target.mark.as_ref().map_or(0, |mark| mark.price_atoms);
            if price_atoms == previous_price {
                if price_atoms == 0 || !changed {
                    continue;
                }
                if !membership_changed
                    && target.mark.as_ref().is_some_and(|mark| {
                        as_of_unix_ms.saturating_sub(mark.as_of_unix_ms) < SAME_PRICE_REFRESH_MS
                    })
                {
                    continue;
                }
            }
            self.sequence += 1;
            // Re-rounding an existing observation must not renew its freshness.
            let stamp = if !changed && price_atoms > 0 {
                target
                    .mark
                    .as_ref()
                    .map_or(as_of_unix_ms, |mark| mark.as_of_unix_ms)
            } else {
                as_of_unix_ms
            };
            target.record(self.sequence, price_atoms, stamp);
        }
    }
}

fn within_deviation(left: i128, right: i128, bps: u16) -> bool {
    (left - right).abs() * 20_000 <= (left + right) * i128::from(bps)
}

fn external_reference(prices: &mut [i128], bps: u16) -> Option<i128> {
    match prices {
        [] => return None,
        [left, right] if !within_deviation(*left, *right, bps) => return None,
        _ => {}
    }
    prices.sort_unstable();
    let middle = prices.len() / 2;
    Some((prices[middle] + prices[(prices.len() - 1) / 2]) / 2)
}

/// Weighted bid/ask midpoint in price atoms, rounded half up to the target tick.
pub fn weighted_mark(
    sources: impl IntoIterator<Item = (u16, i64, i64)>,
    tick_atoms: i64,
) -> Option<i64> {
    let mut weighted_sides = 0i128;
    let mut available_weight = 0i128;
    for (weight, bid, ask) in sources {
        let weight = i128::from(weight);
        weighted_sides += weight * (i128::from(bid) + i128::from(ask));
        available_weight += weight;
    }
    if available_weight == 0 {
        return None;
    }
    let tick = i128::from(tick_atoms);
    let divisor = available_weight * 2 * tick;
    let price = (weighted_sides + divisor / 2) / divisor * tick;
    i64::try_from(price).ok().filter(|&price| price > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use external_data::proto::InstrumentType;

    fn market(exchange: &str) -> Market {
        Market {
            exchange: exchange.into(),
            symbol: "BTCUSDT".into(),
            instrument_type: InstrumentType::LinearPerpetual,
        }
    }

    fn source(market: Option<Market>, weight: u16) -> Source {
        Source {
            market,
            weight,
            max_age: 1_000,
            applied: None,
        }
    }

    fn state(sources: Vec<Source>, min_weight: u32) -> Marks {
        Marks {
            directory: Arc::default(),
            targets: vec![Target {
                pair: ("BTC".into(), "USDT".into()),
                symbol: "BTC_USDT".into(),
                min_weight,
                max_deviation: 500,
                tick_atoms: 1,
                reprice: false,
                sources,
                mark: None,
            }],
            sequence: 0,
            epoch: 1,
        }
    }

    fn quote(mid: i64, stamp: u64, observed: Instant) -> Quote {
        Quote::new(mid - 1, mid + 1, stamp, observed).unwrap()
    }

    #[test]
    fn catalog_grid_and_removal_apply_without_new_observations() {
        let now = Instant::now();
        let venue = market("venue");
        let mut s = state(vec![source(Some(venue.clone()), 10_000)], 5000);
        let quotes = HashMap::from([(venue, quote(103, 1, now))]);
        let update = |s: &mut Marks, tick, version| {
            let mut directory = Directory::default();
            directory.version = version;
            if tick > 0 {
                directory.listed.insert(
                    "BTC_USDT".into(),
                    catalog::Listing {
                        id: 77,
                        pair: ("BTC".into(), "USDT".into()),
                        tick_atoms: tick,
                    },
                );
            }
            s.install(Arc::new(directory), 1000);
            s.refresh(&quotes, &HashMap::new(), now, 1000 + version);
        };
        update(&mut s, 5, 1);
        assert_eq!(s.targets[0].mark.as_ref().unwrap().price_atoms, 105);
        update(&mut s, 10, 2);
        assert_eq!(s.targets[0].mark.as_ref().unwrap().price_atoms, 100);
        assert_eq!(s.targets[0].mark.as_ref().unwrap().as_of_unix_ms, 1001);
        update(&mut s, 0, 3);
        update(&mut s, 0, 4);
        assert_eq!(s.targets[0].mark.as_ref().unwrap().price_atoms, 0);
        assert_eq!(s.sequence, 3);
    }

    #[test]
    fn rejects_mixing_different_assets() {
        let config: MarkConfig = serde_json::from_str(r#"{
            "symbol":"BTC_USDT","min_weight_bps":5000,"max_source_deviation_bps":500,"sources":[
                {"source":"external","weight_bps":10000,"max_age_ms":5000,"base_asset":"BTC","quote_asset":"USD",
                 "market":{"exchange":"binance","symbol":"BTCUSD_PERP","instrument_type":"inverse_perpetual"}}
            ]
        }"#).unwrap();
        let mut s = state(vec![], 0);
        s.targets = prepare(vec![config]).unwrap().0;
        let mut directory = Directory::default();
        directory.listed.insert(
            "BTC_USDT".into(),
            catalog::Listing {
                id: 77,
                pair: ("BTC".into(), "USDT".into()),
                tick_atoms: 10,
            },
        );
        s.install(Arc::new(directory), 0);
        assert_eq!(s.status().instruments[0].reason, "ASSET_MISMATCH");
    }

    #[test]
    fn rejects_invalid_mark_configuration() {
        let valid = serde_json::json!({
            "symbol":"BTC_USDT","min_weight_bps":5000,"max_source_deviation_bps":500,"sources":[
                {"source":"external","weight_bps":10000,"max_age_ms":5000,"base_asset":"BTC","quote_asset":"USDT",
                 "market":{"exchange":"binance","symbol":"BTCUSDT","instrument_type":"linear_perpetual"}}
            ]
        });
        let check = |config| prepare(vec![serde_json::from_value(config).unwrap()]);
        assert!(check(valid.clone()).is_ok());
        for (field, bad) in [
            ("min_weight_bps", serde_json::json!(0)),
            ("max_source_deviation_bps", serde_json::json!(0)),
            ("symbol", serde_json::json!("")),
        ] {
            let mut config = valid.clone();
            config[field] = bad;
            assert!(check(config).is_err());
        }
        for config in [
            serde_json::json!([{"source":"internal","weight_bps":10000,"max_age_ms":1000}]),
            serde_json::json!([valid["sources"][0], valid["sources"][0]]),
        ] {
            let mut input = valid.clone();
            input["sources"] = config;
            assert!(check(input).is_err());
        }
        let mut wrong_weight = valid;
        wrong_weight["sources"][0]["weight_bps"] = serde_json::json!(9999);
        assert!(check(wrong_weight).is_err());
    }

    #[test]
    fn unchanged_prices_refresh_only_with_a_new_observation() {
        let start = Instant::now();
        let binance = market("binance");
        let mut state = state(vec![source(Some(binance.clone()), 10_000)], 5_000);
        let mut external = HashMap::from([(binance.clone(), quote(101, 1, start))]);
        let internal = HashMap::new();
        state.refresh(&external, &internal, start, 10_000);
        let early = start + Duration::from_millis(50);
        external.insert(binance.clone(), quote(101, 2, early));
        state.refresh(&external, &internal, early, 10_050);
        state.refresh(
            &external,
            &internal,
            start + Duration::from_millis(250),
            10_250,
        );
        assert_eq!(state.sequence, 1);
        let later = start + Duration::from_millis(300);
        external.insert(binance, quote(101, 3, later));
        state.refresh(&external, &internal, later, 10_300);
        assert_eq!(state.sequence, 2);
        state.refresh(
            &external,
            &internal,
            start + Duration::from_millis(1301),
            11_301,
        );
        let mark = state.targets[0].mark.as_ref().unwrap();
        assert_eq!((mark.sequence, mark.price_atoms), (3, 0));
    }

    #[test]
    fn internal_book_alone_cannot_keep_a_mark_available() {
        let now = Instant::now();
        let okx = market("okx");
        let mut state = state(
            vec![source(None, 4_000), source(Some(okx.clone()), 6_000)],
            4_000,
        );
        let internal = HashMap::from([("BTC_USDT".into(), quote(101, 1, now))]);
        let mut external = HashMap::from([(okx, quote(102, 1, now))]);
        state.refresh(&external, &internal, now, 10_000);
        assert_eq!(state.targets[0].mark.as_ref().unwrap().price_atoms, 102);
        external.clear();
        state.refresh(&external, &internal, now, 10_001);
        assert_eq!(state.targets[0].mark.as_ref().unwrap().price_atoms, 0);
    }

    #[test]
    fn divergent_pair_is_unavailable_and_three_external_sources_exclude_the_outlier() {
        let now = Instant::now();
        let a = market("a");
        let b = market("b");
        let c = market("c");
        let mut state = state(
            vec![
                source(Some(a.clone()), 3_000),
                source(Some(b.clone()), 3_000),
                source(Some(c.clone()), 2_000),
                source(None, 2_000),
            ],
            5_000,
        );
        let internal = HashMap::from([("BTC_USDT".into(), quote(500, 1, now))]);
        let mut external =
            HashMap::from([(a, quote(100, 1, now)), (b.clone(), quote(160, 1, now))]);
        state.refresh(&external, &internal, now, 10_000);
        assert!(state.targets[0].mark.is_none());
        external.insert(c, quote(102, 1, now));
        state.refresh(&external, &internal, now, 10_001);
        assert_eq!(state.targets[0].mark.as_ref().unwrap().price_atoms, 101);
        external.remove(&market("c"));
        state.refresh(&external, &internal, now, 10_002);
        assert_eq!(state.targets[0].mark.as_ref().unwrap().price_atoms, 0);
    }
}
