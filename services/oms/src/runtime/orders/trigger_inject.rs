use super::*;
use lightning_model::{OrderFlags, OrderSource, OrderTerms, OrderType};

#[allow(clippy::too_many_arguments)]
/// Now pure-sync — every PG SQL call was already removed by PR5; what
/// remains is publish_frame (Aeron offer ~1µs), risk-engine DashMap
/// updates, and user_tx.try_send. Callable directly
/// from the recv-spin thread; no need for a separate db-worker thread
/// or tokio::spawn wrapping. Saves one thread + one rtrb hop per command.
/// S5.3/S5.4 — convert one fired (or recovery-orphaned) trigger into a
/// real order. The PG status flip is the exactly-once anchor: only the
/// rows_affected==1 winner proceeds. Margin is reserved BEFORE the flip;
/// a reserve failure cancels the trigger with reason instead of
/// injecting a doomed order (S5.4).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn inject_trigger_order(
    pool: &std::sync::Arc<sqlx::PgPool>,
    engine: &std::sync::Arc<lightning_domain::risk::RiskEngine>,
    cmd_tx: &Option<
        std::sync::Arc<crossbeam_queue::ArrayQueue<lightning_transport::AeronCmd>>,
    >,
    pending_meta: &std::sync::Arc<DashMap<u64, lightning_transport::OrderMeta>>,
    runtime_meta_cache: &DashMap<u64, OrderRuntimeMeta>,
    response_stream_id: i32,
    trigger_id: i64,
    order_id: i64,
    user_id: i64,
    symbol: &str,
    side: Side,
    is_market: bool,
    price_ticks: Option<i64>,
    qty_lots: i64,
    already_marked: bool,
) {
    use lightning_transport::wire::sbe::NewOrderRequest as SbeNewOrder;
    use lightning_transport::{AeronCmd, OrderMeta};
    // The child order's created_at: when the OMS fired the trigger.
    let fired_ms = crate::runtime::now_ms();
    // Recovered triggers come from stored rows. An unlisted symbol can never
    // fire: close the row with a reason, as the no-mark branch below does
    // (nothing is reserved for a trigger before this point).
    let Some(rules) = lightning_domain::symbol_rules::SymbolRules::try_for_symbol(symbol) else {
        lightning_domain::symbol_rules::log_skipped_unlisted_symbol("trigger injection", symbol);
        let _ = sqlx::query(
            "UPDATE trigger_orders SET status='cancelled', cancel_reason='unknown symbol'
              WHERE id=$1 AND status IN ('pending','triggered')",
        )
        .bind(trigger_id)
        .execute(pool.as_ref())
        .await;
        return;
    };
    let sym16 = lightning_transport::wire::persist_event::pack_str(symbol);
    let mark = engine.mark_price_ticks(&sym16).unwrap_or(0);
    // Market triggers convert to an aggressive IOC limit 5% through the
    // mark (same shape as liquidation orders — fills at market, the cap
    // only guards against an empty far side).
    let exec_ticks = match (is_market, price_ticks) {
        (false, Some(p)) => p,
        _ => {
            if mark <= 0 {
                tracing::warn!("trigger {trigger_id}: no mark for market conversion — cancelled");
                let _ = sqlx::query(
                    "UPDATE trigger_orders SET status='cancelled', cancel_reason='no mark'
                      WHERE id=$1 AND status IN ('pending','triggered')",
                )
                .bind(trigger_id)
                .execute(pool.as_ref())
                .await;
                return;
            }
            match side {
                Side::Buy => mark + mark / 20,
                Side::Sell => mark - mark / 20,
            }
        }
    };
    if exec_ticks <= 0 {
        return;
    }

    // S5.4: same margin gate as direct order entry. Lazy-create the risk
    // account (at zero) when this user has never been seen by the margin
    // engine in this process lifetime (e.g. registered while a previous
    // desk incarnation was running).
    let margin =
        crate::risk::trigger::firing_margin_atoms(
            exec_ticks, qty_lots, rules.notional_scale, rules.default_leverage,
        );
    engine.ensure_account(user_id);
    if engine.check_and_reserve_margin(user_id, margin).is_err() {
        tracing::warn!(
            "trigger {trigger_id}: margin reserve {margin} failed for user {user_id} — cancelled"
        );
        let _ = sqlx::query(
            "UPDATE trigger_orders SET status='cancelled', cancel_reason='insufficient margin'
              WHERE id=$1 AND status IN ('pending','triggered')",
        )
        .bind(trigger_id)
        .execute(pool.as_ref())
        .await;
        return;
    }

    // Exactly-once anchor (skipped when recovery already holds the flip).
    if !already_marked {
        let flipped = sqlx::query(
            "UPDATE trigger_orders
                SET status='triggered', triggered_order_id=$2, triggered_at=NOW()
              WHERE id=$1 AND status='pending'",
        )
        .bind(trigger_id)
        .bind(order_id)
        .execute(pool.as_ref())
        .await
        .map(|r| r.rows_affected() == 1)
        .unwrap_or(false);
        if !flipped {
            // Lost the race to a user cancel — give the margin back.
            engine.release_order_margin(user_id, margin);
            return;
        }
    }

    // Durable order row BEFORE the publish (the recovery footprint).
    let price_f = exec_ticks as f64 * rules.price_tick;
    let qty_f = rules.lots_to_quantity(qty_lots);
    // The child of trigger `trigger_id`: pending until the engine answers.
    let (order_type, tif) = if is_market {
        (OrderType::Market, TimeInForce::IOC)
    } else {
        (OrderType::Limit, TimeInForce::GTC)
    };
    if let Err(e) = sqlx::query(
        "INSERT INTO orders (id, user_id, symbol, side, order_type, time_in_force, source,
                             price_atoms, quantity_atoms, filled_atoms, parent_order_id, status)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 0, $10, 1)
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(order_id)
    .bind(user_id)
    .bind(symbol)
    .bind(i16::from(side.code()))
    .bind(i16::from(order_type.code()))
    .bind(i16::from(tif.code()))
    .bind(i16::from(OrderSource::Trigger.code()))
    .bind(exec_ticks * rules.price_tick_atoms)
    .bind(qty_lots * rules.quantity_step_atoms)
    .bind(trigger_id)
    .execute(pool.as_ref())
    .await
    {
        tracing::error!("trigger {trigger_id}: orders insert failed: {e}");
        engine.release_order_margin(user_id, margin);
        return;
    }

    pending_meta.insert(
        order_id as u64,
        OrderMeta {
            user_id,
            symbol: sym16,
            side,
            terms: OrderTerms {
                order_type,
                time_in_force: tif,
                flags: OrderFlags::default(),
                source: OrderSource::Trigger,
            },
            created_at_ms: fired_ms,
            parent_order_id: Some(trigger_id as u64),
            // The limit, or a market trigger's cap.
            price: Some(price_f),
            qty: qty_f,
            client_order_id: format!("trig-{trigger_id}"),
            // The margin above was reserved at the execution price.
            freeze_price: price_f,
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
    remember_runtime_order(
        runtime_meta_cache,
        order_id as u64,
        user_id,
        price_f,
        qty_f,
        side,
        sym16,
        margin,
        tif,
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
    let Some(cmd_tx) = cmd_tx else {
        tracing::error!("trigger {trigger_id}: no engine command queue — order stranded");
        return;
    };
    if cmd_tx.push(AeronCmd::NewOrder(req)).is_err() {
        tracing::error!("trigger {trigger_id}: engine queue full — recovery will re-inject");
    } else {
        tracing::info!(
            "trigger {trigger_id} FIRED → order {order_id} ({symbol} {} {} @ {exec_ticks})",
            side.name(),
            qty_lots
        );
    }
}

/// The triggers of `book` due at `mark`, if the persist queue admits new
/// orders (D12). Otherwise none fire: they stay in the book, get no id and
/// reserve nothing, and fire on a later tick. The queue is checked only
/// when something is due, so an idle book adds no refusals.
pub(crate) fn due_if_admitted(
    book: &mut crate::risk::trigger::TriggerBook,
    mark: i64,
    persist: Option<&crossbeam_queue::ArrayQueue<lightning_transport::wire::persist_event::PersistFrame>>,
) -> Vec<crate::risk::trigger::PendingTrigger> {
    if !book.has_due(mark) || !persist_admits(persist) {
        return Vec::new();
    }
    book.due(mark)
}

#[cfg(test)]
mod due_tests {
    use super::*;
    use crate::risk::trigger::{PendingTrigger, TriggerBook, TriggerWhen};
    use lightning_transport::wire::persist_event::PersistFrame;

    #[test]
    fn due_triggers_wait_in_the_book_while_the_persist_queue_is_near_full() {
        let mut book = TriggerBook::default();
        book.insert(TriggerWhen::Rising, PendingTrigger {
            id: 1, user_id: 7, side: Side::Buy, is_market: true,
            trigger_price_ticks: 100, price_ticks: None, qty_lots: 1,
        });
        let queue = crossbeam_queue::ArrayQueue::new(64);
        for _ in 0..queue.capacity() - admission_headroom(queue.capacity()) {
            assert!(queue.push(PersistFrame::zero()).is_ok());
        }
        assert!(due_if_admitted(&mut book, 90, Some(&queue)).is_empty(), "nothing due");
        assert!(due_if_admitted(&mut book, 150, Some(&queue)).is_empty());
        assert_eq!(book.len(), 1, "the due trigger stays in the book");

        queue.pop();
        let fired = due_if_admitted(&mut book, 150, Some(&queue));
        assert_eq!(fired.iter().map(|t| t.id).collect::<Vec<_>>(), vec![1]);
        assert!(book.is_empty());
    }
}
