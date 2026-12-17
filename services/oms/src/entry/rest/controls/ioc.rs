use super::*;
use lightning_domain::risk::PositionSide;

pub(super) async fn close(s: &AppState, a: &Action, symbol: &str)
    -> sqlx::Result<(&'static str, Option<i64>)>
{
    let user = a.user_id;
    let sym16 = pack_str16(symbol);
    let instrument = id_of(&sym16);
    let lock = user_state_lock(&s.transfers.locks, user);
    let (close_side, qty) = {
        let _guard = lock.state.lock().unwrap_or_else(|p| p.into_inner());
        if !drained(s, user, false) { return Ok(("not_drained", None)); }
        let Some(pos) = s.risk_engine.positions.get(&s.risk_engine.legacy_key(user, instrument)) else {
            return Ok(("flat", Some(0)));
        };
        let side = match pos.side {
            PositionSide::Long => Side::Sell,
            PositionSide::Short => Side::Buy,
        };
        (side, pos.qty_lots)
    };
    if qty <= 0 { return Ok(("flat", Some(0))); }
    let Some(order_id) = s.next_order_id.take() else { return Ok(("busy", Some(qty))); };
    // Record the correlation before submission. Never retry an ambiguous submission.
    sqlx::query("UPDATE oms_admin_actions SET status='submitting',order_id=$3,requested_lots=$4,
        updated_at=now() WHERE user_id=$1 AND request_id=$2")
        .bind(user).bind(&a.request_id).bind(order_id as i64).bind(qty).execute(s.db.as_ref()).await?;
    let Some(mark) = s.risk_engine.liquidation_mark_ticks(instrument,
        Duration::from_millis(crate::mgmt::mark_stale_ms())) else { return Ok(("no_mark", Some(qty))); };
    let exec = match close_side {
        Side::Buy => mark.saturating_add(mark / 20),
        Side::Sell => mark - mark / 20,
    };
    if s.catalog.check(symbol, Some(exec), qty, true).is_err() {
        return Ok(("instrument_restricted", Some(qty)));
    }
    if !submit(s, user, symbol, close_side, qty, order_id, exec).await {
        return Ok(("busy", Some(qty)));
    }
    let started = tokio::time::Instant::now();
    let mut unknown = false;
    loop {
        tokio::time::sleep(Duration::from_millis(if unknown { 500 } else { 25 })).await;
        if overdue(started.elapsed(), unknown) {
            unknown = finish(&s.db, a, "unknown", None).await.is_ok();
        }
        let _guard = lock.state.lock().unwrap_or_else(|p| p.into_inner());
        if s.pending_meta.contains_key(&order_id) || s.live_orders.contains_key(&order_id) { continue; }
        let left = s.risk_engine.positions.get(&s.risk_engine.legacy_key(user, instrument)).map_or(0, |p| p.qty_lots);
        return Ok((if left == 0 { "completed" } else if left < qty { "partial" } else { "unfilled" }, Some(left)));
    }
}

fn overdue(age: Duration, unknown: bool) -> bool {
    !unknown && age >= Duration::from_secs(10)
}

#[test]
fn controls_only_mark_unconfirmed_ioc_unknown_once() {
    assert!(!overdue(Duration::from_secs(9), false));
    assert!(overdue(Duration::from_secs(10), false));
    assert!(!overdue(Duration::from_secs(11), true));
}

pub(super) async fn submit(s: &AppState, user: i64, symbol: &str, close_side: Side, qty: i64, order_id: u64, exec: i64) -> bool {
    let Some(cmd_tx) = &s.liq_cmd_tx else { return false; };
    if !crate::runtime::persist_admits(s.persist_pub.as_deref()) { return false; }
    let rules = SymbolRules::for_symbol(symbol);
    let sym16 = pack_str16(symbol);
    let received_ms = crate::runtime::now_ms();
    let req_sbe = lightning_transport::wire::sbe::NewOrderRequest {
        client_order_id: order_id,
        participant_id: user as u64,
        price_ticks: exec,
        quantity_lots: qty,
        side: lightning_transport::side_to_wire(close_side),
        time_in_force: lightning_transport::tif_to_wire(TimeInForce::IOC),
        response_stream_id: s.response_stream_id,
        reduce_only: 1,
        _pad: [0; 9],
        symbol: sym16,
    };
    // The order's row: an admin reduce-only market order, capped at `exec`.
    // It reserves no order margin.
    s.pending_meta.insert(
        order_id,
        lightning_transport::OrderMeta {
            user_id: user,
            symbol: sym16,
            side: close_side,
            terms: lightning_model::OrderTerms {
                order_type: lightning_model::OrderType::Market,
                time_in_force: TimeInForce::IOC,
                flags: lightning_model::OrderFlags(lightning_model::OrderFlags::REDUCE_ONLY)
                    .with_margin_mode(s.risk_engine.legacy_key(user, id_of(&sym16)).2),
                source: lightning_model::OrderSource::Admin,
            },
            created_at_ms: received_ms,
            parent_order_id: None,
            price: Some(rules.ticks_to_price(exec)),
            qty: rules.lots_to_quantity(qty),
            client_order_id: None,
            freeze_price: 0.0,
            initial_margin_atoms: 0,
            first_reply_slot: None,
            liq_price_ticks: 0,
        },
    );
    if cmd_tx.push(req_sbe).is_err() {
        if let Some((_, meta)) = s.pending_meta.remove(&order_id) {
            let staged = crate::runtime::StagedPersistFrames::default();
            crate::runtime::release_rejected_reservation(
                order_id,
                &meta,
                &s.risk_engine,
                &staged,
                lightning_model::OrderReason::SystemBusy,
            );
            crate::runtime::publish_owed(s.persist_pub.as_deref(), staged).await;
        }
        return false;
    }
    true
}
