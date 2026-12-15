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

mod pricing;
pub mod settlements;
pub use pricing::spot_index;
mod catalog;
pub use catalog::Directory;
mod client;
mod fixture;
mod funding;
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
    #[serde(default = "window")]
    pub basis_samples: u32,
    #[serde(default = "period")]
    pub basis_interval_ms: u64,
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

fn window() -> u32 {
    60
}
fn period() -> u64 {
    1000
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
    index: i64,
    basis: pricing::Basis,
    sources: Vec<Source>,
    mark: Option<MarkPrice>,
}

type Latest<T> = Arc<Mutex<HashMap<T, Quote>>>;

struct Marks {
    funding: Vec<proto::FundingQuote>,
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

#[tonic::async_trait]
impl proto::reference_prices_server::ReferencePrices for Service {
    async fn get_prices(
        &self,
        _: Request<proto::GetPricesRequest>,
    ) -> Result<Response<proto::GetPricesResponse>, Status> {
        let state = self.0.lock().unwrap();
        let prices = state
            .targets
            .iter()
            .filter(|t| t.index > 0)
            .map(|t| proto::PricePair {
                symbol: t.symbol.clone(),
                index_atoms: t.index,
                mark_atoms: t.mark.as_ref().map_or(0, |m| m.price_atoms),
            })
            .collect();
        let now = mark_time_ms() as i64;
        let mut funding = state.funding.clone();
        funding.retain_mut(|quote| funding::fresh(quote, now));
        Ok(Response::new(proto::GetPricesResponse { prices, funding }))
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
    let depth = funding::Books::default();
    if let Some(endpoint) = external_endpoint {
        tasks.spawn(inputs::receive_external(
            endpoint,
            markets,
            external.clone(),
        ));
    }
    if let Some(url) = gateway {
        tasks.spawn(inputs::receive_internal(
            url,
            symbols,
            internal.clone(),
            depth.clone(),
        ));
    }
    let epoch = (SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64)
        .max(1);
    let mut marks = Marks {
        funding: Vec::new(),
        directory: Arc::default(),
        targets,
        sequence: 0,
        epoch,
    };
    marks.install(directory.borrow_and_update().clone(), mark_time_ms());
    let state = Arc::new(Mutex::new(marks));
    let pool = std::env::var("DATABASE_URL")
        .ok()
        .map(|url| {
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(4)
                .connect_lazy(&url)
        })
        .transpose()?;
    let settlement = settlements::Config::load()?;
    let settle = settlement.is_some();
    if let Some(config) = settlement {
        let db = pool
            .clone()
            .context("FUNDING_CONFIG requires DATABASE_URL")?;
        tasks.spawn(settlements::publisher(config, db)?);
    }
    tasks.spawn(funding::run(state.clone(), depth, pool, settle));
    tasks.spawn(publish(state.clone(), external, internal, directory));

    Server::builder()
        .add_service(proto::mark_status_server::MarkStatusServer::new(Service(
            state.clone(),
        )))
        .add_service(proto::reference_prices_server::ReferencePricesServer::new(
            Service(state.clone()),
        ))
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
        basis_samples,
        basis_interval_ms,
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
        ensure!(
            basis_samples > 0 && basis_interval_ms >= 25,
            "invalid basis window"
        );
        let mut pair = None;
        let mut seen_sources = HashSet::new();
        let mut weight_total = 0u32;
        let mut selection = Vec::with_capacity(sources.len());
        for source in sources {
            let (market, weight, max_age) = match source {
                SourceConfig::Internal { max_age_ms } => {
                    internal.insert(symbol.clone());
                    (None, 0, max_age_ms)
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
                    ensure!(
                        market.instrument_type == external_data::proto::InstrumentType::Spot,
                        "index requires spot markets"
                    );
                    pair = Some((base_asset, quote_asset));
                    external.insert(market.clone());
                    (Some(market), weight_bps, max_age_ms)
                }
            };
            ensure!(
                (market.is_none() || weight > 0) && max_age > 0,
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
            index: 0,
            basis: pricing::Basis::new(basis_samples, basis_interval_ms),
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
        let mut spots = Vec::new();
        for target in &mut self.targets {
            if target.tick_atoms == 0 {
                continue;
            }
            spots.clear();
            let mut available = 0;
            let mut book = None;
            let mut changed = false;
            let mut membership_changed = false;
            for source in &mut target.sources {
                let latest = match &source.market {
                    Some(market) => external.get(market),
                    None => internal.get(&target.symbol),
                }
                .copied()
                .filter(|q| {
                    now.duration_since(q.observed_at) <= Duration::from_millis(source.max_age)
                });
                if source.market.is_none() {
                    book = latest.map(Quote::mid_twice);
                    continue;
                }
                changed |= source.applied != latest;
                membership_changed |= source.applied.is_some() != latest.is_some();
                source.applied = latest;
                if let Some(quote) = latest {
                    available += u32::from(source.weight);
                    spots.push((source.weight, quote.mid_twice()));
                }
            }
            let index = if available >= target.min_weight {
                pricing::spot_index(&spots, target.max_deviation).unwrap_or_default()
            } else {
                0
            };
            target.index = index;
            let price_atoms = if index == 0 {
                target.basis.clear();
                0
            } else {
                let book = book.filter(|mid| {
                    within_deviation(*mid, 2 * i128::from(index), target.max_deviation)
                });
                target.basis.update(now, index, book, target.tick_atoms)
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

#[cfg(test)]
mod tests {
    use super::*;
    use external_data::proto::InstrumentType;

    fn market(exchange: &str) -> Market {
        Market {
            exchange: exchange.into(),
            symbol: "BTCUSDT".into(),
            instrument_type: InstrumentType::Spot,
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
            funding: Vec::new(),
            directory: Arc::default(),
            targets: vec![Target {
                pair: ("BTC".into(), "USDT".into()),
                symbol: "BTC_USDT".into(),
                min_weight,
                max_deviation: 500,
                tick_atoms: 1,
                index: 0,
                basis: pricing::Basis::new(60, 1000),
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
    fn fractional_basis_is_rounded_only_on_the_final_tick() {
        let now = Instant::now();
        let venue = market("venue");
        let mut s = state(
            vec![source(Some(venue.clone()), 10000), source(None, 0)],
            5000,
        );
        s.targets[0].tick_atoms = 10;
        s.targets[0].basis = pricing::Basis::new(2, 1000);
        s.refresh(
            &HashMap::from([(venue, quote(104, 1, now))]),
            &HashMap::from([("BTC_USDT".into(), quote(105, 1, now))]),
            now,
            1000,
        );
        assert_eq!(s.targets[0].mark.as_ref().unwrap().price_atoms, 100);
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
                        funding: None,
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
                 "market":{"exchange":"binance","symbol":"BTCUSD","instrument_type":"spot"}}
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
                funding: None,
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
                 "market":{"exchange":"binance","symbol":"BTCUSDT","instrument_type":"spot"}}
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
            serde_json::json!([{"source":"internal","max_age_ms":1000}]),
            serde_json::json!([valid["sources"][0], valid["sources"][0]]),
        ] {
            let mut input = valid.clone();
            input["sources"] = config;
            assert!(check(input).is_err());
        }
        let mut perpetual = valid.clone();
        perpetual["sources"][0]["market"]["instrument_type"] =
            serde_json::json!("linear_perpetual");
        assert!(check(perpetual).is_err());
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

#[cfg(test)]
mod pricing_tests {
    use super::pricing::*;
    use std::time::{Duration, Instant};
    #[test]
    fn spot_index_and_slow_basis() {
        assert_eq!(spot_index(&[(9000, 200), (1000, 208)], 500), Some(102));
        assert_eq!(
            spot_index(&[(4000, 200), (4000, 200), (2000, 400)], 500),
            Some(100)
        );
        let t = Instant::now();
        let mut b = Basis::new(4, 1000);
        assert_eq!(b.update(t, 100, Some(216), 1), 102);
        assert_eq!(
            b.update(t + Duration::from_millis(50), 110, Some(236), 1),
            112
        );
        assert_eq!(b.update(t + Duration::from_secs(1), 110, Some(236), 1), 114);
        assert_eq!(b.update(t + Duration::from_secs(6), 110, None, 1), 110);
    }
}
