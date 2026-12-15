//! Validates gRPC marks on the feed thread and serves management status.

use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use lightning_domain::{
    money::AmountAtoms,
    risk::{
        RiskEngine,
        mark_policy::{MarkDecision, MarkGuard, MarkPolicy, Quote},
        mark_snapshot::{FeedMarks, MarkClock},
    },
    symbol_rules::SymbolRules,
};
use lightning_transport::pack_str16;
use liquidator::catalog::{CATALOG_URL_ENV, InstrumentCatalog, MARK_CATALOG_URL_ENV};
use serde_json::{Value, json};

use super::server::{Ctx, LOG_TARGET, error};

pub(crate) use lightning_domain::risk::mark_policy::mark_stale_ms;

#[derive(Default)]
pub(crate) struct Marks {
    pub(super) catalog: Option<crate::catalog::Monitor>,
    releases: BTreeMap<String, AtomicU64>,
    feed: Option<Arc<FeedMarks>>,
}

impl Marks {
    pub(crate) fn new(configured: &str) -> Self {
        Self {
            catalog: None,
            releases: configured
                .split(',')
                .map(str::trim)
                .filter(|symbol| !symbol.is_empty())
                .map(|symbol| (symbol.to_owned(), AtomicU64::new(0)))
                .collect(),
            feed: None,
        }
    }

    pub(crate) async fn load(
        configured: &str, engine: &RiskEngine, orders: Option<&crate::catalog::Orders>,
    ) -> anyhow::Result<Self> {
        let mut marks = Self::new(configured);
        marks.catalog = orders.map(crate::catalog::Orders::monitor);
        if std::env::var_os("RISK_FEED_GRPC_URL").is_none() {
            return Ok(marks);
        }
        let ids = if let Some(orders) = orders {
            orders.approved.listed_instruments().map(|i| i.instrument_id as u16).collect()
        } else {
            let url = std::env::var(MARK_CATALOG_URL_ENV)
                .or_else(|_| std::env::var(CATALOG_URL_ENV))
                .map_err(|_| {
                    anyhow::anyhow!(
                        "split OMS with a mark feed needs a lightning-data instrument catalog"
                    )
                })?;
            let catalog = InstrumentCatalog::load(&url).await?;
            marks
                .releases
                .keys()
                .map(|symbol| {
                    let key = pack_str16(symbol);
                    let id = catalog.id(&key).ok_or_else(|| {
                        anyhow::anyhow!("instrument missing from mark catalog: {symbol}")
                    })?;
                    // The risk engine is keyed by the process instrument table; the mark slots by the
                    // catalog. They are the same `symbols.instrument_id`; refuse to start if not.
                    anyhow::ensure!(
                        lightning_transport::wire::instruments::id_of(&key) == id,
                        "instrument id of {symbol} differs between the mark catalog and the instrument table"
                    );
                    Ok(id)
                })
                .collect::<anyhow::Result<Vec<_>>>()?
        };
        let clock = MarkClock::new(Instant::now(), risk_feed::unix_ms(SystemTime::now()));
        let feed = Arc::new(FeedMarks::new(ids, clock));
        engine
            .attach_feed_marks(Arc::clone(&feed))
            .map_err(anyhow::Error::msg)?;
        marks.feed = Some(feed);
        Ok(marks)
    }

    pub(crate) fn has_feed(&self) -> bool {
        self.feed.is_some()
    }

    pub(crate) fn all_fresh(&self, engine: &RiskEngine) -> bool {
        !self.releases.is_empty()
            && self.releases.keys().all(|symbol| {
                let key = pack_str16(symbol);
                match &self.feed {
                    Some(feed) => feed.eligible_price(lightning_transport::wire::instruments::id_of(&key), mark_stale_ms()).is_some(),
                    None => engine
                        .liquidation_mark_ticks(lightning_transport::wire::instruments::id_of(&key), Duration::from_millis(mark_stale_ms()))
                        .is_some(),
                }
            })
    }
}

pub(super) async fn release_reference(
    State(ctx): State<Arc<Ctx>>,
    Path(symbol): Path<String>,
) -> Response {
    let Some(release) = ctx.marks.releases.get(&symbol) else {
        return error(StatusCode::NOT_FOUND, "unknown symbol");
    };
    release.fetch_add(1, Ordering::Release);
    tracing::warn!(target: LOG_TARGET, %symbol, "mark reference released by the operator");
    Json(json!({"released": symbol})).into_response()
}

pub(super) async fn get_marks(State(ctx): State<Arc<Ctx>>) -> Json<Value> {
    let rows: Vec<_> = ctx
        .marks
        .releases
        .keys()
        .filter_map(|symbol| {
            let key = pack_str16(symbol);
            let (ticks, age_ms, fresh) = if let Some(feed) = &ctx.marks.feed {
                let mark = feed.quote(lightning_transport::wire::instruments::id_of(&key))?;
                let ticks = mark.price_ticks?;
                let now_ms = feed.clock.timestamp(Instant::now());
                let fresh = mark.eligible_price(now_ms, mark_stale_ms()).is_some();
                (ticks, now_ms.saturating_sub(mark.observed_ms), fresh)
            } else {
                let mark = *ctx.engine.mark_updated_symbols.get(&lightning_transport::wire::instruments::id_of(&key))?;
                let fresh = ctx
                    .engine
                    .liquidation_mark_ticks(lightning_transport::wire::instruments::id_of(&key), Duration::from_millis(mark_stale_ms()))
                    .is_some();
                (
                    mark.price_ticks,
                    mark.at.elapsed().as_millis() as u64,
                    fresh,
                )
            };
            let rules = SymbolRules::try_for_symbol(symbol)?;
            Some(json!({
                "symbol": symbol,
                "price_atoms": rules.ticks_to_price_atoms(ticks).ok().map(AmountAtoms::atoms),
                "ticks": ticks,
                "age_ms": age_ms,
                "source": "risk-feed",
                "fresh": fresh,
            }))
        })
        .collect();
    Json(json!({"marks": rows, "marks_fresh": ctx.marks.all_fresh(&ctx.engine)}))
}

#[derive(Default)]
struct FeedState {
    policy: MarkGuard,
    applied_release: u64,
    disputed: bool,
    latest_as_of: u64,
    last: Option<(i64, u64)>,
}

// The accepted observation in this result is the source time. Disputes
// keep the retained price in the shared slot.
enum Publication {
    Quote(i64, u64),
    Dispute,
}

impl FeedState {
    fn on_quote(
        &mut self,
        anchor: Option<i64>,
        policy: &MarkPolicy,
        release: u64,
        quote: Quote<'_>,
        as_of: u64,
    ) -> Option<Publication> {
        if as_of != 0
            && (as_of < self.latest_as_of
                || (quote.snapshot && self.disputed && as_of == self.latest_as_of))
        {
            return None;
        }
        let reconnect = quote.snapshot
            && !self.disputed
            && as_of == self.latest_as_of
            && self.policy.repeats_last(quote);
        let anchor = self.last.map(|(price, _)| price).or(anchor);
        match self
            .policy
            .observe(policy, quote, anchor, release != self.applied_release)
        {
            MarkDecision::Accepted => {
                self.applied_release = release;
                self.disputed = false;
                self.latest_as_of = as_of;
                self.last = Some((quote.ticks, as_of));
                Some(Publication::Quote(quote.ticks, as_of))
            }
            MarkDecision::OutOfBand | MarkDecision::Unavailable | MarkDecision::BadPrice => {
                if as_of != 0 && quote.ticks >= 0 {
                    self.latest_as_of = as_of;
                }
                self.disputed = true;
                Some(Publication::Dispute)
            }
            MarkDecision::StaleSequence if reconnect => self
                .last
                .map(|(price, original_as_of)| Publication::Quote(price, original_as_of)),
            _ => None,
        }
    }
}

pub(crate) fn start_mark_feed(
    engine: Arc<RiskEngine>,
    marks: Arc<Marks>,
    external_liquidation: bool,
) -> anyhow::Result<()> {
    let Some(feed) = marks.feed.clone() else {
        tracing::warn!(target: LOG_TARGET, "RISK_FEED_GRPC_URL is unset; split OMS has no mark feed");
        return Ok(());
    };
    let endpoint = risk_feed::Endpoint::from_shared(std::env::var("RISK_FEED_GRPC_URL")?)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let mut projection = BTreeMap::new();
    for symbol in marks.releases.keys() {
        let key = pack_str16(symbol);
        let id = lightning_transport::wire::instruments::id_of(&key);
        if id == 0 {
            continue;
        }
        if let Some(rules) = SymbolRules::try_for_symbol(symbol) {
            projection.insert(id, (key, rules.notional_scale));
        }
    }
    if external_liquidation {
        // A mark change then only records the mark; each account is valued and its admission
        // decided where it is read, so nothing here walks the holders.
        tracing::info!(target: LOG_TARGET, "external liquidation: positions are valued when read");
        engine.enable_lazy_valuation(projection.iter().map(|(id, (_, scale))| (*id, *scale)).collect());
    }
    let projection_feed = feed.clone();
    let projection_engine = engine.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            projection_feed.snapshots.drain_changes(|id| {
                if let Some(&(key, scale)) = projection.get(&id) {
                    projection_engine.apply_feed_projection(lightning_transport::wire::instruments::id_of(&key), scale);
                }
            });
        }
    });
    std::thread::Builder::new()
        .name("oms-mark-feed".into())
        .spawn(move || {
            let mut instruments: BTreeMap<_, _> = marks
                .releases
                .iter()
                .filter_map(|(symbol, release)| {
                    let key = pack_str16(symbol);
                    Some((
                        symbol,
                        (
                            Some(lightning_transport::wire::instruments::id_of(&key)).filter(|id| *id != 0)?,
                            key,
                            SymbolRules::try_for_symbol(symbol)?,
                            release,
                            FeedState::default(),
                        ),
                    ))
                })
                .collect();
            let snapshot_needed = AtomicBool::new(false);
            let policy = MarkPolicy::from_env();
            let mut epoch = 0;
            runtime.block_on(risk_feed::poll_prices(
                endpoint,
                &snapshot_needed,
                |received, response| {
                    if response.as_ref().is_none_or(|response| response.snapshot) {
                        feed.snapshots.set_online(false);
                        for (id, _, _, _, _) in instruments.values() {
                            feed.snapshots.publish(*id, None, 0, epoch);
                        }
                    }
                    let Some(response) = response else {
                        return true;
                    };
                    if epoch != response.instance_epoch {
                        epoch = response.instance_epoch;
                        for (_, _, _, _, state) in instruments.values_mut() {
                            state.policy.reset_source_sequences();
                        }
                    }
                    let now_ms = feed.clock.timestamp(received);
                    for mark in response.marks {
                        let Some((id, key, rules, release, state)) =
                            instruments.get_mut(&mark.symbol)
                        else {
                            continue;
                        };
                        let observed = risk_feed::observed_at(received, now_ms, mark.as_of_unix_ms);
                        let ticks = if observed.is_none() {
                            -1
                        } else if mark.price_atoms == 0 {
                            0
                        } else {
                            rules
                                .price_atoms_to_ticks(AmountAtoms::from_atoms(mark.price_atoms))
                                .unwrap_or(-1)
                        };
                        let release = if observed.is_some_and(|at| {
                            received.saturating_duration_since(at) <= policy.stale_after
                        }) {
                            release.load(Ordering::Acquire)
                        } else {
                            state.applied_release
                        };
                        let anchor = if state.last.is_none() {
                            engine.mark_anchor_ticks(lightning_transport::wire::instruments::id_of(key))
                        } else {
                            None
                        };
                        match state.on_quote(
                            anchor,
                            &policy,
                            release,
                            Quote {
                                source: &mark.source,
                                sequence: mark.source_sequence,
                                ticks,
                                at: observed.unwrap_or(received),
                                snapshot: response.snapshot,
                            },
                            mark.as_of_unix_ms,
                        ) {
                            Some(Publication::Quote(price, as_of)) => {
                                feed.snapshots.publish(*id, Some(price), as_of, epoch)
                            }
                            Some(Publication::Dispute) => {
                                feed.snapshots.publish(*id, None, 0, epoch)
                            }
                            None => {}
                        }
                    }
                    feed.snapshots.set_online(true);
                    true
                },
            ));
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_valid_quote_clears_dispute_or_consumes_a_release() {
        let policy = MarkPolicy {
            stale_after: Duration::from_secs(30),
            max_jump_bps: 1000,
            first_jump_bps: 1000,
            confirm_min: Duration::from_secs(10),
            confirm_max_bps: 5000,
        };
        let mut state = FeedState::default();
        let at = Instant::now();
        let mut apply = |sequence, ticks, as_of, snapshot, release| {
            state.on_quote(
                None,
                &policy,
                release,
                Quote {
                    source: "index",
                    sequence,
                    ticks,
                    at,
                    snapshot,
                },
                as_of,
            )
        };
        assert!(matches!(
            apply(1, 100, 1000, false, 0),
            Some(Publication::Quote(100, 1000))
        ));
        assert!(apply(1, 100, 1001, true, 0).is_none());
        assert!(matches!(
            apply(1, 100, 1000, true, 0),
            Some(Publication::Quote(100, 1000))
        ));
        assert!(matches!(
            apply(2, -1, 1002, false, 1),
            Some(Publication::Dispute)
        ));
        assert!(apply(1, 100, 1000, true, 1).is_none());
        assert!(matches!(
            apply(3, 0, 1003, false, 1),
            Some(Publication::Dispute)
        ));
        assert!(matches!(
            apply(4, 200, 1004, false, 1),
            Some(Publication::Quote(200, 1004))
        ));
        assert!(matches!(
            apply(5, 100, 1005, false, 1),
            Some(Publication::Dispute)
        ));
        assert_eq!(state.applied_release, 1);
    }
}
