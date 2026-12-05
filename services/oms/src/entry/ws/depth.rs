use super::*;

/// Build a depth snapshot SBE frame for the given symbol from the matching engine.
pub(super) fn build_depth_sbe(engine: &Mutex<MatchingEngine>, symbol: &str) -> Vec<u8> {
    // Listed: called only for a standalone engine's symbol, and engines
    // are built only for SYMBOLS, which the OMS checks at boot.
    let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(symbol);
    let (raw_bids, raw_asks) = {
        let eng = engine.lock().unwrap();
        (eng.get_top_levels(10, true), eng.get_top_levels(10, false))
    };
    let bids: Vec<(f64, f64)> = raw_bids
        .into_iter()
        .filter(|(_, q)| *q > 0)
        .map(|(p, q)| (rules.ticks_to_price(p), rules.lots_to_quantity(q)))
        .collect();
    let asks: Vec<(f64, f64)> = raw_asks
        .into_iter()
        .filter(|(_, q)| *q > 0)
        .map(|(p, q)| (rules.ticks_to_price(p), rules.lots_to_quantity(q)))
        .collect();
    ws_sbe::encode_depth(unix_now(), symbol, &bids, &asks)
}

/// Build a depth snapshot JSON for the given symbol from the matching engine.
/// Kept for unit tests only.
#[cfg(test)]
pub(super) fn build_depth_json(engine: &Mutex<MatchingEngine>, symbol: &str) -> String {
    let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(symbol);
    let (bids, asks) = {
        let eng = engine.lock().unwrap();
        (eng.get_top_levels(10, true), eng.get_top_levels(10, false))
    };
    let bids: Vec<_> = bids
        .into_iter()
        .filter(|(_, q)| *q > 0)
        .map(|(p, q)| (rules.ticks_to_price(p), rules.lots_to_quantity(q)))
        .collect();
    let asks: Vec<_> = asks
        .into_iter()
        .filter(|(_, q)| *q > 0)
        .map(|(p, q)| (rules.ticks_to_price(p), rules.lots_to_quantity(q)))
        .collect();
    serde_json::json!({
        "type": "depth",
        "symbol": symbol,
        "bids": bids,
        "asks": asks,
        "ts": unix_now()
    })
    .to_string()
}

/// Build and broadcast a depth snapshot for the given symbol.
pub fn broadcast_depth_pub(state: &AppState, symbol: &str) {
    if let Some(engines) = &state.engines {
        if let Some(engine) = engines.get(symbol) {
            state
                .market_fanout
                .send_owned(build_depth_sbe(engine.value(), symbol));
        }
    } else if let Some(depth_bytes) = state.last_depth.get(symbol) {
        // last_depth stores SBE bytes — send directly.
        state.market_fanout.send_bytes(depth_bytes.clone());
    }
}

// ─── Background market data broadcaster ─────────────────────────────────────

/// Snapshot every engine's top-of-book under brief per-engine locks.
/// Returned as owned data so the caller can build/send messages without
/// holding any DashMap shard or engine lock.
pub(super) fn snapshot_all_engines(
    engines: &DashMap<String, Arc<Mutex<MatchingEngine>>>,
) -> Vec<(String, Vec<(f64, f64)>, Vec<(f64, f64)>)> {
    engines
        .iter()
        .map(|entry| {
            let symbol = entry.key().clone();
            // Listed: engines are built only for SYMBOLS (checked at boot).
            let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(&symbol);
            let eng = entry.value().lock().unwrap();
            let bids: Vec<_> = eng
                .get_top_levels(10, true)
                .into_iter()
                .filter(|(_, q)| *q > 0)
                .map(|(p, q)| (rules.ticks_to_price(p), rules.lots_to_quantity(q)))
                .collect();
            let asks: Vec<_> = eng
                .get_top_levels(10, false)
                .into_iter()
                .filter(|(_, q)| *q > 0)
                .map(|(p, q)| (rules.ticks_to_price(p), rules.lots_to_quantity(q)))
                .collect();
            (symbol, bids, asks)
        })
        .collect()
}

pub async fn market_data_broadcaster(state: AppState) {
    let mut depth_interval = tokio::time::interval(std::time::Duration::from_millis(200));
    depth_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = depth_interval.tick() => {
                if state.market_fanout.subscriber_count() == 0 {
                    continue;
                }
                // Only broadcast depth from local engines in standalone mode.
                // In Aeron mode, depth is pushed by exchange_engine via Aeron.
                if let Some(ref engines) = state.engines {
                    for (symbol, bids, asks) in snapshot_all_engines(engines) {
                        let msg = ws_sbe::encode_depth(unix_now(), &symbol, &bids, &asks);
                        let _ = state.market_fanout.send_owned(msg);
                    }
                }
            }
        }
    }
}
