use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::Instant,
};

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get},
};
use lightning_domain::{
    money::AmountAtoms,
    risk::{
        mark_policy::{MarkDecision, MarkGuard, MarkPolicy, Quote},
        mark_snapshot::{MarkClock, MarkSnapshots},
    },
    symbol_rules::SymbolRules,
};
use lightning_transport::pack_str16;
use liquidator::catalog::InstrumentCatalog;
use risk_feed::proto::{GetMarkPricesResponse, MarkPrice};
use serde_json::json;

pub struct ValidatedMark {
    pub symbol: [u8; 16],
    pub price: Option<i64>,
    pub observed: Option<Instant>,
}

pub struct FeedUpdate {
    pub reset: bool,
    pub online: bool,
    pub marks: Vec<ValidatedMark>,
    pub epoch: u64,
}

#[derive(Default)]
struct SymbolGuard {
    guard: MarkGuard,
    last_price: Option<i64>,
    latest_as_of: u64,
    last_observation: Option<(u64, Instant)>,
    disputed: bool,
    applied_release: u64,
}

impl SymbolGuard {
    fn receive(
        &mut self,
        mark: &MarkPrice,
        frame: Quote<'_>,
        observed: Option<Instant>,
        release: u64,
        policy: &MarkPolicy,
        symbol: [u8; 16],
    ) -> Option<ValidatedMark> {
        let as_of = mark.as_of_unix_ms;
        if as_of != 0
            && (as_of < self.latest_as_of
                || (frame.snapshot && self.disputed && as_of == self.latest_as_of))
        {
            return None;
        }
        let reconnect = frame.snapshot
            && !self.disputed
            && as_of == self.latest_as_of
            && self.guard.repeats_last(frame);
        match self.guard.observe(
            policy,
            frame,
            self.last_price,
            release != self.applied_release,
        ) {
            MarkDecision::Accepted => {
                self.applied_release = release;
                if let Some(observed) = observed
                    && self
                        .last_observation
                        .is_none_or(|(previous, _)| previous != as_of)
                {
                    self.last_observation = Some((as_of, observed));
                }
                self.last_price = Some(frame.ticks);
                self.latest_as_of = as_of;
                self.disputed = false;
                Some(ValidatedMark {
                    symbol,
                    price: self.last_price,
                    observed: self.last_observation.map(|(_, at)| at),
                })
            }
            MarkDecision::StaleSequence if reconnect => Some(ValidatedMark {
                symbol,
                price: self.last_price,
                observed: self.last_observation.map(|(_, at)| at),
            }),
            MarkDecision::OutOfBand | MarkDecision::Unavailable | MarkDecision::BadPrice => {
                if observed.is_some() {
                    self.latest_as_of = as_of;
                }
                self.disputed = true;
                Some(ValidatedMark {
                    symbol,
                    price: None,
                    observed: None,
                })
            }
            _ => None,
        }
    }
}

#[derive(Default)]
struct ColdBook {
    epoch: u64,
    symbols: BTreeMap<[u8; 16], SymbolGuard>,
}

type ReleaseRequests = Arc<Mutex<BTreeMap<[u8; 16], u64>>>;

impl ColdBook {
    fn receive(
        &mut self,
        response: Option<GetMarkPricesResponse>,
        received: Instant,
        now_unix_ms: u64,
        policy: &MarkPolicy,
        releases: &ReleaseRequests,
    ) -> FeedUpdate {
        let Some(response) = response else {
            return FeedUpdate {
                reset: true,
                online: false,
                marks: Vec::new(),
                epoch: self.epoch,
            };
        };
        if self.epoch != response.instance_epoch {
            self.epoch = response.instance_epoch;
            for state in self.symbols.values_mut() {
                state.guard.reset_source_sequences();
            }
        }
        let releases = releases.lock().unwrap();
        let marks = response
            .marks
            .iter()
            .filter_map(|mark| {
                let rules = SymbolRules::try_for_symbol(&mark.symbol)?;
                let symbol = pack_str16(&mark.symbol);
                let state = self.symbols.entry(symbol).or_default();
                let observed = risk_feed::observed_at(received, now_unix_ms, mark.as_of_unix_ms);
                let ticks = if observed.is_none() {
                    -1
                } else if mark.price_atoms == 0 {
                    0
                } else {
                    rules
                        .price_atoms_to_ticks(AmountAtoms::from_atoms(mark.price_atoms))
                        .unwrap_or(-1)
                };
                let release = if observed
                    .is_some_and(|at| received.saturating_duration_since(at) <= policy.stale_after)
                {
                    releases.get(&symbol).copied().unwrap_or(0)
                } else {
                    state.applied_release
                };
                state.receive(
                    mark,
                    Quote {
                        source: &mark.source,
                        sequence: mark.source_sequence,
                        ticks,
                        at: observed.unwrap_or(received),
                        snapshot: response.snapshot,
                    },
                    observed,
                    release,
                    policy,
                    symbol,
                )
            })
            .collect();
        FeedUpdate {
            reset: response.snapshot,
            online: true,
            marks,
            epoch: self.epoch,
        }
    }
}

#[derive(Clone)]
struct Management {
    token: Arc<str>,
    releases: ReleaseRequests,
}

fn authorized(headers: &HeaderMap, state: &Management) -> bool {
    headers
        .get("authorization")
        .and_then(|header| header.to_str().ok())
        .and_then(|header| header.strip_prefix("Bearer "))
        .is_some_and(|given| {
            given.len() == state.token.len()
                && given
                    .bytes()
                    .zip(state.token.bytes())
                    .fold(0, |diff, (a, b)| diff | (a ^ b))
                    == 0
        })
}

async fn release_reference(
    State(state): State<Management>,
    headers: HeaderMap,
    Path(symbol): Path<String>,
) -> Response {
    if !authorized(&headers, &state) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if SymbolRules::try_for_symbol(&symbol).is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut releases = state.releases.lock().unwrap();
    let generation = releases.entry(pack_str16(&symbol)).or_default();
    *generation = generation.wrapping_add(1);
    Json(json!({"released": symbol})).into_response()
}

pub fn start(
    catalog: Arc<InstrumentCatalog>,
    snapshots: Arc<MarkSnapshots>,
    clock: MarkClock,
    sdk: Arc<lightning_catalog::CatalogClient>,
    trading_version: u64,
) -> anyhow::Result<()> {
    let endpoint = risk_feed::Endpoint::from_shared(std::env::var("RISK_FEED_GRPC_URL")?)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let releases = ReleaseRequests::default();
    if let Ok(addr) = std::env::var("LIQUIDATOR_MGMT_ADDR") {
        let token = std::env::var("LIQUIDATOR_MGMT_TOKEN")?;
        anyhow::ensure!(
            token.len() >= 32,
            "LIQUIDATOR_MGMT_TOKEN must be at least 32 bytes"
        );
        let listener = runtime.block_on(tokio::net::TcpListener::bind(addr))?;
        let state = Management {
            token: token.into(),
            releases: releases.clone(),
        };
        let router = Router::new()
            .route("/mgmt/v1/catalog/status", get(move |State(state): State<Management>, headers: HeaderMap| async move {
                if !authorized(&headers, &state) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                Json(json!({"trading_version": trading_version, "sdk": sdk.status()})).into_response()
            }))
            .route(
                "/mgmt/v1/mark-prices/:symbol/reference",
                delete(release_reference),
            )
            .with_state(state);
        runtime.spawn(async move {
            if let Err(error) = axum::serve(listener, router).await {
                eprintln!("liquidator reference reset listener stopped: {error}");
            }
        });
    }
    std::thread::Builder::new()
        .name("liquidator-mark-feed".into())
        .spawn(move || {
            let snapshot_needed = AtomicBool::new(false);
            let policy = MarkPolicy::from_env();
            let mut book = ColdBook::default();
            runtime.block_on(risk_feed::poll_prices(
                endpoint,
                &snapshot_needed,
                |received, response| {
                    let update = book.receive(
                        response,
                        received,
                        clock.timestamp(received),
                        &policy,
                        &releases,
                    );
                    if update.reset {
                        snapshots.set_online(false);
                        for (id, _) in catalog.instruments() {
                            snapshots.publish(id, None, 0, update.epoch);
                        }
                    }
                    for mark in update.marks {
                        if let Some(id) = catalog.id(&mark.symbol) {
                            snapshots.publish(
                                id,
                                mark.price,
                                mark.observed.map_or(0, |at| clock.timestamp(at)),
                                update.epoch,
                            );
                        }
                    }
                    snapshots.set_online(update.online);
                    true
                },
            ));
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn unconfirmed_positive_price_cannot_replace_the_last_trusted_mark() {
        let mut book = ColdBook::default();
        let releases = ReleaseRequests::default();
        let policy = MarkPolicy {
            stale_after: Duration::from_secs(30),
            max_jump_bps: 1000,
            first_jump_bps: 1000,
            confirm_min: Duration::from_secs(10),
            confirm_max_bps: 5000,
        };
        let now = Instant::now();
        let mut read = |epoch, sequence, price: i64, as_of, snapshot| {
            book.receive(
                Some(GetMarkPricesResponse {
                    instance_epoch: epoch,
                    snapshot,
                    sequence,
                    marks: vec![MarkPrice {
                        sequence,
                        source_sequence: sequence,
                        price_atoms: price * 100_000_000,
                        source: "index".to_owned(),
                        symbol: "BTC_USDT".to_owned(),
                        as_of_unix_ms: as_of,
                    }],
                }),
                now,
                200,
                &policy,
                &releases,
            )
        };
        let accepted = read(1, 1, 100, 100, true);
        let expected = SymbolRules::for_symbol("BTC_USDT")
            .price_atoms_to_ticks(AmountAtoms::from_atoms(100 * 100_000_000))
            .unwrap();
        assert_eq!(accepted.marks[0].price, Some(expected));
        let refused = read(1, 2, 1, 120, false);
        assert_eq!(refused.marks[0].price, None);
        assert!(read(1, 1, 100, 100, true).marks.is_empty());
        assert!(
            read(1, 2, 1, 140, true).marks.is_empty(),
            "replay cannot renew ADL eligibility"
        );
        assert_eq!(
            read(2, 1, 1, 140, true).marks[0].price,
            None,
            "new epoch retains anchor"
        );
        assert_eq!(read(2, 2, 100, 150, false).marks[0].price, Some(expected));
    }

    #[tokio::test]
    async fn reference_release_requires_a_token_and_a_known_symbol() {
        let releases = ReleaseRequests::default();
        let state = Management {
            token: "test-token".into(),
            releases: releases.clone(),
        };
        let mut headers = HeaderMap::new();
        let symbol = || Path("BTC_USDT".to_owned());
        let response = release_reference(State(state.clone()), headers.clone(), symbol()).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        headers.insert("authorization", "Bearer test-token".parse().unwrap());
        let response = release_reference(
            State(state.clone()),
            headers.clone(),
            Path("UNKNOWN".into()),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let response = release_reference(State(state), headers, symbol()).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            releases.lock().unwrap().get(&pack_str16("BTC_USDT")),
            Some(&1)
        );
    }
}
