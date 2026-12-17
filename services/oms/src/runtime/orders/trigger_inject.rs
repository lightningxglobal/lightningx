use super::*;
use lightning_model::{
    OrderFlags, OrderReason, OrderSource, OrderTerms, OrderType, TriggerDirection,
};

// A trigger (stop / take-profit) is an `orders` row with status
// `untriggered` (7) until it fires, is canceled, or is refused (design D8).
// The SQL below is the only writer of trigger rows: no persist frame ever carries a trigger id (the id never reaches the
// engine, `pending_meta` or the runtime meta), so pg-writer never touches
// these rows. Every UPDATE is guarded by `status = 7`, so a trigger row
// only ever moves untriggered → canceled / rejected, once. The child order
// is a normal order: inserted `pending` here, then written by pg-writer.

/// The child order a fired trigger becomes, as its `orders` row stores it.
#[derive(Debug, Clone)]
pub(crate) struct ChildOrderRow {
    pub(crate) id: i64,
    pub(crate) user_id: i64,
    pub(crate) symbol: String,
    pub(crate) side: Side,
    pub(crate) terms: OrderTerms,
    /// The limit, or a market trigger's protective cap.
    pub(crate) price_atoms: i64,
    pub(crate) quantity_atoms: i64,
}

/// Firings refused because the child's id already had a row (counted;
/// the trigger stays untriggered and fires again with a fresh id).
pub(crate) static TRIGGER_CHILD_ID_COLLISIONS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// SQL that closes an untriggered row: it leaves the active tier and lands in
/// the recent tier as `status` / `reason` (placeholders or literals), with
/// `filter` choosing the row. One statement; the row count is 1 when this
/// call closed it.
fn close_untriggered_sql(status: &str, reason: &str, filter: &str) -> String {
    format!(
        "WITH g AS (
             DELETE FROM orders_active WHERE status = 7 AND {filter}
             RETURNING id, user_id, trading_account_no, side, order_type, time_in_force, flags,
                       source, price_atoms, quantity_atoms, filled_atoms, trigger_price_atoms,
                       trigger_direction, parent_order_id, client_order_id, created_at,
                       instrument_id
         )
         INSERT INTO orders_recent (id, user_id, trading_account_no, side, order_type,
                time_in_force, flags, source, price_atoms, quantity_atoms, filled_atoms,
                trigger_price_atoms, trigger_direction, parent_order_id, status, reason,
                client_order_id, created_at, updated_at, instrument_id, closed_at)
         SELECT id, user_id, trading_account_no, side, order_type, time_in_force, flags, source,
                price_atoms, quantity_atoms, filled_atoms, trigger_price_atoms,
                trigger_direction, parent_order_id, {status}, {reason}, client_order_id,
                created_at, NOW(), instrument_id, NOW()
           FROM g"
    )
}

/// Fire trigger `trigger_id`: in one transaction close it (`canceled`,
/// reason `triggered`) and insert its child (`pending`, `parent_order_id`
/// = the trigger). `Ok(false)` when the row is no longer untriggered (a
/// user cancel or another firing won): nothing is written. An error
/// (including a child id that already has a row, counted in
/// [`TRIGGER_CHILD_ID_COLLISIONS`]) also writes nothing: the trigger stays
/// untriggered.
pub(crate) async fn fire_trigger_row(
    pool: &sqlx::PgPool,
    trigger_id: i64,
    child: &ChildOrderRow,
) -> sqlx::Result<bool> {
    let mut tx = pool.begin().await?;
    let closed = sqlx::query(&close_untriggered_sql("5", "9", "id = $1"))
    .bind(trigger_id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if closed != 1 {
        tx.rollback().await?;
        return Ok(false);
    }
    let inserted = sqlx::query(
        "INSERT INTO orders_active (id, user_id, instrument_id, side, order_type, time_in_force, flags,
                                    source, price_atoms, quantity_atoms, filled_atoms,
                                    parent_order_id, status)
         VALUES ($1, $2, instrument_id_of($3), $4, $5, $6, $7, $8, $9, $10, 0, $11, 1)
         ON CONFLICT DO NOTHING",
    )
    .bind(child.id)
    .bind(child.user_id)
    .bind(&child.symbol)
    .bind(i16::from(child.side.code()))
    .bind(i16::from(child.terms.order_type.code()))
    .bind(i16::from(child.terms.time_in_force.code()))
    .bind(i16::from(child.terms.flags.0))
    .bind(i16::from(child.terms.source.code()))
    .bind(child.price_atoms)
    .bind(child.quantity_atoms)
    .bind(trigger_id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if inserted != 1 {
        // Never send a second order under an id that already has a row.
        tx.rollback().await?;
        TRIGGER_CHILD_ID_COLLISIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return Err(sqlx::Error::Protocol(format!(
            "trigger {trigger_id}: child order id {} already has a row",
            child.id
        )));
    }
    tx.commit().await?;
    Ok(true)
}

/// Close an untriggered row that cannot fire: `rejected` with `reason`
/// (`InvalidSymbol`, `NoMarkPrice`, `InsufficientMargin`). No-op on a row
/// that is no longer untriggered.
pub(crate) async fn refuse_trigger(
    pool: &sqlx::PgPool,
    trigger_id: i64,
    reason: OrderReason,
) -> sqlx::Result<()> {
    debug_assert_eq!(reason.status(), lightning_model::OrderStatus::Rejected);
    sqlx::query(&close_untriggered_sql("6", "$2::smallint", "id = $1"))
    .bind(trigger_id)
    .bind(i16::from(reason.code()))
    .execute(pool)
    .await?;
    Ok(())
}

/// User cancel: `canceled` / `user_canceled` if the row is still
/// untriggered and the user's. `false` when it already fired or ended, or
/// is not the user's.
pub(crate) async fn cancel_trigger(
    pool: &sqlx::PgPool,
    user_id: i64,
    trigger_id: i64,
) -> sqlx::Result<bool> {
    let done = sqlx::query(&close_untriggered_sql("5", "1", "id = $1 AND user_id = $2"))
    .bind(trigger_id)
    .bind(user_id)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(done == 1)
}

/// Close a trigger whose firing was refused (nothing was sent).
async fn close_unsent(pool: &sqlx::PgPool, trigger_id: i64, reason: OrderReason) {
    if let Err(e) = refuse_trigger(pool, trigger_id, reason).await {
        tracing::error!(
            "trigger {trigger_id}: closing it as {} failed: {e}",
            reason.name()
        );
    }
}

/// Every untriggered row of the users `oms_shard` (shard, shard count)
/// owns whose symbol this build lists, for the firing books: (symbol,
/// direction, trigger). `None` (single desk) owns every user. Rows in an
/// unlisted symbol stay untriggered and are skipped (their ticks cannot be
/// derived). Another shard's rows are never loaded: a shard that does not
/// hold the user's account must not fire (and so close) their trigger.
pub(crate) async fn load_untriggered(
    pool: &sqlx::PgPool,
    oms_shard: Option<(u16, u16)>,
) -> sqlx::Result<
    Vec<(
        String,
        TriggerDirection,
        crate::risk::trigger::PendingTrigger,
    )>,
> {
    // Same ownership formula as preload_open_orders: shard 0 of 1 owns all.
    let (shard, count) = oms_shard.unwrap_or((0, 1));
    let rows: Vec<(
        i64,
        i64,
        String,
        i16,
        i16,
        Option<i64>,
        i64,
        Option<i64>,
        Option<i16>,
        i16,
    )> = sqlx::query_as(
        "SELECT id, user_id, symbol, side, order_type, price_atoms, quantity_atoms,
                trigger_price_atoms, trigger_direction, flags
           FROM orders_active_readable WHERE status = 7 AND mod(user_id, $1::bigint) = $2",
    )
    .bind(i64::from(count))
    .bind(i64::from(shard))
    .fetch_all(pool)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for (id, user_id, symbol, side, order_type, price, qty, trigger, direction, flags) in rows {
        let Some(rules) = lightning_domain::symbol_rules::SymbolRules::try_for_symbol(&symbol)
        else {
            lightning_domain::symbol_rules::log_skipped_unlisted_symbol("trigger hydrate", &symbol);
            continue;
        };
        let side = u8::try_from(side).ok().and_then(Side::from_code);
        let direction = direction
            .and_then(|d| u8::try_from(d).ok())
            .and_then(TriggerDirection::from_code);
        let (Some(side), Some(direction), Some(trigger)) = (side, direction, trigger) else {
            tracing::error!(
                "untriggered order {id}: no side, trigger direction or trigger price — skipped"
            );
            continue;
        };
        out.push((
            symbol,
            direction,
            crate::risk::trigger::PendingTrigger {
                margin_mode: u8::try_from(flags).ok().and_then(|raw| lightning_model::OrderFlags(raw).margin_mode())
                    .ok_or_else(|| sqlx::Error::Protocol(format!("trigger {id} missing valid margin mode")))?,
                id,
                user_id,
                side,
                is_market: order_type == i16::from(OrderType::Market.code()),
                trigger_price_ticks: trigger / rules.price_tick_atoms,
                price_ticks: price.map(|p| p / rules.price_tick_atoms),
                qty_lots: qty / rules.quantity_step_atoms,
            },
        ));
    }
    Ok(out)
}

/// The child of a fired trigger that was inserted but never answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InterruptedChild {
    pub(crate) trigger_id: i64,
    pub(crate) order_id: i64,
    pub(crate) user_id: i64,
}

/// Restart recovery: children (`source = trigger`, still `pending`) of
/// fired triggers (`canceled` / `triggered`) with neither a seen marker nor a `matching_events` row
/// — the OMS died between the firing commit and the engine's answer. The
/// close and the child insert commit together, so a fired trigger without
/// a child row cannot exist. An absent event does not prove the engine
/// never saw the child (`matching_events` can lose rows), so recovery
/// never re-sends one (a second execution moves money twice) and never
/// closes one: it is left pending with the margin the boot preload
/// restored. If it rests in the engine its fills settle normally; if the
/// engine never got it, it stays pending until the user cancels it.
/// Recovery only counts them ([`INTERRUPTED_TRIGGER_CHILDREN`]) and logs.
pub(crate) async fn interrupted_children(
    pool: &sqlx::PgPool,
) -> sqlx::Result<Vec<InterruptedChild>> {
    let rows: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT c.parent_order_id, c.id, c.user_id
           FROM orders c
           JOIN orders p ON p.id = c.parent_order_id
          WHERE c.source = 3 AND c.status = 1
            AND p.status = 5 AND p.reason = 9
            AND NOT EXISTS (SELECT 1 FROM orders_active a WHERE a.user_id = c.user_id
                            AND a.id = c.id AND a.trigger_match_seen)
            AND NOT EXISTS (SELECT 1 FROM matching_events m WHERE m.order_id = c.id)
          ORDER BY c.id",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(trigger_id, order_id, user_id)| InterruptedChild {
            trigger_id,
            order_id,
            user_id,
        })
        .collect())
}

/// Interrupted trigger children found at boot (counted, never acted on).
pub(crate) static INTERRUPTED_TRIGGER_CHILDREN: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Boot recovery of interrupted trigger children: counts the ones of the
/// users `owns_user` accepts ([`INTERRUPTED_TRIGGER_CHILDREN`]) and logs
/// them. Touches neither PG nor margin and sends nothing: see
/// [`interrupted_children`]. Returns how many it counted.
pub(crate) async fn note_interrupted_children(
    pool: &sqlx::PgPool,
    owns_user: impl Fn(i64) -> bool,
) -> usize {
    let found = interrupted_children(pool).await.unwrap_or_else(|e| {
        tracing::error!("trigger recovery query failed: {e}");
        Vec::new()
    });
    let mine: Vec<i64> = found
        .iter()
        .filter(|c| owns_user(c.user_id))
        .map(|c| c.order_id)
        .collect();
    INTERRUPTED_TRIGGER_CHILDREN.fetch_add(mine.len() as u64, std::sync::atomic::Ordering::Relaxed);
    if !mine.is_empty() {
        tracing::warn!(
            count = mine.len(),
            order_ids = ?mine,
            "interrupted trigger children left pending (never re-sent; the user cancels)"
        );
    }
    mine.len()
}

/// S5.3/S5.4 — convert one fired trigger into a real order.
/// `fire_trigger_row` is the exactly-once anchor: only its winner
/// proceeds. Margin is reserved BEFORE it; a reserve failure rejects the
/// trigger with a reason instead of injecting a doomed order (S5.4).
///
/// Returns true when the firing transaction failed: the row is still
/// untriggered in PG, and the caller puts the trigger back in its book.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn inject_trigger_order(
    mode: lightning_model::MarginKind,
    catalog: &crate::catalog::View,
    tiers: &crate::catalog::LeverageLimits,
    pool: &std::sync::Arc<sqlx::PgPool>,
    engine: &std::sync::Arc<lightning_domain::risk::RiskEngine>,
    cmd_tx: &Option<std::sync::Arc<crate::runtime::PriorityOrders>>,
    pending_meta: &std::sync::Arc<crate::runtime::OrderIndex<lightning_transport::OrderMeta>>,
    runtime_meta_cache: &crate::runtime::OrderIndex<OrderRuntimeMeta>,
    response_stream_id: i32,
    trigger_id: i64,
    order_id: i64,
    user_id: i64,
    symbol: &str,
    side: Side,
    is_market: bool,
    price_ticks: Option<i64>,
    qty_lots: i64,
) -> bool {
    use lightning_transport::wire::sbe::NewOrderRequest as SbeNewOrder;
    use lightning_transport::OrderMeta;
    // The book may have been halted or its limits changed since placement.
    if let Err(reason) = catalog.check(symbol, price_ticks, qty_lots, false) {
        close_unsent(pool, trigger_id, reason).await;
        return false;
    }
    // The child order's created_at: when the OMS fired the trigger.
    let fired_ms = crate::runtime::now_ms();
    // Recovered rows can be in a symbol this build does not list: such a
    // trigger can never fire; close it with a reason, as the no-mark branch
    // below does (nothing is reserved for a trigger before this point).
    let Some(rules) = lightning_domain::symbol_rules::SymbolRules::try_for_symbol(symbol) else {
        lightning_domain::symbol_rules::log_skipped_unlisted_symbol("trigger injection", symbol);
        close_unsent(pool, trigger_id, OrderReason::InvalidSymbol).await;
        return false;
    };
    let sym16 = lightning_transport::wire::persist_event::pack_str(symbol);
    let mark = engine.mark_price_ticks(lightning_transport::wire::instruments::id_of(&sym16)).unwrap_or(0);
    // Market triggers convert to an aggressive IOC limit 5% through the
    // mark (same shape as liquidation orders — fills at market, the cap
    // only guards against an empty far side).
    let exec_ticks = match (is_market, price_ticks) {
        (false, Some(p)) => p,
        _ => {
            if mark <= 0 {
                tracing::warn!("trigger {trigger_id}: no mark for market conversion — rejected");
                close_unsent(pool, trigger_id, OrderReason::NoMarkPrice).await;
                return false;
            }
            match side {
                Side::Buy => mark + mark / 20,
                Side::Sell => mark - mark / 20,
            }
        }
    };
    if exec_ticks <= 0 {
        return false;
    }

    // S5.4: same margin gate as direct order entry. Lazy-create the risk
    // account (at zero) when this user has never been seen by the margin
    // engine in this process lifetime (e.g. registered while a previous
    // desk incarnation was running).
    // The sell IOC's 95% floor protects execution. Using it as the
    // exposure price would understate both the tier and the reservation.
    let margin_ticks = if is_market { mark.max(exec_ticks) } else { exec_ticks };
    let margin = crate::risk::trigger::firing_margin_atoms(
        margin_ticks,
        qty_lots,
        rules.notional_scale,
        rules.default_leverage,
    );
    if margin <= 0 {
        close_unsent(pool, trigger_id, OrderReason::BelowMinNotional).await;
        return false;
    }
    let notional = lightning_domain::risk::calc::calc_notional_atoms(margin_ticks, qty_lots, rules.notional_scale);
    if let Err(reason) = tiers.check(engine, user_id, lightning_transport::wire::instruments::id_of(&sym16), notional, rules) {
        close_unsent(pool, trigger_id, reason).await;
        return false;
    }
    engine.ensure_account(user_id);
    match engine.reserve_order_for(user_id, margin, rules.default_leverage, Some((lightning_transport::wire::instruments::id_of(&sym16), mode, side))) {
        Ok(_) => {}
        Err(OrderReason::AccountRestricted) => return true,
        Err(reason) => {
            tracing::warn!(trigger_id, user_id, margin, ?reason, "trigger margin reservation rejected");
            close_unsent(pool, trigger_id, reason).await;
            return false;
        }
    }
    let Some(slot) = cmd_tx.as_deref().and_then(crate::runtime::PriorityOrders::try_reserve) else {
        engine.release_order_margin(user_id, margin);
        return true;
    };

    let price_f = exec_ticks as f64 * rules.price_tick;
    let freeze_price = rules.ticks_to_price(margin_ticks);
    let qty_f = rules.lots_to_quantity(qty_lots);
    // The child of trigger `trigger_id`: pending until the engine answers.
    let (order_type, tif) = if is_market {
        (OrderType::Market, TimeInForce::IOC)
    } else {
        (OrderType::Limit, TimeInForce::GTC)
    };
    let terms = OrderTerms {
        order_type,
        time_in_force: tif,
        flags: OrderFlags::default().with_margin_mode(mode),
        source: OrderSource::Trigger,
    };
    // Exactly-once anchor and the durable child row BEFORE the publish.
    let child = ChildOrderRow {
        id: order_id,
        user_id,
        symbol: symbol.to_string(),
        side,
        terms,
        price_atoms: exec_ticks * rules.price_tick_atoms,
        quantity_atoms: qty_lots * rules.quantity_step_atoms,
    };
    match fire_trigger_row(pool.as_ref(), trigger_id, &child).await {
        Ok(true) => {}
        Ok(false) => {
            // Lost the race to a user cancel — give the margin back.
            engine.release_order_margin(user_id, margin);
            return false;
        }
        Err(e) => {
            // The row stays untriggered in PG: back to the book.
            tracing::error!("trigger {trigger_id}: firing transaction failed: {e}");
            engine.release_order_margin(user_id, margin);
            return true;
        }
    }

    pending_meta.insert(
        order_id as u64,
        OrderMeta {
            user_id,
            symbol: sym16,
            side,
            terms,
            created_at_ms: fired_ms,
            parent_order_id: Some(trigger_id as u64),
            // The limit, or a market trigger's cap.
            price: Some(price_f),
            qty: qty_f,
            // A system order carries no client order id; `parent_order_id`
            // links it to its trigger.
            client_order_id: None,
            freeze_price,
            initial_margin_atoms: margin,
            first_reply_slot: None,
            liq_price_ticks: 0,
        },
    );
    // Runtime meta BEFORE the publish: the engine emits the TRADE frame
    // before the ACCEPTED update, so the trade consumer resolves
    // taker_uid through this cache — without this entry an injected
    // order's first fill settles with uid 0 and the trades row is
    // silently dropped (caught live by the S5 drill).
    remember_runtime_order(false,
        mode,
        runtime_meta_cache,
        order_id as u64,
        user_id,
        freeze_price,
        qty_f,
        side,
        sym16,
        margin,
        tif,
        None, // system order: no client order id
    );
    let req = SbeNewOrder {
        client_order_id: order_id as u64,
        participant_id: user_id as u64,
        price_ticks: exec_ticks,
        quantity_lots: qty_lots,
        side: lightning_transport::side_to_wire(side),
        time_in_force: lightning_transport::tif_to_wire(tif),
        response_stream_id,
        reduce_only: 0,
        _pad: [0; 9],
        symbol: sym16,
    };
    slot.commit(req);
    tracing::info!(
        "trigger {trigger_id} FIRED → order {order_id} ({symbol} {} {} @ {exec_ticks})",
        side.name(),
        qty_lots
    );
    false
}

/// The triggers of `book` due at `mark`, if the persist queue admits new
/// orders (D12). Otherwise none fire: they stay in the book, get no id and
/// reserve nothing, and fire on a later tick. The queue is checked only
/// when something is due, so an idle book adds no refusals.
pub(crate) fn due_if_admitted(
    book: &mut crate::risk::trigger::TriggerBook,
    mark: i64,
    persist: Option<
        &crossbeam_queue::ArrayQueue<lightning_transport::wire::persist_event::PersistFrame>,
    >,
) -> Vec<(TriggerDirection, crate::risk::trigger::PendingTrigger)> {
    if !book.has_due(mark) || !persist_admits(persist) {
        return Vec::new();
    }
    book.due(mark)
}

#[cfg(test)]
mod due_tests {
    use super::*;
    use crate::risk::trigger::{PendingTrigger, TriggerBook};
    use lightning_transport::wire::persist_event::PersistFrame;

    #[test]
    fn due_triggers_wait_in_the_book_while_the_persist_queue_is_near_full() {
        let mut book = TriggerBook::default();
        book.insert(
            TriggerDirection::Rising,
            PendingTrigger {
                margin_mode: lightning_model::MarginKind::Cross,
                id: 1,
                user_id: 7,
                side: Side::Buy,
                is_market: true,
                trigger_price_ticks: 100,
                price_ticks: None,
                qty_lots: 1,
            },
        );
        let queue = crossbeam_queue::ArrayQueue::new(64);
        for _ in 0..queue.capacity() - admission_headroom(queue.capacity()) {
            assert!(queue.push(PersistFrame::zero()).is_ok());
        }
        assert!(
            due_if_admitted(&mut book, 90, Some(&queue)).is_empty(),
            "nothing due"
        );
        assert!(due_if_admitted(&mut book, 150, Some(&queue)).is_empty());
        assert_eq!(book.len(), 1, "the due trigger stays in the book");

        queue.pop();
        let fired = due_if_admitted(&mut book, 150, Some(&queue));
        assert_eq!(fired.iter().map(|(_, t)| t.id).collect::<Vec<_>>(), vec![1]);
        assert!(book.is_empty());
    }
}

/// PostgreSQL tests (skip without PG at DATABASE_URL).
#[cfg(test)]
mod pg_tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    const ONE_USDT: i64 = 100_000_000;
    /// 50,000 × 0.01 at 10× leverage.
    const BUY_MARGIN: i64 = 50 * ONE_USDT;

    async fn try_pg() -> Option<sqlx::PgPool> {
        let url = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
        let pg = lightning_infra::db::create_pool_sized(&url, 4).await.ok()?;
        lightning_infra::db::run_migrations(&pg).await.ok()?;
        Some(pg)
    }

    fn nanos() -> u128 {
        static CALLS: AtomicU64 = AtomicU64::new(0);
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            + u128::from(CALLS.fetch_add(1, Ordering::Relaxed))
    }

    /// Ids far above the live sequence, distinct per call.
    fn test_id() -> i64 {
        9_100_000_000_000_000 + (nanos() % 100_000_000_000_000) as i64
    }

    async fn user(pg: &sqlx::PgPool) -> i64 {
        sqlx::query_scalar("INSERT INTO users (email, password_hash) VALUES ($1, 'x') RETURNING id")
            .bind(format!("oms_trigger_{}@lightning.test", nanos()))
            .fetch_one(pg)
            .await
            .unwrap()
    }

    async fn cleanup(pg: &sqlx::PgPool, user: i64) {
        for sql in [
            "DELETE FROM orders WHERE user_id = $1",
            "DELETE FROM users WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(user).execute(pg).await;
        }
    }

    fn btc() -> lightning_domain::symbol_rules::SymbolRules {
        lightning_domain::symbol_rules::SymbolRules::for_symbol("BTC_USDT")
    }

    /// An untriggered BTC_USDT trigger as the REST entry stores it: a buy of
    /// 0.01, limit 50,000 (or market without a price), rising at 51,000.
    async fn insert_trigger(pg: &sqlx::PgPool, id: i64, user: i64, symbol: &str, market: bool) {
        let (order_type, tif, price) = if market {
            (2i16, 2i16, None)
        } else {
            (1, 1, Some(50_000 * ONE_USDT))
        };
        sqlx::query(
            "INSERT INTO orders (id, user_id, instrument_id, side, order_type, time_in_force, source,
                                 price_atoms, quantity_atoms, trigger_price_atoms, trigger_direction, status, flags)
             VALUES ($1, $2, instrument_id_of($3), 1, $4, $5, 1, $6, $7, $8, 1, 7, 2)",
        )
        .bind(id)
        .bind(user)
        .bind(symbol)
        .bind(order_type)
        .bind(tif)
        .bind(price)
        .bind(ONE_USDT / 100)
        .bind(51_000 * ONE_USDT)
        .execute(pg)
        .await
        .unwrap();
    }

    fn child(id: i64, user: i64) -> ChildOrderRow {
        ChildOrderRow {
            id,
            user_id: user,
            symbol: "BTC_USDT".into(),
            side: Side::Buy,
            terms: OrderTerms {
                order_type: OrderType::Limit,
                time_in_force: TimeInForce::GTC,
                flags: OrderFlags::default().with_margin_mode(lightning_model::MarginKind::Cross),
                source: OrderSource::Trigger,
            },
            price_atoms: 50_000 * ONE_USDT,
            quantity_atoms: ONE_USDT / 100,
        }
    }

    async fn status_reason(pg: &sqlx::PgPool, id: i64) -> Option<(i16, Option<i16>)> {
        sqlx::query_as("SELECT status, reason FROM orders WHERE id = $1")
            .bind(id)
            .fetch_optional(pg)
            .await
            .unwrap()
    }

    /// Two firings of one trigger race: exactly one wins; the trigger ends
    /// canceled/triggered and has exactly one child (pending, source
    /// trigger, parent = the trigger).
    #[tokio::test]
    async fn fire_closes_parent_and_inserts_child_once() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let user = user(&pg).await;
        let (trigger, a, b) = (test_id(), test_id(), test_id());
        insert_trigger(&pg, trigger, user, "BTC_USDT", false).await;

        let (child_a, child_b) = (child(a, user), child(b, user));
        let (first, second) = tokio::join!(
            fire_trigger_row(&pg, trigger, &child_a),
            fire_trigger_row(&pg, trigger, &child_b),
        );
        let (first, second) = (first.unwrap(), second.unwrap());
        let parent = status_reason(&pg, trigger).await;
        let children: Vec<(i64, i16, i16, Option<i64>, i16, Option<i64>)> = sqlx::query_as(
            "SELECT id, status, source, parent_order_id, time_in_force, price_atoms
               FROM orders WHERE parent_order_id = $1",
        )
        .bind(trigger)
        .fetch_all(&pg)
        .await
        .unwrap();
        cleanup(&pg, user).await;

        assert!(first ^ second, "exactly one firing wins: {first} {second}");
        assert_eq!(
            parent,
            Some((5, Some(9))),
            "trigger ends canceled / triggered"
        );
        let winner = if first { a } else { b };
        assert_eq!(
            children,
            vec![(winner, 1, 3, Some(trigger), 1, Some(50_000 * ONE_USDT))]
        );
    }

    /// A user cancel that lands first wins: the firing writes nothing.
    #[tokio::test]
    async fn fire_loses_to_user_cancel() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let user = user(&pg).await;
        let (trigger, order) = (test_id(), test_id());
        insert_trigger(&pg, trigger, user, "BTC_USDT", false).await;

        let other_user_cancel = cancel_trigger(&pg, user + 1, trigger).await.unwrap();
        let cancelled = cancel_trigger(&pg, user, trigger).await.unwrap();
        let fired = fire_trigger_row(&pg, trigger, &child(order, user))
            .await
            .unwrap();
        let cancel_again = cancel_trigger(&pg, user, trigger).await.unwrap();
        let parent = status_reason(&pg, trigger).await;
        let child_row = status_reason(&pg, order).await;
        cleanup(&pg, user).await;

        assert!(!other_user_cancel, "another user's cancel touches nothing");
        assert!(cancelled);
        assert!(!fired, "a canceled trigger never fires");
        assert!(!cancel_again, "a closed trigger is not canceled twice");
        assert_eq!(parent, Some((5, Some(1))), "canceled / user_canceled");
        assert_eq!(child_row, None, "no child row");
    }

    /// A child id that already has a row never yields a second order under
    /// it: the firing rolls back (counted), the trigger stays untriggered,
    /// the reservation is released and the caller is told to put the
    /// trigger back in its book.
    #[tokio::test]
    async fn child_id_collision_rolls_back_and_keeps_the_trigger() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let user = user(&pg).await;
        let (trigger, taken) = (test_id(), test_id());
        insert_trigger(&pg, trigger, user, "BTC_USDT", false).await;
        // Another order already holds the child's id (open, not a child).
        sqlx::query(
            "INSERT INTO orders (id, user_id, instrument_id, side, order_type, time_in_force, source,
                                 price_atoms, quantity_atoms, status, flags)
             VALUES ($1, $2, instrument_id_of('BTC_USDT'), 2, 1, 1, 1, $3, $4, 2, 2)",
        )
        .bind(taken)
        .bind(user)
        .bind(60_000 * ONE_USDT)
        .bind(ONE_USDT / 100)
        .execute(&pg)
        .await
        .unwrap();
        let before = TRIGGER_CHILD_ID_COLLISIONS.load(Ordering::Relaxed);

        let fired = fire_trigger_row(&pg, trigger, &child(taken, user)).await;
        let after_fire = status_reason(&pg, trigger).await;

        let engine = Arc::new(lightning_domain::risk::RiskEngine::new());
        engine.initialize_account(user, 1_000 * ONE_USDT);
        let rules = btc();
        let pending = Arc::new(OrderIndex::default());
        let back_to_book = inject_trigger_order(
            lightning_model::MarginKind::Cross,
            &crate::catalog::View::Standalone,
            &crate::catalog::LeverageLimits::Desk(Vec::new()),
            &Arc::new(pg.clone()),
            &engine,
            &Some(Arc::new(crate::runtime::PriorityOrders::new(1))),
            &pending,
            &OrderIndex::default(),
            0,
            trigger,
            taken,
            user,
            "BTC_USDT",
            Side::Buy,
            false,
            Some(rules.price_to_ticks(50_000.0).unwrap()),
            rules.quantity_to_lots(0.01).unwrap(),
        )
        .await;
        let counted = TRIGGER_CHILD_ID_COLLISIONS.load(Ordering::Relaxed) - before;
        let after_inject = status_reason(&pg, trigger).await;
        let holder: (i16, i16, Option<i64>) =
            sqlx::query_as("SELECT status, side, parent_order_id FROM orders WHERE id = $1")
                .bind(taken)
                .fetch_one(&pg)
                .await
                .unwrap();
        cleanup(&pg, user).await;

        let error = fired.expect_err("a taken child id is an error").to_string();
        assert!(error.contains("already has a row"), "{error}");
        assert!(counted >= 2, "both collisions counted: {counted}");
        assert_eq!(
            after_fire,
            Some((7, None)),
            "rolled back: still untriggered"
        );
        assert!(back_to_book, "the caller puts the trigger back");
        assert_eq!(after_inject, Some((7, None)));
        assert_eq!(
            engine.account_view(user).unwrap().order_margin,
            0,
            "reservation released"
        );
        assert!(pending.is_empty(), "nothing sent");
        assert_eq!(holder, (2, 2, None), "the existing row is untouched");
    }

    /// A market trigger firing with no mark is rejected,
    /// reserves nothing and gets no child; a closed row is never reopened.
    async fn check_refusal(catalog: crate::catalog::View, reason: OrderReason) {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let user = user(&pg).await;
        let (trigger, order) = (test_id(), test_id());
        insert_trigger(&pg, trigger, user, "BTC_USDT", true).await;
        let engine = Arc::new(lightning_domain::risk::RiskEngine::new());
        engine.initialize_account(user, 1_000 * ONE_USDT);
        let rules = btc();
        inject_trigger_order(
            lightning_model::MarginKind::Cross,
            &catalog,
            &crate::catalog::LeverageLimits::Desk(Vec::new()),
            &Arc::new(pg.clone()),
            &engine,
            &None,
            &Arc::new(OrderIndex::default()),
            &OrderIndex::default(),
            0,
            trigger,
            order,
            user,
            "BTC_USDT",
            Side::Buy,
            true,
            None,
            rules.quantity_to_lots(0.01).unwrap(),
        )
        .await;
        let parent = status_reason(&pg, trigger).await;
        let child_row = status_reason(&pg, order).await;
        // A later refusal or cancel of the closed row changes nothing.
        refuse_trigger(&pg, trigger, OrderReason::InsufficientMargin)
            .await
            .unwrap();
        let cancelled = cancel_trigger(&pg, user, trigger).await.unwrap();
        let after = status_reason(&pg, trigger).await;
        cleanup(&pg, user).await;

        assert_eq!(parent, Some((6, Some(i16::from(reason.code())))), "rejected");
        assert_eq!(child_row, None);
        assert_eq!(engine.account_view(user).unwrap().order_margin, 0);
        assert!(!cancelled);
        assert_eq!(after, Some((6, Some(i16::from(reason.code())))), "never reopened or overwritten");
    }

    #[tokio::test]
    async fn refusal_closes_parent_as_rejected() {
        check_refusal(crate::catalog::View::Standalone, OrderReason::NoMarkPrice).await;
    }

    #[tokio::test]
    async fn halt_after_placement_prevents_trigger_child_and_margin_reservation() {
        check_refusal(crate::catalog::tests::view("HALTED"), OrderReason::InstrumentNotTrading).await;
    }

    #[tokio::test]
    async fn market_sell_trigger_uses_mark_for_leverage_tier_not_the_ioc_floor() {
        let Some(pg) = try_pg().await else { return };
        let user = user(&pg).await;
        let (trigger, order) = (test_id(), test_id());
        insert_trigger(&pg, trigger, user, "BTC_USDT", true).await;
        let engine = lightning_domain::risk::RiskEngine::new();
        engine.initialize_account(user, 1_000 * ONE_USDT);
        let id = lightning_transport::wire::instruments::ensure(&lightning_transport::pack_str16("BTC_USDT"));
        engine.set_mark_price(id, 5_000_000, btc().notional_scale);
        // The protection price implies 475, but the mark implies 500.
        let limits = crate::catalog::LeverageLimits::Desk(vec![(480 * ONE_USDT, 10), (i64::MAX, 0)]);
        inject_trigger_order(
            lightning_model::MarginKind::Cross,
            &crate::catalog::View::Standalone, &limits, &Arc::new(pg.clone()),
            &engine, &None, &Arc::new(OrderIndex::default()), &OrderIndex::default(),
            0, trigger, order, user, "BTC_USDT", Side::Sell, true, None, 10_000,
        ).await;
        let parent = status_reason(&pg, trigger).await;
        let child = status_reason(&pg, order).await;
        cleanup(&pg, user).await;
        assert_eq!(parent, Some((6, Some(i16::from(OrderReason::PositionLimit.code())))));
        assert_eq!(child, None);
        assert_eq!(engine.account_view(user).unwrap().order_margin, 0);
    }

    /// Recovery picks the pending child of a fired trigger with no
    /// matching event, and nothing else.
    #[tokio::test]
    async fn recovery_finds_child_without_matching_event() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let user = user(&pg).await;
        let (lost_t, lost_c) = (test_id(), test_id());
        let (seen_t, seen_c) = (test_id(), test_id());
        let (marked_t, marked_c) = (test_id(), test_id());
        let armed = test_id();
        for (t, c) in [(lost_t, lost_c), (seen_t, seen_c), (marked_t, marked_c)] {
            insert_trigger(&pg, t, user, "BTC_USDT", false).await;
            assert!(fire_trigger_row(&pg, t, &child(c, user)).await.unwrap());
        }
        insert_trigger(&pg, armed, user, "BTC_USDT", false).await;
        sqlx::query("UPDATE orders_active SET trigger_match_seen = true WHERE id = $1")
            .bind(marked_c).execute(&pg).await.unwrap();
        // The engine accepted `seen_c`: its event reached matching_events.
        sqlx::query(
            "INSERT INTO matching_events (sequence, response_stream_id, event_kind, order_id, instrument_id, ts_ns)
             VALUES ($1, -7, 1, $2, instrument_id_of('BTC_USDT'), 0)",
        )
        .bind(seen_c)
        .bind(seen_c)
        .execute(&pg)
        .await
        .unwrap();

        let found: Vec<InterruptedChild> = interrupted_children(&pg)
            .await
            .unwrap()
            .into_iter()
            .filter(|c| c.user_id == user)
            .collect();
        let hydrated: Vec<i64> = load_untriggered(&pg, None)
            .await
            .unwrap()
            .into_iter()
            .filter(|(_, _, t)| t.user_id == user)
            .map(|(symbol, direction, t)| {
                assert_eq!(
                    (symbol.as_str(), direction),
                    ("BTC_USDT", TriggerDirection::Rising)
                );
                assert_eq!(
                    t.trigger_price_ticks,
                    btc().price_to_ticks(51_000.0).unwrap()
                );
                assert_eq!(t.price_ticks, Some(btc().price_to_ticks(50_000.0).unwrap()));
                assert_eq!(t.qty_lots, btc().quantity_to_lots(0.01).unwrap());
                t.id
            })
            .collect();
        let restored = OrderIndex::default();
        {
            let mut conn = pg.acquire().await.unwrap();
            super::super::preload_open_orders(&mut conn, None, &restored).await.unwrap();
        }
        let _ = sqlx::query(
            "DELETE FROM matching_events WHERE response_stream_id = -7 AND order_id = $1",
        )
        .bind(seen_c)
        .execute(&pg)
        .await;
        cleanup(&pg, user).await;
        assert!(restored.get(&(lost_c as u64)).unwrap().recovered_pending_trigger);
        assert!(!restored.get(&(marked_c as u64)).unwrap().recovered_pending_trigger);
        assert!(!restored.get(&(seen_c as u64)).unwrap().recovered_pending_trigger);

        assert_eq!(
            found,
            vec![InterruptedChild {
                trigger_id: lost_t,
                order_id: lost_c,
                user_id: user
            }]
        );
        assert_eq!(
            hydrated,
            vec![armed],
            "only the untriggered row is hydrated"
        );
    }

    /// Split mode: a shard hydrates only the untriggered rows of the users
    /// it owns; another shard's rows never reach its firing books.
    #[tokio::test]
    async fn hydrate_loads_only_the_owning_shards_triggers() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let user = user(&pg).await;
        let trigger = test_id();
        insert_trigger(&pg, trigger, user, "BTC_USDT", false).await;
        const SHARDS: u16 = 65_519;
        let owner = Some(((user % i64::from(SHARDS)) as u16, SHARDS));
        let other = Some((((user + 1) % i64::from(SHARDS)) as u16, SHARDS));
        let ids = |rows: Vec<(
            String,
            TriggerDirection,
            crate::risk::trigger::PendingTrigger,
        )>|
         -> Vec<i64> {
            rows.into_iter()
                .filter(|(_, _, t)| t.user_id == user)
                .map(|(_, _, t)| t.id)
                .collect()
        };
        let by_owner = ids(load_untriggered(&pg, owner).await.unwrap());
        let by_other = load_untriggered(&pg, other).await.unwrap();
        let single_desk = ids(load_untriggered(&pg, None).await.unwrap());
        cleanup(&pg, user).await;

        assert_eq!(by_owner, vec![trigger], "the owner hydrates the row");
        assert!(
            by_other
                .iter()
                .all(|(_, _, t)| t.user_id % i64::from(SHARDS) == (user + 1) % i64::from(SHARDS)),
            "a non-owner shard hydrates only its own users' rows"
        );
        assert!(
            by_other.iter().all(|(_, _, t)| t.id != trigger),
            "nor this one"
        );
        assert_eq!(single_desk, vec![trigger], "a single desk owns every user");
    }

    /// After an OMS restart a pending trigger child with no engine answer
    /// is left as it is: never re-sent (it may already have executed),
    /// never closed; its row stays pending and the margin the boot preload
    /// restored for it stays reserved, with its runtime meta.
    #[tokio::test]
    async fn interrupted_child_is_left_pending_not_resent() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let user = user(&pg).await;
        let (trigger, order) = (test_id(), test_id());
        insert_trigger(&pg, trigger, user, "BTC_USDT", false).await;
        assert!(
            fire_trigger_row(&pg, trigger, &child(order, user))
                .await
                .unwrap()
        );
        let engine = Arc::new(lightning_domain::risk::RiskEngine::new());
        engine.initialize_account(user, 1_000 * ONE_USDT);
        // The boot: preload the open orders, rebuild the order margin.
        let restored = OrderIndex::default();
        // This user's shard only: other tests' rows share the database.
        let shard = Some(((user % 65_519) as u16, 65_519));
        preload_open_orders(&mut *pg.acquire().await.unwrap(), shard, &restored)
            .await
            .unwrap();
        let preloaded = order_margin_by_user(&restored)
            .get(&user)
            .copied()
            .unwrap_or(0);
        engine.check_and_reserve_margin(user, preloaded).unwrap();

        let found: Vec<InterruptedChild> = interrupted_children(&pg)
            .await
            .unwrap()
            .into_iter()
            .filter(|c| c.user_id == user)
            .collect();
        assert_eq!(
            found,
            vec![InterruptedChild {
                trigger_id: trigger,
                order_id: order,
                user_id: user
            }]
        );
        let before = INTERRUPTED_TRIGGER_CHILDREN.load(Ordering::Relaxed);
        let counted = note_interrupted_children(&pg, |uid| uid == user).await;
        let parent = status_reason(&pg, trigger).await;
        let child_row = status_reason(&pg, order).await;
        cleanup(&pg, user).await;

        assert_eq!(counted, 1);
        assert!(
            INTERRUPTED_TRIGGER_CHILDREN.load(Ordering::Relaxed) > before,
            "counted"
        );
        assert_eq!(
            preloaded, BUY_MARGIN,
            "the preload restored the child's margin"
        );
        assert_eq!(
            parent,
            Some((5, Some(9))),
            "the fired trigger stays canceled / triggered"
        );
        assert_eq!(
            child_row,
            Some((1, None)),
            "the child row is unchanged: pending"
        );
        assert_eq!(
            engine.account_view(user).unwrap().order_margin,
            BUY_MARGIN,
            "its margin stays reserved"
        );
        let meta = restored.get(&(order as u64)).expect("runtime meta kept");
        assert_eq!(meta.remaining_margin_atoms, BUY_MARGIN);
        // Recovery takes no order queue: it cannot publish a NewOrder.
    }
}
