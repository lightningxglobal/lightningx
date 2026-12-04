use super::*;

/// Per-order metadata kept in the spin thread's local HashMap so cancel +
/// settle handling never has to SELECT from PG. PR5 expanded this from
/// just `user_id` to the full fund-release shape: when CANCELED arrives,
/// we need to know `freeze_price`, `quantity`, `filled`, `side`, and
/// `symbol` to release the correct asset and amount.
///
/// Fixed-size byte arrays for symbol/side keep this Copy (no String
/// alloc), and let the spin loop work without heap allocation per
/// order_update event.
#[derive(Clone, Copy)]
pub(super) struct OrderRuntimeMeta {
    pub(super) user_id: i64,
    pub(super) freeze_price: f64,
    pub(super) quantity: f64,
    pub(super) filled: f64,
    pub(super) last_maker_trade_seq: Option<u64>,
    /// 0 = buy, 1 = sell — same encoding as SbeNewOrder.side.
    pub(super) side: u8,
    pub(super) symbol: [u8; 16],
    /// Non-zero for forced-liquidation orders. Passed to RiskEngine::on_fill
    /// so the user is settled at this price; spread → insurance fund.
    pub(super) liq_price_ticks: i64,
    /// Margin reserved by check_and_reserve_margin for this order (atoms).
    /// Decremented by fills so cancellation releases only the unconsumed part.
    pub(super) remaining_margin_atoms: i64,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn remember_runtime_order(
    cache: &DashMap<u64, OrderRuntimeMeta>,
    order_id: u64,
    user_id: i64,
    freeze_price: f64,
    quantity: f64,
    side: u8,
    symbol: [u8; 16],
    initial_margin_atoms: i64,
) {
    cache.insert(
        order_id,
        OrderRuntimeMeta {
            user_id,
            freeze_price,
            quantity,
            filled: 0.0,
            last_maker_trade_seq: None,
            side,
            symbol,
            liq_price_ticks: 0,
            remaining_margin_atoms: initial_margin_atoms,
        },
    );
}

pub(super) fn remap_runtime_order_id(cache: &DashMap<u64, OrderRuntimeMeta>, from: u64, to: u64) {
    if from != to {
        if let Some((_, meta)) = cache.remove(&from) {
            cache.insert(to, meta);
        }
    }
}

pub(super) fn runtime_user_id(cache: &DashMap<u64, OrderRuntimeMeta>, order_id: u64) -> i64 {
    cache.get(&order_id).map(|m| m.user_id).unwrap_or(0)
}

/// Lookup full meta (used by cancel/fill release paths in PR5b/d).
pub(super) fn runtime_meta(cache: &DashMap<u64, OrderRuntimeMeta>, order_id: u64) -> Option<OrderRuntimeMeta> {
    cache.get(&order_id).map(|r| *r)
}

/// Update the filled accumulator after a partial-fill event so subsequent
/// cancel-release uses the right remaining quantity.
pub(super) fn runtime_bump_filled(cache: &DashMap<u64, OrderRuntimeMeta>, order_id: u64, filled_qty: f64) {
    if let Some(mut meta) = cache.get_mut(&order_id) {
        meta.filled = filled_qty;
    }
}

pub(super) fn runtime_consume_fill_margin(
    cache: &DashMap<u64, OrderRuntimeMeta>,
    order_id: u64,
    fill_qty: f64,
    fill_margin_atoms: i64,
) -> Option<i64> {
    let mut meta = cache.get_mut(&order_id)?;
    meta.filled = (meta.filled + fill_qty).min(meta.quantity);
    let consumed = fill_margin_atoms.max(0).min(meta.remaining_margin_atoms);
    meta.remaining_margin_atoms -= consumed;
    Some(consumed)
}

pub(super) fn remove_runtime_order(cache: &DashMap<u64, OrderRuntimeMeta>, order_id: u64, client_id: u64) {
    cache.remove(&order_id);
    if order_id != client_id {
        cache.remove(&client_id);
    }
}

pub(super) fn restored_order_margin(
    symbol: &str,
    freeze_price: f64,
    quantity: f64,
    filled: f64,
    trades: Vec<(i64, i64)>,
) -> Result<i64, &'static str> {
    use lightning_domain::risk::calc::{calc_initial_margin_atoms, calc_notional_atoms};
    use lightning_domain::symbol_rules::SymbolRules;
    let rules = SymbolRules::for_symbol(symbol);
    let price = rules.price_to_ticks(freeze_price)?;
    let total = rules.quantity_to_lots(quantity)?;
    let persisted_filled = if filled == 0.0 { 0 } else { rules.quantity_to_lots(filled)? };
    let margin_for = |ticks, lots| calc_initial_margin_atoms(
        calc_notional_atoms(ticks, lots, rules.notional_scale), rules.default_leverage,
    );
    let mut executed_lots = 0_i64;
    let mut remaining = margin_for(price, total);
    for (trade_price, trade_size) in trades {
        if trade_price <= 0 || trade_size <= 0
            || trade_price % rules.price_tick_atoms != 0
            || trade_size % rules.quantity_step_atoms != 0
        {
            return Err("persisted trade does not match symbol tick and lot sizes");
        }
        let lots = trade_size / rules.quantity_step_atoms;
        executed_lots = executed_lots.checked_add(lots).ok_or("execution quantity overflow")?;
        remaining = remaining.saturating_sub(margin_for(trade_price / rules.price_tick_atoms, lots));
    }
    if persisted_filled != executed_lots {
        return Err("persisted order fills and trades disagree");
    }
    Ok(remaining.max(0))
}
