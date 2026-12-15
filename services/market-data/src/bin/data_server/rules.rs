use axum::response::Response;
use super::*;
use lightning_domain::{money::AmountAtoms, symbol_rules::SymbolRules};
use std::collections::HashSet;

pub(super) async fn trading_rules(State(state): State<AppState>) -> Response {
    let rows = sqlx::query_as::<_, (i32, String)>(
        "SELECT instrument_id, symbol FROM symbols WHERE active AND instrument_id IS NOT NULL ORDER BY instrument_id",
    )
    .fetch_all(state.db.as_ref())
    .await;
    match rows {
        Ok(rows) => Json(catalog(rows)).into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

fn catalog(rows: Vec<(i32, String)>) -> Vec<Value> {
    // Public binary frames carry only the first eight bytes of a symbol.
    let ambiguous: HashSet<_> = rows.iter()
        .filter_map(|(_, name)| name.as_bytes().get(..8).filter(|_| name.len() > 8))
        .collect();
    rows.iter().filter_map(|(id, name)| {
        if name.len() > 8 || ambiguous.contains(name.as_bytes()) {
            return None;
        }
        let rules = SymbolRules::try_for_symbol(name)?;
        let tick = AmountAtoms::from_atoms(rules.price_tick_atoms).to_decimal_string();
        let step = AmountAtoms::from_atoms(rules.quantity_step_atoms).to_decimal_string();
        let scale = |s: &str| s.split_once('.').map_or(0, |(_, frac)| frac.len());
        Some(json!({
            "instrument_id": id, "symbol": name, "price_scale": scale(&tick),
            "qty_scale": scale(&step), "tick_size": tick, "step_size": step,
            "min_qty": step, "min_notional": rules.min_notional.to_string(),
            "default_leverage": rules.default_leverage, "price_band_bps": rules.price_band_bps,
            "trading_state": "LISTED"
        }))
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rules_preserve_exact_steps_and_exclude_ambiguous_symbols() {
        let rows = catalog(vec![(1, "BTC_USDT".into()), (2, "ETH_USDT".into()), (3, "BTC_USDT_X".into()), (4, "UNKNOWN".into())]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["symbol"], "ETH_USDT");
        assert_eq!(rows[0]["tick_size"], "0.01");
        assert_eq!(rows[0]["step_size"], "0.0001");
    }
}
