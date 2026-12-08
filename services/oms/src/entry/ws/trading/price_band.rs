use super::*;

pub(crate) fn best_opposing_from_depth(state: &AppState, symbol: &str, side: &str) -> Option<f64> {
    let buf = state.last_depth.get(symbol)?;
    let want_ask = side == "buy";
    ws_sbe::decode_best_price(&buf, want_ask)
}

pub(crate) const MARKET_RISK_DEPTH_LEVELS: usize = 256;

pub(crate) fn market_price_band_from_levels(
    levels: &[(i64, i64)],
    requested_lots: i64,
) -> Option<(i64, i64)> {
    if requested_lots <= 0 {
        return None;
    }
    let best = levels.first()?.0;
    let mut remaining = requested_lots;
    for &(price, qty) in levels {
        if price <= 0 || qty <= 0 {
            return None;
        }
        remaining -= qty;
        if remaining <= 0 {
            return Some((best, price));
        }
    }
    None
}

pub(crate) fn market_price_band_ticks(
    state: &AppState,
    engine: Option<&Arc<Mutex<MatchingEngine>>>,
    symbol: &str,
    side: Side,
    requested_lots: i64,
    rules: lightning_domain::symbol_rules::SymbolRules,
) -> Option<(i64, i64)> {
    if let Some(engine) = engine {
        let mut levels = [(0, 0); MARKET_RISK_DEPTH_LEVELS];
        let count = engine
            .lock()
            .unwrap()
            .fill_top_levels(side == Side::Sell, &mut levels);
        return market_price_band_from_levels(&levels[..count], requested_lots);
    }
    let depth = state.last_depth.get(symbol)?;
    let requested_qty = rules.lots_to_quantity(requested_lots);
    let (best, protection) =
        ws_sbe::decode_market_price_band(&depth, side == Side::Buy, requested_qty)?;
    Some((
        rules.price_to_ticks(best).ok()?,
        rules.price_to_ticks(protection).ok()?,
    ))
}
