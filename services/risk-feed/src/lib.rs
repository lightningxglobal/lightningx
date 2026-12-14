use std::{
    collections::{HashMap, HashSet},
    future::Future,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use external_data::{Market, unix_ms, websocket};
use lightning_domain::symbol_rules::SymbolRules;
use serde::Deserialize;
use tokio::{net::TcpListener, task::JoinSet, time::MissedTickBehavior};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{
    Request, Response, Status,
    transport::{Endpoint, Server},
};

mod inputs;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Quote {
    bid: i64,
    ask: i64,
    observed_at: u64,
}

impl Quote {
    fn new(bid: i64, ask: i64, observed_at: u64) -> Option<Self> {
        (bid > 0 && ask >= bid && observed_at != 0).then_some(Self {
            bid,
            ask,
            observed_at,
        })
    }
}

struct Source {
    market: Option<Market>,
    weight: u16,
    max_age: u64,
    applied: Option<Quote>,
}

struct Target {
    symbol: String,
    min_weight: u32,
    tick_atoms: i64,
    sources: Vec<Source>,
    mark: Option<MarkPrice>,
}

type Latest<T> = Arc<Mutex<HashMap<T, Quote>>>;

struct Marks {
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
    let state = Arc::new(Mutex::new(Marks {
        targets,
        sequence: 0,
        epoch,
    }));
    tasks.spawn(publish(state.clone(), external, internal));

    Server::builder()
        .add_service(MarkFeedServer::new(Service(state)))
        .serve_with_incoming_shutdown(TcpListenerStream::new(listener), shutdown)
        .await?;
    Ok(())
}

fn prepare(
    mark_configs: Vec<MarkConfig>,
) -> Result<(Vec<Target>, HashSet<Market>, HashSet<String>)> {
    ensure!(
        !mark_configs.is_empty(),
        "configure at least one mark price"
    );
    let mut targets = Vec::new();
    let mut seen_targets = HashSet::new();
    let mut external = HashSet::new();
    let mut internal = HashSet::new();
    for MarkConfig { symbol, min_weight_bps, sources } in mark_configs {
        ensure!(
            min_weight_bps > 0 && u32::from(min_weight_bps) <= WEIGHT_TOTAL,
            "{symbol} min_weight_bps must be within 1..={WEIGHT_TOTAL}"
        );
        ensure!(
            seen_targets.insert(symbol.clone()),
            "duplicate mark target {symbol}"
        );
        let tick_atoms = SymbolRules::try_for_symbol(&symbol)
            .with_context(|| format!("unknown internal symbol {symbol}"))?
            .price_tick_atoms;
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
                        symbol.split_once('_') == Some((base_asset.as_str(), quote_asset.as_str())),
                        "{} {} uses {base_asset}/{quote_asset}, which does not match {symbol}",
                        market.exchange,
                        market.symbol
                    );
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
            symbol,
            min_weight: u32::from(min_weight_bps),
            tick_atoms,
            sources: selection,
            mark: None,
        });
    }
    Ok((targets, external, internal))
}

async fn publish(state: SharedMarks, external: Latest<Market>, internal: Latest<String>) {
    let mut tick = tokio::time::interval(Duration::from_millis(25));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let external = external.lock().unwrap();
        let internal = internal.lock().unwrap();
        state
            .lock()
            .unwrap()
            .refresh(&external, &internal, unix_ms());
    }
}

impl Marks {
    fn refresh(
        &mut self,
        external: &HashMap<Market, Quote>,
        internal: &HashMap<String, Quote>,
        now: u64,
    ) {
        for target in &mut self.targets {
            let mut changed = false;
            for source in &mut target.sources {
                let latest = match &source.market {
                    Some(market) => external.get(market),
                    None => internal.get(&target.symbol),
                }
                .copied()
                .filter(|quote| {
                    now.checked_sub(quote.observed_at)
                        .is_some_and(|age| age <= source.max_age)
                });
                changed |= source.applied != latest;
                source.applied = latest;
            }
            if !changed {
                continue;
            }
            let eligible = target.sources.iter().filter_map(|source| {
                let quote = source.applied?;
                Some((source.weight, quote.bid, quote.ask))
            });
            let eligible: Vec<_> = eligible.collect();
            let available: u32 = eligible.iter().map(|(weight, ..)| u32::from(*weight)).sum();
            let price_atoms = if available < target.min_weight {
                0
            } else {
                weighted_mark(eligible, target.tick_atoms).unwrap_or_default()
            };
            self.sequence += 1;
            target.mark = Some(MarkPrice {
                sequence: self.sequence,
                symbol: target.symbol.clone(),
                price_atoms,
                source: "risk-feed".into(),
                source_sequence: self.sequence,
                as_of_unix_ms: now,
            });
        }
    }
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

    #[test]
    fn rejects_bad_weights_duplicate_sources_and_unknown_symbols() {
        let internal = || SourceConfig::Internal {
            weight_bps: 5_000,
            max_age_ms: 1_000,
        };
        for (symbol, sources) in [
            ("ETH_USDT", vec![internal()]),
            ("BTC_USDT", vec![internal(), internal()]),
            (
                "NONEXISTENT",
                vec![SourceConfig::Internal {
                    weight_bps: 10_000,
                    max_age_ms: 1_000,
                }],
            ),
            (
                "SOL_USDT",
                vec![SourceConfig::Internal {
                    weight_bps: 10_000,
                    max_age_ms: 0,
                }],
            ),
        ] {
            assert!(
                prepare(vec![MarkConfig {
                    symbol: symbol.into(),
                    min_weight_bps: 5_000,
                    sources
                }])
                .is_err()
            );
        }
    }

    #[test]
    fn rejects_mixing_different_assets() {
        let config: MarkConfig = serde_json::from_str(r#"{
            "symbol":"BTC_USDT","min_weight_bps":5000,"sources":[
                {"source":"external","weight_bps":10000,"max_age_ms":5000,"base_asset":"BTC","quote_asset":"USD",
                 "market":{"exchange":"binance","symbol":"BTCUSD_PERP","instrument_type":"inverse_perpetual"}}
            ]
        }"#).unwrap();
        let error = prepare(vec![config]).err().unwrap();
        assert!(error.to_string().contains("which does not match BTC_USDT"));
    }

    #[test]
    fn same_observation_is_stable_and_all_missing_invalidates_once() {
        let (targets, _, _) = prepare(vec![MarkConfig {
            symbol: "BTC_USDT".into(),
            min_weight_bps: 10_000,
            sources: vec![SourceConfig::Internal {
                weight_bps: 10_000,
                max_age_ms: 1_000,
            }],
        }])
        .unwrap();
        let mut state = Marks {
            targets,
            sequence: 0,
            epoch: 1,
        };
        let external = HashMap::new();
        let internal = HashMap::from([(
            "BTC_USDT".into(),
            Quote::new(1_000_000, 3_000_000, 10_000).unwrap(),
        )]);
        state.refresh(&external, &internal, 10_000);
        state.refresh(&external, &internal, 10_999);
        let mark = state.targets[0].mark.as_ref().unwrap();
        assert_eq!(
            (mark.sequence, mark.price_atoms, mark.as_of_unix_ms),
            (1, 2_000_000, 10_000)
        );
        state.refresh(&external, &internal, 11_001);
        state.refresh(&external, &internal, 11_002);
        let mark = state.targets[0].mark.as_ref().unwrap();
        assert_eq!(
            (mark.sequence, mark.price_atoms, mark.as_of_unix_ms),
            (2, 0, 11_001)
        );
    }

    #[test]
    fn too_little_fresh_weight_makes_the_mark_unavailable() {
        let source = |market: Option<Market>, weight| Source {
            market,
            weight,
            max_age: 1_000,
            applied: None,
        };
        let okx = Market {
            exchange: "okx".into(),
            symbol: "BTC-USDT-SWAP".into(),
            instrument_type: external_data::proto::InstrumentType::LinearPerpetual,
        };
        let mut state = Marks {
            targets: vec![Target {
                symbol: "BTC_USDT".into(),
                min_weight: 5_000,
                tick_atoms: 1,
                sources: vec![source(None, 4_000), source(Some(okx.clone()), 6_000)],
                mark: None,
            }],
            sequence: 0,
            epoch: 1,
        };
        let internal = HashMap::from([("BTC_USDT".into(), Quote::new(100, 102, 10_000).unwrap())]);
        let mut external = HashMap::new();
        state.refresh(&external, &internal, 10_000);
        assert_eq!(state.targets[0].mark.as_ref().unwrap().price_atoms, 0);
        external.insert(okx, Quote::new(200, 202, 10_000).unwrap());
        state.refresh(&external, &internal, 10_000);
        assert_eq!(state.targets[0].mark.as_ref().unwrap().price_atoms, 161);
    }
}
