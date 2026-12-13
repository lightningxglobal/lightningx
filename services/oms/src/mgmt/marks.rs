//! Pulls authoritative marks off the order workers and exposes read-only status.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use axum::{Json, extract::State};
use lightning_domain::{money::AmountAtoms, risk::RiskEngine, symbol_rules::SymbolRules};
use lightning_transport::pack_str16;
use serde_json::{Value, json};

use super::server::Ctx;

pub(crate) fn mark_stale_ms() -> u64 {
    std::env::var("MARK_STALE_MS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(lightning_domain::risk::engine::DEFAULT_MARK_STALE_MS)
}

#[derive(Default)]
pub(crate) struct Marks {
    symbols: Vec<String>,
}

impl Marks {
    pub(crate) fn from_env() -> Self {
        let configured =
            std::env::var("SYMBOLS").unwrap_or_else(|_| "ETH_USDT,BTC_USDT,SOL_USDT".into());
        Self {
            symbols: configured
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
        }
    }

    pub(crate) fn all_fresh(&self, engine: &RiskEngine) -> bool {
        !self.symbols.is_empty()
            && self.symbols.iter().all(|symbol| {
                engine
                    .liquidation_mark_ticks(&pack_str16(symbol), Duration::from_millis(mark_stale_ms()))
                    .is_some()
            })
    }
}

pub(super) async fn get_marks(State(ctx): State<Arc<Ctx>>) -> Json<Value> {
    let rows: Vec<_> = ctx.marks.symbols.iter().filter_map(|symbol| {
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

pub(crate) fn start_mark_feed(engine: Arc<RiskEngine>, configured: &str) -> anyhow::Result<()> {
    let Ok(addr) = std::env::var("RISK_FEED_GRPC_URL") else {
        return Ok(());
    };
    engine.set_mark_stale_after_ms(mark_stale_ms().min(risk_feed::QUOTE_LEASE.as_millis() as u64));
    let endpoint = risk_feed::Endpoint::from_shared(addr)?;
    let instruments: BTreeMap<_, _> = configured
        .split(',')
        .map(str::trim)
        .filter_map(|symbol| {
            Some((
                symbol.to_owned(),
                (pack_str16(symbol), SymbolRules::try_for_symbol(symbol)?),
            ))
        })
        .collect();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    std::thread::Builder::new()
        .name("oms-mark-feed".into())
        .spawn(move || {
            let mut valid = BTreeMap::new();
            let snapshot_needed = std::sync::atomic::AtomicBool::new(false);
            runtime.block_on(risk_feed::poll_prices(
                endpoint,
                &snapshot_needed,
                |received, response| {
                    if response.as_ref().is_none_or(|response| response.snapshot) {
                        for (symbol, _) in std::mem::take(&mut valid) {
                            engine.dispute_mark(symbol);
                        }
                    }
                    if let Some(response) = response {
                        for quote in response.marks {
                            let Some(&(symbol, rules)) = instruments.get(&quote.symbol) else {
                                continue;
                            };
                            let price = rules
                                .price_atoms_to_ticks(AmountAtoms::from_atoms(quote.price_atoms));
                            let Ok(ticks) = price else {
                                if valid.remove(&symbol).is_some() {
                                    engine.dispute_mark(symbol);
                                }
                                continue;
                            };
                            if valid.insert(symbol, ticks) != Some(ticks) {
                                let dispute = engine.mark_dispute_epoch(&symbol);
                                engine.set_mark_price_at(
                                    symbol,
                                    ticks,
                                    rules.notional_scale,
                                    Some(received),
                                );
                                engine.clear_mark_dispute(symbol, dispute);
                            }
                        }
                        for symbol in valid.keys() {
                            engine.refresh_mark_observation(symbol, received);
                        }
                    }
                    true
                },
            ));
        })?;
    Ok(())
}
