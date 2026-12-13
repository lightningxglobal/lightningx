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
    },
    symbol_rules::SymbolRules,
};
use lightning_transport::pack_str16;
use serde_json::{Value, json};

use super::server::{Ctx, LOG_TARGET, error};

pub(crate) use lightning_domain::risk::mark_policy::mark_stale_ms;

#[derive(Default)]
pub(crate) struct Marks {
    releases: BTreeMap<String, AtomicU64>,
}

impl Marks {
    pub(crate) fn new(configured: &str) -> Self {
        Self {
            releases: configured
                .split(',')
                .map(str::trim)
                .filter(|symbol| !symbol.is_empty())
                .map(|symbol| (symbol.to_owned(), AtomicU64::new(0)))
                .collect(),
        }
    }

    pub(crate) fn all_fresh(&self, engine: &RiskEngine) -> bool {
        !self.releases.is_empty()
            && self.releases.keys().all(|symbol| {
                engine
                    .liquidation_mark_ticks(
                        &pack_str16(symbol),
                        Duration::from_millis(mark_stale_ms()),
                    )
                    .is_some()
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
    let rows: Vec<_> = ctx.marks.releases.keys().filter_map(|symbol| {
        let key = pack_str16(symbol);
        let mark = *ctx.engine.mark_updated_symbols.get(&key)?;
        let rules = SymbolRules::try_for_symbol(symbol)?;
        let fresh = ctx.engine.liquidation_mark_ticks(&key, Duration::from_millis(mark_stale_ms())).is_some();
        Some(json!({
            "symbol": symbol,
            "price_atoms": rules.ticks_to_price_atoms(mark.price_ticks).ok().map(AmountAtoms::atoms),
            "ticks": mark.price_ticks,
            "age_ms": mark.at.elapsed().as_millis() as u64,
            "source": "risk-feed",
            "fresh": fresh,
        }))
    }).collect();
    Json(json!({"marks": rows, "marks_fresh": ctx.marks.all_fresh(&ctx.engine)}))
}

#[derive(Default)]
struct FeedState {
    policy: MarkGuard,
    applied_release: u64,
    active: bool,
    disputed: bool,
    latest_as_of: u64,
}

impl FeedState {
    fn on_quote(
        &mut self,
        engine: &RiskEngine,
        symbol: [u8; 16],
        rules: SymbolRules,
        policy: &MarkPolicy,
        release: u64,
        quote: Quote<'_>,
    ) -> MarkDecision {
        let reconnect = quote.snapshot && !self.disputed && self.policy.repeats_last(quote);
        let decision = self.policy.observe(
            policy,
            quote,
            engine.mark_anchor_ticks(&symbol),
            release != self.applied_release,
        );
        match decision {
            MarkDecision::Accepted => {
                self.applied_release = release;
                self.disputed = false;
                let epoch = engine.mark_dispute_epoch(&symbol);
                if !engine.mark_is_posted(&symbol)
                    || engine.mark_price_ticks(&symbol) != Some(quote.ticks)
                {
                    engine.set_mark_price_at(
                        symbol,
                        quote.ticks,
                        rules.notional_scale,
                        Some(quote.at),
                    );
                } else {
                    engine.refresh_mark_observation(&symbol, quote.at);
                }
                engine.clear_mark_dispute(symbol, epoch);
                self.active = true;
            }
            MarkDecision::OutOfBand | MarkDecision::Unavailable | MarkDecision::BadPrice => {
                self.disputed = true;
                self.active = false;
                engine.dispute_mark(symbol);
            }
            MarkDecision::StaleSequence if reconnect => {
                let epoch = engine.mark_dispute_epoch(&symbol);
                engine.clear_mark_dispute(symbol, epoch);
                self.active = true;
            }
            _ => {}
        }
        decision
    }
}

pub(crate) fn start_mark_feed(engine: Arc<RiskEngine>, marks: Arc<Marks>) -> anyhow::Result<()> {
    let Ok(addr) = std::env::var("RISK_FEED_GRPC_URL") else {
        tracing::warn!(target: LOG_TARGET, "RISK_FEED_GRPC_URL is unset; split OMS has no mark feed");
        return Ok(());
    };
    let policy = MarkPolicy::from_env();
    let endpoint = risk_feed::Endpoint::from_shared(addr)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    std::thread::Builder::new()
        .name("oms-mark-feed".into())
        .spawn(move || {
            let mut instruments: BTreeMap<_, _> = marks
                .releases
                .iter()
                .filter_map(|(symbol, release)| {
                    Some((
                        symbol,
                        (
                            pack_str16(symbol),
                            SymbolRules::try_for_symbol(symbol)?,
                            release,
                            FeedState::default(),
                        ),
                    ))
                })
                .collect();
            let snapshot_needed = AtomicBool::new(false);
            let mut epoch = 0;
            runtime.block_on(risk_feed::poll_prices(
                endpoint,
                &snapshot_needed,
                |received: Instant, response| {
                    if response.as_ref().is_none_or(|response| response.snapshot) {
                        for (symbol, _, _, state) in instruments.values_mut() {
                            if state.active {
                                state.active = false;
                                engine.dispute_mark(*symbol);
                            }
                        }
                    }
                    if let Some(response) = response {
                        if epoch != response.instance_epoch {
                            epoch = response.instance_epoch;
                            for (_, _, _, state) in instruments.values_mut() {
                                state.policy.reset_source_sequences();
                            }
                        }
                        let now_ms = risk_feed::unix_ms(SystemTime::now());
                        for quote in response.marks {
                            let Some((symbol, rules, release, state)) =
                                instruments.get_mut(&quote.symbol)
                            else {
                                continue;
                            };
                            if quote.as_of_unix_ms != 0
                                && (quote.as_of_unix_ms < state.latest_as_of
                                    || (response.snapshot
                                        && state.disputed
                                        && quote.as_of_unix_ms == state.latest_as_of))
                            {
                                continue;
                            }
                            let observed =
                                risk_feed::observed_at(received, now_ms, quote.as_of_unix_ms);
                            let ticks = if observed.is_none() {
                                -1
                            } else if quote.price_atoms == 0 {
                                0
                            } else {
                                rules
                                    .price_atoms_to_ticks(AmountAtoms::from_atoms(
                                        quote.price_atoms,
                                    ))
                                    .unwrap_or(-1)
                            };
                            let release = if observed.is_some_and(|at| {
                                received.saturating_duration_since(at) <= policy.stale_after
                            }) {
                                release.load(Ordering::Acquire)
                            } else {
                                state.applied_release
                            };
                            let decision = state.on_quote(
                                &engine,
                                *symbol,
                                *rules,
                                &policy,
                                release,
                                Quote {
                                    source: &quote.source,
                                    sequence: quote.source_sequence,
                                    ticks,
                                    at: observed.unwrap_or(received),
                                    snapshot: response.snapshot,
                                },
                            );
                            if matches!(
                                decision,
                                MarkDecision::Accepted
                                    | MarkDecision::OutOfBand
                                    | MarkDecision::Unavailable
                            ) {
                                state.latest_as_of = quote.as_of_unix_ms;
                            }
                        }
                    }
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
        let engine = RiskEngine::new();
        let symbol = pack_str16("BTC_USDT");
        let rules = SymbolRules::for_symbol("BTC_USDT");
        let policy = MarkPolicy {
            stale_after: Duration::from_secs(30),
            max_jump_bps: 1000,
            first_jump_bps: 1000,
            confirm_min: Duration::from_secs(10),
            confirm_max_bps: 5000,
        };
        let mut state = FeedState::default();
        let at = Instant::now();
        let quote = |sequence, ticks, snapshot| Quote {
            source: "index",
            sequence,
            ticks,
            at,
            snapshot,
        };
        state.on_quote(&engine, symbol, rules, &policy, 0, quote(1, 100, false));

        engine.dispute_mark(symbol);
        state.active = false;
        state.on_quote(
            &engine,
            symbol,
            rules,
            &policy,
            0,
            Quote {
                at: at + Duration::from_secs(1),
                ..quote(1, 100, true)
            },
        );
        assert!(!engine.mark_disputed(&symbol));
        assert_eq!(engine.mark_updated_symbols.get(&symbol).unwrap().at, at);

        state.on_quote(&engine, symbol, rules, &policy, 1, quote(2, -1, false));
        assert!(
            !state.active,
            "an empty successful poll must not renew the last mark"
        );
        assert_eq!(state.applied_release, 0);
        assert!(engine.mark_disputed(&symbol));
        state.on_quote(&engine, symbol, rules, &policy, 0, quote(2, 100, false));
        assert!(!engine.mark_disputed(&symbol));

        state.on_quote(&engine, symbol, rules, &policy, 0, quote(3, 200, false));
        assert!(engine.mark_disputed(&symbol));
        state.on_quote(&engine, symbol, rules, &policy, 1, quote(1, 100, true));
        state.on_quote(&engine, symbol, rules, &policy, 1, quote(3, 200, true));
        state.on_quote(&engine, symbol, rules, &policy, 1, quote(4, 0, false));
        assert_eq!(state.applied_release, 0);
        assert_eq!(engine.mark_price_ticks(&symbol), Some(100));
        assert!(engine.mark_disputed(&symbol));

        state.on_quote(&engine, symbol, rules, &policy, 1, quote(5, 200, false));
        assert_eq!(state.applied_release, 1);
        assert_eq!(engine.mark_price_ticks(&symbol), Some(200));
        assert!(!engine.mark_disputed(&symbol));
        state.on_quote(&engine, symbol, rules, &policy, 1, quote(6, 100, false));
        assert!(engine.mark_disputed(&symbol));
    }
}
