use super::*;

pub(crate) fn best_opposing_from_depth(state: &AppState, symbol: &str, side: &str) -> Option<f64> {
    let buf = state.last_depth.get(symbol)?;
    let want_ask = side == "buy";
    ws_sbe::decode_best_price(&buf, want_ask)
}

pub(crate) fn market_price_band_ticks(
    state: &AppState,
    symbol: &str,
    side: Side,
    requested_lots: i64,
    rules: lightning_domain::symbol_rules::SymbolRules,
) -> Option<(i64, i64)> {
    let depth = state.last_depth.get(symbol)?;
    let requested_qty = rules.lots_to_quantity(requested_lots);
    let (best, protection) =
        ws_sbe::decode_market_price_band(&depth, side == Side::Buy, requested_qty)?;
    Some((
        rules.price_to_ticks(best).ok()?,
        rules.price_to_ticks(protection).ok()?,
    ))
}
