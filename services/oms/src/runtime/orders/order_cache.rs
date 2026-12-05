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
pub(crate) struct OrderRuntimeMeta {
    pub(crate) user_id: i64,
    pub(crate) freeze_price: f64,
    pub(crate) quantity: f64,
    pub(crate) filled: f64,
    pub(crate) last_maker_trade_seq: Option<u64>,
    pub(crate) side: Side,
    pub(crate) symbol: [u8; 16],
    /// Non-zero for forced-liquidation orders. Passed to RiskEngine::on_fill
    /// so the user is settled at this price; spread → insurance fund.
    pub(crate) liq_price_ticks: i64,
    /// Margin reserved by check_and_reserve_margin for this order (atoms).
    /// Decremented by fills so cancellation releases only the unconsumed part.
    pub(crate) remaining_margin_atoms: i64,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn remember_runtime_order(
    cache: &DashMap<u64, OrderRuntimeMeta>,
    order_id: u64,
    user_id: i64,
    freeze_price: f64,
    quantity: f64,
    side: Side,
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

pub(crate) fn remap_runtime_order_id(cache: &DashMap<u64, OrderRuntimeMeta>, from: u64, to: u64) {
    if from != to {
        if let Some((_, meta)) = cache.remove(&from) {
            cache.insert(to, meta);
        }
    }
}

pub(crate) fn runtime_user_id(cache: &DashMap<u64, OrderRuntimeMeta>, order_id: u64) -> i64 {
    cache.get(&order_id).map(|m| m.user_id).unwrap_or(0)
}

/// Lookup full meta (used by cancel/fill release paths in PR5b/d).
pub(crate) fn runtime_meta(cache: &DashMap<u64, OrderRuntimeMeta>, order_id: u64) -> Option<OrderRuntimeMeta> {
    cache.get(&order_id).map(|r| *r)
}

/// Update the filled accumulator after a partial-fill event so subsequent
/// cancel-release uses the right remaining quantity.
pub(crate) fn runtime_bump_filled(cache: &DashMap<u64, OrderRuntimeMeta>, order_id: u64, filled_qty: f64) {
    if let Some(mut meta) = cache.get_mut(&order_id) {
        meta.filled = filled_qty;
    }
}

pub(crate) fn runtime_consume_fill_margin(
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

pub(crate) fn remove_runtime_order(cache: &DashMap<u64, OrderRuntimeMeta>, order_id: u64, client_id: u64) {
    cache.remove(&order_id);
    if order_id != client_id {
        cache.remove(&client_id);
    }
}

/// Preload all open orders into the runtime meta cache so cancel/fill
/// paths can resolve user_id + freeze_price + qty + side without a PG
/// hit. Surviving restart-time orders may briefly have stale `filled`
/// until the next event for them lands.
///
/// An order whose remaining margin cannot be derived (its fills disagree
/// with its trades rows, or a value off the tick/lot grid) refuses the
/// boot when `refuse_inconsistent` (split mode). Otherwise (single desk)
/// it is logged and restored with its full initial margin, which is never
/// below what it still holds: over-reserving only delays a transfer until
/// the order is cancelled or filled.
pub(crate) async fn preload_open_orders(
    conn: &mut sqlx::PgConnection,
    oms_shard: Option<(u16, u16)>,
    refuse_inconsistent: bool,
    open_order_meta: &DashMap<u64, OrderRuntimeMeta>,
) -> anyhow::Result<()> {
    let owns_user = move |uid| oms_shard.is_none_or(|(shard, count)| {
        uid > 0 && uid % i64::from(count) == i64::from(shard)
    });
    // The margin price of a restored order is its stored price: a limit
    // order's limit, a capped market order's cap (migration 040 dropped
    // the separate freeze price).
    let rows: Vec<(i64, i64, String, i16, Option<f64>, f64, f64)> = sqlx::query_as(
        "SELECT id, user_id, symbol, side,
                price_atoms::float8 / 1e8::float8 AS freeze_price,
                quantity_atoms::float8 / 1e8::float8 AS quantity,
                filled_atoms::float8 / 1e8::float8 AS filled
         FROM orders WHERE status IN (1, 2, 3)",
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut executions = HashMap::<i64, Vec<(i64, i64)>>::new();
    // A single desk owns every user: shard 0 of 1.
    {
        let (shard, count) = oms_shard.unwrap_or((0, 1));
        let fills: Vec<(i64, i64, i64)> = sqlx::query_as(
            "WITH active AS (
                 SELECT id FROM orders
                 WHERE status IN (1, 2, 3) AND mod(user_id, $1::bigint) = $2
             )
             SELECT a.id, t.price_atoms, t.quantity_atoms FROM active a
             JOIN trades t ON t.buy_order_id = a.id
             UNION ALL
             SELECT a.id, t.price_atoms, t.quantity_atoms FROM active a
             JOIN trades t ON t.sell_order_id = a.id",
        )
        .bind(i64::from(count))
        .bind(i64::from(shard))
        .fetch_all(&mut *conn)
        .await?;
        for (order, price, size) in fills {
            executions.entry(order).or_default().push((price, size));
        }
    }
    for (id, user_id, symbol, side, freeze_price, quantity, filled) in rows {
        if !owns_user(user_id) {
            continue;
        }
        // Refuse the boot, in both modes: the order's margin cannot be
        // derived, and if an engine still holds it its fills could not be
        // settled.
        if lightning_domain::symbol_rules::SymbolRules::try_for_symbol(&symbol).is_none() {
            anyhow::bail!(
                "open order {id} of user {user_id}: symbol {symbol:?} is not listed; \
                 list it or close the order before starting the OMS"
            );
        }
        let mut sym_bytes = [0u8; 16];
        let sb = symbol.as_bytes();
        let n = sb.len().min(16);
        sym_bytes[..n].copy_from_slice(&sb[..n]);
        let Some(side) = u8::try_from(side).ok().and_then(Side::from_code) else {
            anyhow::bail!("open order {id} of user {user_id}: unknown side code {side}");
        };
        let remaining_margin_atoms = match restored_order_margin(
            &symbol,
            freeze_price.unwrap_or(0.0),
            quantity,
            filled,
            executions.remove(&id).unwrap_or_default(),
        ) {
            Ok(margin) => margin,
            Err(error) if refuse_inconsistent => anyhow::bail!("restore order {id}: {error}"),
            Err(error) => {
                let margin = full_order_margin(&symbol, freeze_price.unwrap_or(0.0), quantity);
                tracing::error!(
                    order_id = id, user_id, %error, restored_margin_atoms = margin,
                    "open order restored with its full initial margin"
                );
                margin
            }
        };
        open_order_meta.insert(
            id as u64,
            OrderRuntimeMeta {
                user_id,
                freeze_price: freeze_price.unwrap_or(0.0),
                quantity,
                filled,
                last_maker_trade_seq: None,
                side,
                symbol: sym_bytes,
                liq_price_ticks: 0,
                remaining_margin_atoms,
            },
        );
    }
    Ok(())
}

/// Σ `remaining_margin_atoms` of the open orders in `cache`, per user: what
/// each trading account's order margin must be after the boot preload.
pub(crate) fn order_margin_by_user(cache: &DashMap<u64, OrderRuntimeMeta>) -> HashMap<i64, i64> {
    let mut by_user = HashMap::new();
    for meta in cache.iter() {
        *by_user.entry(meta.user_id).or_insert(0) += meta.remaining_margin_atoms;
    }
    by_user
}

/// Initial margin of the whole order at its freeze price, rounded onto the
/// symbol's grid.
fn full_order_margin(symbol: &str, freeze_price: f64, quantity: f64) -> i64 {
    use lightning_domain::risk::calc::{calc_initial_margin_atoms, calc_notional_atoms};
    // Listed: preload_open_orders refused any other symbol first.
    let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(symbol);
    let ticks = (freeze_price / rules.price_tick).round() as i64;
    let lots = (quantity / rules.quantity_step).round() as i64;
    calc_initial_margin_atoms(calc_notional_atoms(ticks, lots, rules.notional_scale), rules.default_leverage)
        .max(0)
}

pub(crate) fn restored_order_margin(
    symbol: &str,
    freeze_price: f64,
    quantity: f64,
    filled: f64,
    trades: Vec<(i64, i64)>,
) -> Result<i64, String> {
    use lightning_domain::risk::calc::{calc_initial_margin_atoms, calc_notional_atoms};
    use lightning_domain::symbol_rules::SymbolRules;
    // Listed: preload_open_orders refused any other symbol first.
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
            return Err("persisted trade does not match symbol tick and lot sizes".into());
        }
        let lots = trade_size / rules.quantity_step_atoms;
        executed_lots = executed_lots.checked_add(lots).ok_or("execution quantity overflow")?;
        remaining = remaining.saturating_sub(margin_for(trade_price / rules.price_tick_atoms, lots));
    }
    if persisted_filled != executed_lots {
        return Err(format!(
            "persisted order fills and trades disagree: order filled {persisted_filled} lots, trades {executed_lots} lots"
        ));
    }
    Ok(remaining.max(0))
}
