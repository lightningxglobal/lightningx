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
    /// Why the OMS itself asked the engine to cancel this order (the engine
    /// cannot know); `None` = the user's cancel.
    pub(crate) cancel_reason: Option<OrderReason>,
    /// An interrupted trigger child restored as pending can still be retired
    /// by its owner's recovery cancel when the engine never received it.
    pub(crate) recovered_pending_trigger: bool,
    pub(crate) margin_mode: lightning_model::MarginKind,
    pub(crate) reduce_only: bool,
    /// Narrows the engine's coarse "not filled" reject code when the
    /// placement metadata is gone (see `engine_reject_reason`).
    pub(crate) time_in_force: TimeInForce,
    /// Carried on every ORDER_UPDATE the customer gets for this order.
    pub(crate) client_order_id: Option<lightning_model::ClientOrderId>,
}

/// Records an order in the cache, in one map update. A cancel reason noted
/// before the engine answered stays with the order, and so does a client
/// order id already recorded when `client_order_id` is `None`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn remember_runtime_order(
    reduce_only: bool,
    margin_mode: lightning_model::MarginKind,
    cache: &crate::runtime::OrderIndex<OrderRuntimeMeta>,
    order_id: u64,
    user_id: i64,
    freeze_price: f64,
    quantity: f64,
    side: Side,
    symbol: [u8; 16],
    initial_margin_atoms: i64,
    time_in_force: TimeInForce,
    client_order_id: Option<lightning_model::ClientOrderId>,
) {
    let fresh = |cancel_reason, client_order_id| OrderRuntimeMeta {
        user_id,
        freeze_price,
        quantity,
        filled: 0.0,
        last_maker_trade_seq: None,
        side,
        symbol,
        liq_price_ticks: 0,
        remaining_margin_atoms: initial_margin_atoms,
        cancel_reason,
        recovered_pending_trigger: false,
        margin_mode,
        reduce_only,
        time_in_force,
        client_order_id,
    };
    cache.upsert(order_id, |old| fresh(old.and_then(|m| m.cancel_reason),
        client_order_id.or_else(|| old.and_then(|m| m.client_order_id))));
}

/// Records why the OMS is about to send the engine a cancel for `order_id`
/// that is not the user's: the CANCELED update then closes the order with
/// this reason. Call it before the cancel goes out.
pub(crate) fn note_cancel_reason(
    cache: &crate::runtime::OrderIndex<OrderRuntimeMeta>,
    order_id: u64,
    reason: OrderReason,
) {
    if let Some(mut meta) = cache.get_mut(&order_id) {
        meta.cancel_reason = Some(reason);
    }
}

/// Caller freezes admission and owns the user's state lock. A reservation
/// can precede pending_meta registration, for example on REST or a trigger.
pub(crate) fn liquidation_orders_drained(
    user: i64,
    engine: &lightning_domain::risk::RiskEngine,
    pending: &crate::runtime::OrderIndex<lightning_transport::OrderMeta>,
    orders: &crate::runtime::OrderIndex<OrderRuntimeMeta>,
    cancel_sink: &crossbeam_queue::ArrayQueue<AeronCmd>,
    response_stream_id: i32,
    send_cancels: bool,
) -> bool {
    let mut all_terminal = !pending.has_user(user);
    let mut cancel = smallvec::SmallVec::<[lightning_transport::RoutedCancel; 64]>::new();
    for id in orders.ids(user) {
        let Some(order) = orders.get(&id) else { continue };
        if order.user_id != user { continue; }
        all_terminal = false;
        if send_cancels && order.liq_price_ticks == 0 && !pending.contains_key(&id) {
            cancel.push(lightning_transport::RoutedCancel {
                order_id: id,
                participant_id: user as u64,
                response_stream_id,
                instrument_id: lightning_transport::wire::instruments::id_of(&order.symbol),
            });
        }
    }
    for chunk in cancel.chunks(64) {
        for req in chunk {
            note_cancel_reason(orders, req.order_id, OrderReason::LiquidationCanceled);
        }
        if cancel_sink.push(AeronCmd::LiquidationCancel(smallvec::SmallVec::from_slice(chunk))).is_err() {
            break;
        }
    }
    all_terminal && engine.accounts.get(&user).is_some_and(|account| {
        !account.has_closes() && account.order_margin.load(Ordering::Relaxed) == 0
    })
}

pub(crate) fn remap_runtime_order_id(cache: &crate::runtime::OrderIndex<OrderRuntimeMeta>, from: u64, to: u64) {
    if from != to {
        if let Some((_, meta)) = cache.remove(&from) {
            cache.insert(to, meta);
        }
    }
}

pub(crate) fn runtime_user_id(cache: &crate::runtime::OrderIndex<OrderRuntimeMeta>, order_id: u64) -> i64 {
    cache.get(&order_id).map(|m| m.user_id).unwrap_or(0)
}

/// Lookup full meta (used by cancel/fill release paths in PR5b/d).
pub(crate) fn runtime_meta(
    cache: &crate::runtime::OrderIndex<OrderRuntimeMeta>,
    order_id: u64,
) -> Option<OrderRuntimeMeta> {
    cache.get(&order_id).map(|r| *r)
}

/// Update the filled accumulator after a partial-fill event so subsequent
/// cancel-release uses the right remaining quantity.
pub(crate) fn runtime_bump_filled(
    cache: &crate::runtime::OrderIndex<OrderRuntimeMeta>,
    order_id: u64,
    filled_qty: f64,
) {
    if let Some(mut meta) = cache.get_mut(&order_id) {
        meta.filled = filled_qty;
    }
}

pub(crate) fn runtime_consume_fill_margin(
    cache: &crate::runtime::OrderIndex<OrderRuntimeMeta>,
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

pub(crate) fn remove_runtime_order(
    cache: &crate::runtime::OrderIndex<OrderRuntimeMeta>,
    order_id: u64,
    client_id: u64,
) {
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
/// with its trades rows, e.g. after a PG-seeded engine reused trade ids,
/// or a value off the tick/lot grid) does not stop the boot, in either
/// mode: see [`margin_or_full`].
pub(crate) async fn preload_open_orders(
    conn: &mut sqlx::PgConnection,
    oms_shard: Option<(u16, u16)>,
    open_order_meta: &crate::runtime::OrderIndex<OrderRuntimeMeta>,
) -> anyhow::Result<()> {
    let owns_user = move |uid| {
        oms_shard.is_none_or(|(shard, count)| uid > 0 && uid % i64::from(count) == i64::from(shard))
    };
    // The margin price of a restored order is its stored price: a limit
    // order's limit, a capped market order's cap (migration 040 dropped
    // the separate freeze price).
    #[allow(clippy::type_complexity)]
    let rows: Vec<(
        i64,
        i64,
        String,
        i16,
        i16,
        i16,
        Option<f64>,
        f64,
        f64,
        Option<String>,
        i16,
        bool,
    )> = sqlx::query_as(
        "SELECT id, user_id, symbol, side, order_type, time_in_force,
                price_atoms::float8 / 1e8::float8 AS freeze_price,
                quantity_atoms::float8 / 1e8::float8 AS quantity,
                filled_atoms::float8 / 1e8::float8 AS filled,
                client_order_id, flags, status = 1 AND source = 3
                    AND EXISTS (SELECT 1 FROM orders p WHERE p.id = o.parent_order_id
                                AND p.status = 5 AND p.reason = 9)
                    AND NOT EXISTS (SELECT 1 FROM orders_active a WHERE a.user_id = o.user_id
                                    AND a.id = o.id AND a.trigger_match_seen)
                    AND NOT EXISTS (SELECT 1 FROM matching_events_readable m WHERE m.order_id = o.id)
         FROM orders_active_readable o WHERE status IN (1, 2, 3)",
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut executions = HashMap::<i64, Vec<(i64, i64)>>::new();
    // A single desk owns every user: shard 0 of 1.
    {
        let (shard, count) = oms_shard.unwrap_or((0, 1));
        let fills: Vec<(i64, i64, i64)> = sqlx::query_as(
            "WITH active AS (
                 SELECT id FROM orders_active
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
    for (
        id,
        user_id,
        symbol,
        side,
        order_type,
        time_in_force,
        freeze_price,
        quantity,
        filled,
        coid,
        raw_flags,
        recovered_pending_trigger,
    ) in rows
    {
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
        // An order in flight at the crash that can never rest (a market
        // order, with or without a price cap, or an IOC / FOK limit) holds
        // no margin after the restart: a PG-seeded engine boot closes it,
        // pending or open, with a CANCELED update.
        use lightning_model::{OrderType, TimeInForce as ModelTif};
        let flags = lightning_model::OrderFlags(u8::try_from(raw_flags)?);
        let margin_mode = flags.margin_mode().ok_or_else(|| anyhow::anyhow!("open order {id} missing valid margin mode"))?;
        let reduce_only = flags.reduce_only();
        let market = order_type == i16::from(OrderType::Market.code());
        let immediate = [ModelTif::IOC, ModelTif::FOK]
            .iter()
            .any(|tif| time_in_force == i16::from(tif.code()));
        let remaining_margin_atoms = if reduce_only || market || immediate || freeze_price.is_none() {
            executions.remove(&id);
            0
        } else {
            let restored = restored_order_margin(
                &symbol,
                freeze_price.unwrap_or(0.0),
                quantity,
                filled,
                executions.remove(&id).unwrap_or_default(),
            );
            margin_or_full(
                id,
                user_id,
                &symbol,
                freeze_price.unwrap_or(0.0),
                quantity,
                restored,
            )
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
                cancel_reason: None,
                recovered_pending_trigger,
                margin_mode,
                reduce_only,
                time_in_force: u8::try_from(time_in_force)
                    .ok()
                    .and_then(TimeInForce::from_code)
                    .unwrap_or(TimeInForce::GTC),
                // pg-writer stores only valid ids.
                client_order_id: coid
                    .as_deref()
                    .and_then(|c| lightning_model::ClientOrderId::parse(c).ok()),
            },
        );
    }
    Ok(())
}

/// Open orders restored with their full initial margin because their
/// remaining margin could not be derived (see [`margin_or_full`]).
pub(crate) static ORDERS_RESTORED_WITH_FULL_MARGIN: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// The margin a restored open order holds: `restored` when it could be
/// derived, otherwise (logged as an error and counted in
/// [`ORDERS_RESTORED_WITH_FULL_MARGIN`]) its full initial margin, which is
/// never below what it still holds: over-reserving only delays a transfer
/// until the order is cancelled or filled. Availability over refusal: the
/// known cause is best-effort trade id reuse by a PG-seeded engine.
fn margin_or_full(
    order_id: i64,
    user_id: i64,
    symbol: &str,
    freeze_price: f64,
    quantity: f64,
    restored: Result<i64, String>,
) -> i64 {
    match restored {
        Ok(margin) => margin,
        Err(error) => {
            let margin = full_order_margin(symbol, freeze_price, quantity);
            let count = ORDERS_RESTORED_WITH_FULL_MARGIN
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                + 1;
            tracing::error!(
                order_id, user_id, %error, restored_margin_atoms = margin, count,
                "open order restored with its full initial margin"
            );
            margin
        }
    }
}

/// Σ `remaining_margin_atoms` of the open orders in `cache`, per user: what
/// each trading account's order margin must be after the boot preload.
pub(crate) fn order_margin_by_user(cache: &crate::runtime::OrderIndex<OrderRuntimeMeta>) -> HashMap<i64, i64> {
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
    calc_initial_margin_atoms(
        calc_notional_atoms(ticks, lots, rules.notional_scale),
        rules.default_leverage,
    )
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
    let persisted_filled = if filled == 0.0 {
        0
    } else {
        rules.quantity_to_lots(filled)?
    };
    let margin_for = |ticks, lots| {
        calc_initial_margin_atoms(
            calc_notional_atoms(ticks, lots, rules.notional_scale),
            rules.default_leverage,
        )
    };
    // Only the executed size matters: what is left rests at the stored
    // price, and every later fill of a resting order is a maker fill at
    // that price. (A sell that took liquidity above its limit would
    // otherwise come back with less than its residual needs.)
    let mut executed_lots = 0_i64;
    for (trade_price, trade_size) in trades {
        if trade_price <= 0
            || trade_size <= 0
            || trade_price % rules.price_tick_atoms != 0
            || trade_size % rules.quantity_step_atoms != 0
        {
            return Err("persisted trade does not match symbol tick and lot sizes".into());
        }
        let lots = trade_size / rules.quantity_step_atoms;
        executed_lots = executed_lots
            .checked_add(lots)
            .ok_or("execution quantity overflow")?;
    }
    if persisted_filled != executed_lots {
        return Err(format!(
            "persisted order fills and trades disagree: order filled {persisted_filled} lots, trades {executed_lots} lots"
        ));
    }
    Ok(margin_for(price, (total - executed_lots).max(0)).max(0))
}

#[cfg(test)]
mod restore_tests {
    use super::restored_order_margin;
    use lightning_domain::risk::calc::{calc_initial_margin_atoms, calc_notional_atoms};
    use lightning_domain::symbol_rules::SymbolRules;

    fn margin(price: f64, quantity: f64) -> i64 {
        let rules = SymbolRules::for_symbol("BTC_USDT");
        calc_initial_margin_atoms(
            calc_notional_atoms(
                rules.price_to_ticks(price).unwrap(),
                rules.quantity_to_lots(quantity).unwrap(),
                rules.notional_scale,
            ),
            rules.default_leverage,
        )
    }

    fn trade(price: f64, quantity: f64) -> (i64, i64) {
        let rules = SymbolRules::for_symbol("BTC_USDT");
        (
            rules.price_to_ticks(price).unwrap() * rules.price_tick_atoms,
            rules.quantity_to_lots(quantity).unwrap() * rules.quantity_step_atoms,
        )
    }

    /// A sell limit at 10,000 that took 0.01 at 100,000 on arrival rests
    /// its other 0.01 at 10,000: that residual is what it still needs.
    #[test]
    fn sell_filled_above_its_limit_restores_the_residual_at_the_limit() {
        let restored = restored_order_margin(
            "BTC_USDT",
            10_000.0,
            0.02,
            0.01,
            vec![trade(100_000.0, 0.01)],
        )
        .unwrap();
        assert_eq!(restored, margin(10_000.0, 0.01));
        assert!(restored > 0);
    }

    /// A resting buy filled as maker at its limit: the residual at the limit.
    #[test]
    fn buy_maker_fill_at_the_limit_restores_the_residual() {
        let restored = restored_order_margin(
            "BTC_USDT",
            50_000.0,
            0.03,
            0.01,
            vec![trade(50_000.0, 0.01)],
        )
        .unwrap();
        assert_eq!(restored, margin(50_000.0, 0.02));
        let untouched = restored_order_margin("BTC_USDT", 50_000.0, 0.03, 0.0, vec![]).unwrap();
        assert_eq!(untouched, margin(50_000.0, 0.03));
    }

    #[test]
    fn fully_executed_order_restores_nothing() {
        for (side_price, trade_price) in [(10_000.0, 100_000.0), (50_000.0, 49_000.0)] {
            let restored = restored_order_margin(
                "BTC_USDT",
                side_price,
                0.02,
                0.02,
                vec![trade(trade_price, 0.02)],
            )
            .unwrap();
            assert_eq!(restored, 0, "limit {side_price}, filled at {trade_price}");
        }
    }

    /// Fills that disagree with the trades rows (a PG-seeded engine reused
    /// trade ids, so pg-writer kept the older row): the order is restored
    /// with its full initial margin and counted, never refused.
    #[test]
    fn disagreeing_fills_fall_back_to_the_full_margin_and_are_counted() {
        use super::{ORDERS_RESTORED_WITH_FULL_MARGIN, margin_or_full};
        use std::sync::atomic::Ordering;
        let disagree = restored_order_margin("BTC_USDT", 50_000.0, 0.02, 0.01, vec![]);
        assert!(disagree.is_err());
        let before = ORDERS_RESTORED_WITH_FULL_MARGIN.load(Ordering::Relaxed);
        assert_eq!(
            margin_or_full(1, 2, "BTC_USDT", 50_000.0, 0.02, disagree),
            margin(50_000.0, 0.02)
        );
        assert!(
            ORDERS_RESTORED_WITH_FULL_MARGIN.load(Ordering::Relaxed) > before,
            "counted"
        );
        assert_eq!(
            margin_or_full(1, 2, "BTC_USDT", 50_000.0, 0.02, Ok(7)),
            7,
            "a derived margin is kept"
        );
    }
}
