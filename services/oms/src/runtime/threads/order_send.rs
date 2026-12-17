use super::*;
use lightning_transport::TransportError;

fn publication_failure(error: TransportError) -> OrderReason {
    match error {
        TransportError::BackPressured => OrderReason::SystemBusy,
        TransportError::Disconnected | TransportError::Closed => OrderReason::EngineUnavailable,
    }
}

/// Keep the route captured at admission, even if a fill has removed the live order.
pub(crate) fn submit_cancel(
    req: lightning_transport::RoutedCancel,
    publishers: &mut HashMap<String, DeskOrderPublisher>,
    users: &crate::entry::rest::UserTxRegistry,
) {
    if let Err(reason) = publish_cancel(&req, publishers) {
        notify_cancel_rejected(users, req.participant_id, req.order_id, reason);
    }
}

fn publish_cancel(
    req: &lightning_transport::RoutedCancel,
    publishers: &mut HashMap<String, DeskOrderPublisher>,
) -> Result<(), OrderReason> {
    let symbol = lightning_transport::wire::instruments::symbol_of(req.instrument_id)
        .ok_or(OrderReason::InvalidSymbol)?;
    let publisher = unpack_str16(&symbol)
        .and_then(|s| publishers.get_mut(s))
        .ok_or(OrderReason::InvalidSymbol)?;
    publisher.try_publish_cancel(&req.request()).map_err(publication_failure)
}

pub(crate) fn run_order_send(
    thread_name_send: String,
    oms_mode: bool,
    order_meta_cache: Arc<DashMap<u64, OrderRuntimeMeta>>,
    pending_orders: Arc<
        DashMap<u64, tokio::sync::oneshot::Sender<lightning_transport::OrderUpdateMsg>>,
    >,
    pending_meta: Arc<DashMap<u64, lightning_transport::OrderMeta>>,
    risk_engine_send: Arc<lightning_domain::risk::RiskEngine>,
    user_tx: Arc<crate::entry::rest::UserTxRegistry>,
    persist_local_rejection: Arc<
        crossbeam_queue::ArrayQueue<lightning_transport::wire::persist_event::PersistFrame>,
    >,
    mut counter_forward_cmd_sub: Option<CounterForwardSubscriber>,
    order_client: Arc<aeron_wrapper::AeronClient>,
    queue_metrics: bool,
    aeron_cmd_rx: Arc<crossbeam_queue::ArrayQueue<lightning_transport::AeronCmd>>,
    liq_cmd_rx: Arc<PriorityOrders>,
    mut order_pubs: std::collections::HashMap<
        String,
        lightning_transport::aeron::aeron_transport::DeskOrderPublisher,
    >,
    counter_forward_drain_budget: usize,
    desk_id: u64,
    mut counter_forward_resp_pubs: std::collections::HashMap<
        u16,
        lightning_transport::aeron::aeron_transport::CounterForwardPublisher,
    >,
    exchange_config_send: Arc<crate::exchange_config::ExchangeConfig>,
    risk_tiers_send: Arc<crate::catalog::LeverageLimits>,
    forward_origin_send: Arc<DashMap<u64, u16>>,
    public_to_engine_send: Arc<DashMap<u64, u64>>,
    counter_forward_rx: Arc<
        crossbeam_queue::ArrayQueue<lightning_transport::aeron::counter_forward::CounterForwardMsg>,
    >,
    mut counter_forward_cmd_pubs: std::collections::HashMap<
        u16,
        lightning_transport::aeron::aeron_transport::CounterForwardPublisher,
    >,
) {
    pin_current_thread_to_core("DESK_SEND_CORE", &thread_name_send);
    // The conductors this thread drives stay driven while it spins on a
    // full persist queue.
    if let Some(sub) = &counter_forward_cmd_sub {
        drive_conductor_while_spinning(sub.client());
    }
    if oms_mode {
        drive_conductor_while_spinning(&order_client);
    }
    let mut idle = lightning_infra::idle::Idle::from_env(if oms_mode {
        "OMS_AERON_SPIN"
    } else {
        "DESK_SPIN"
    });
    let mut metric_last = std::time::Instant::now();
    let mut metric_drained: u64 = 0;
    let mut metric_max_len: usize = 0;
    let counter_forward_publish_failures = AtomicU64::new(0);
    let local_publish_failures = AtomicU64::new(0);
    let local_replies_lost = AtomicU64::new(0);
    // Register in the live cache first. A concurrent close will either see the
    // order there or already own the lots when the sender checks the account.
    let conflicts = |uid: i64, symbol: &[u8; 16], mode, side: Side| {
        risk_engine_send.accounts.get(&uid).is_some_and(|account| account.has_closes()
            && account.conflicts_with_close_for(lightning_transport::wire::instruments::id_of(symbol), mode, side))
    };
    let submit_local =
        |req: &lightning_transport::wire::sbe::NewOrderRequest,
         publishers: &mut HashMap<String, DeskOrderPublisher>| {
            let coid = req.client_order_id;
            let uid = req.participant_id;
            let sym = unpack_str16(&req.symbol).unwrap_or("");
            // Listed: built by an entry path after normalize_order_shape.
            let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(sym);
            // An entry path builds `req.side` from a `Side`; an unknown code never
            // reaches the engine.
            let reject_reason = match (
                lightning_transport::side_from_wire(req.side),
                publishers.get_mut(sym),
            ) {
                (None, _) => OrderReason::InvalidSide,
                (Some(side), Some(publisher)) => 'publish: {
                    let freeze = match side {
                        Side::Buy => rules.ticks_to_price(req.price_ticks),
                        Side::Sell => 0.0,
                    };
                    let Some(mode) = pending_meta.get(&coid).and_then(|m| m.terms.flags.margin_mode()) else {
                        break 'publish OrderReason::InvalidOrderType;
                    };
                    remember_runtime_order(
                        mode,
                        &order_meta_cache,
                        coid,
                        uid as i64,
                        freeze,
                        rules.lots_to_quantity(req.quantity_lots),
                        side,
                        req.symbol,
                        0,
                        lightning_transport::wire::sbe::tif_from_wire(req.time_in_force)
                            .unwrap_or(lightning_model::TimeInForce::GTC),
                        // Recorded from the placement meta on ACCEPTED.
                        None,
                    );
                    if req.reduce_only != 0 {
                        if let Some(mut m) = order_meta_cache.get_mut(&coid) {
                            m.reduce_only = true;
                        }
                    } else if conflicts(uid as i64, &req.symbol, mode, side) {
                        break 'publish OrderReason::ReduceOnlyWouldIncrease;
                    }
                    // A failed claim has not entered matching. Refuse it locally
                    // instead of holding the shared sender on an unavailable symbol.
                    match if oms_mode {
                        publisher.try_publish_new_order(req)
                    } else {
                        publisher.publish_new_order(req)
                    } {
                        Ok(()) => {
                            lightning_transport::trace::record(
                                lightning_transport::trace::MS_OMS_ENGINE_SENT,
                                req.trace_id(),
                            );
                            return;
                        }
                        Err(error) => {
                            let n = local_publish_failures.fetch_add(1, Ordering::Relaxed) + 1;
                            if n == 1 || n % 10_000 == 0 {
                                tracing::warn!(coid, sym, ?error, n, "local order publish failed");
                            }
                            publication_failure(error)
                        }
                    }
                }
                (Some(_), None) => OrderReason::InvalidSymbol,
            };
            let rest_waiter = pending_orders.remove(&coid);
            let mut first_reply_slot = None;
            let mut client_order_id = None;
            if let Some((_, mut meta)) = pending_meta.remove(&coid) {
                first_reply_slot = meta.first_reply_slot.take();
                client_order_id = meta.client_order_id;
                release_rejected_reservation(
                    coid,
                    &meta,
                    &risk_engine_send,
                    &persist_local_rejection,
                    reject_reason,
                );
            }
            remove_runtime_order(&order_meta_cache, coid, coid);
            if let Some((_, waiter)) = rest_waiter {
                let rejected =
                    lightning_transport::OrderUpdateMsg::rejected(coid, uid, reject_reason, 0);
                let _ = waiter.send(rejected);
            }
            // The order has an id (`coid` is the OMS order id) and its row is
            // closed: the customer gets its final ORDER_UPDATE.
            let rejection = || closed_order_frame(coid, client_order_id, reject_reason);
            if let Some(slot) = first_reply_slot {
                slot.send((rejection(), coid));
            } else if let Some(tx) = user_tx.get(uid as i64) {
                if tx.try_send((rejection(), coid)).is_err() {
                    let n = local_replies_lost.fetch_add(1, Ordering::Relaxed) + 1;
                    if n == 1 || n % 10_000 == 0 {
                        tracing::warn!(coid, n, "failed to queue local order rejection");
                    }
                }
            }
        };
    let mut pending_priority = None;
    let mut reported_priority_backpressure = false;
    loop {
        let mut did_work = false;
        if let Some(sub) = &mut counter_forward_cmd_sub {
            sub.do_work();
        }
        if oms_mode {
            order_client.do_work();
        }
        if queue_metrics {
            metric_max_len = metric_max_len.max(aeron_cmd_rx.len());
        }
        // Give priority orders the first turn, then let regular flow proceed.
        loop {
            let retry = pending_priority.is_some();
            let Some(mut req) = pending_priority.take().or_else(|| liq_cmd_rx.pop()) else { break };
            did_work |= !retry;
            // Copy packed fields to locals before any reference (packed struct).
            let order_id: u64 = req.client_order_id;
            let participant_id: u64 = req.participant_id;
            let quantity_lots: i64 = req.quantity_lots;
            let symbol: [u8; 16] = req.symbol;
            // The liquidation tick task builds `req.side` from a `Side`.
            let Some(side) = lightning_transport::side_from_wire(req.side) else {
                tracing::error!(
                    "liq-ring: order {order_id} with unknown side code {} dropped",
                    { req.side }
                );
                refuse_unpublished_order(
                    order_id,
                    &pending_meta,
                    &order_meta_cache,
                    &risk_engine_send,
                    &persist_local_rejection,
                    OrderReason::InvalidSide,
                );
                continue;
            };
            let sym = std::str::from_utf8(&symbol)
                .unwrap_or("")
                .trim_end_matches('\0');
            if !retry {
                // A position always belongs to a listed symbol. The admission
                // task registers its liquidation price before publishing the request.
                let sym_rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(sym);
                let Some((liq_ticks, mode)) = pending_meta.get(&order_id)
                    .and_then(|m| Some((m.liq_price_ticks, m.terms.flags.margin_mode()?))) else { continue };
                remember_runtime_order(
                    mode,
                    &order_meta_cache,
                    order_id,
                    participant_id as i64,
                    0.0, // liq orders: no quote-asset freeze
                    sym_rules.lots_to_quantity(quantity_lots),
                    side,
                    symbol,
                    0, // liq close side has no margin reservation
                    lightning_model::TimeInForce::IOC,
                    None, // system order
                );
                if liq_ticks == 0 && conflicts(participant_id as i64, &symbol, mode, side) {
                    refuse_unpublished_order(order_id, &pending_meta, &order_meta_cache, &risk_engine_send,
                        &persist_local_rejection, OrderReason::ReduceOnlyWouldIncrease);
                    continue;
                }
                if liq_ticks != 0 {
                    req = req.with_forced_liquidation();
                    if let Some(mut m) = order_meta_cache.get_mut(&order_id) {
                        m.liq_price_ticks = liq_ticks;
                    }
                }
            }
            let refused = match order_pubs.get_mut(sym) {
                Some(pub_) => match if oms_mode {
                    pub_.try_publish_new_order(&req)
                } else {
                    pub_.publish_new_order(&req)
                } {
                    Ok(()) => {
                        did_work = true;
                        None
                    }
                    Err(TransportError::BackPressured) if oms_mode => {
                        pending_priority = Some(req);
                        if !reported_priority_backpressure {
                            tracing::warn!(order_id, sym, "OMS priority publication backpressured; keeping order for retry");
                            reported_priority_backpressure = true;
                        }
                        break;
                    }
                    Err(e) => {
                        tracing::error!(
                            "liq-ring publish failed for order {order_id} ({sym}): {e:?}"
                        );
                        Some(OrderReason::SystemBusy)
                    }
                },
                None => {
                    tracing::error!(
                        "liq-ring: no order publisher for symbol '{sym}' (order {order_id})"
                    );
                    Some(OrderReason::InvalidSymbol)
                }
            };
            if let Some(reason) = refused {
                refuse_unpublished_order(
                    order_id,
                    &pending_meta,
                    &order_meta_cache,
                    &risk_engine_send,
                    &persist_local_rejection,
                    reason,
                );
            }
            if oms_mode && !aeron_cmd_rx.is_empty() { break; }
        }
        for _ in 0..counter_forward_drain_budget {
            let Some(msg) = counter_forward_cmd_sub.as_mut().and_then(|sub| sub.poll()) else {
                break;
            };
            did_work = true;
            match msg {
                CounterForwardMsg::NewOrder(fwd) => {
                    let ingress_desk_id = fwd.ingress_desk_id;
                    let req = fwd.req;
                    let meta = fwd.meta;
                    let order_id = req.client_order_id;
                    let user_id = req.participant_id as i64;
                    counter_forward_debug!(
                        "cf_owner_new desk={} ingress={} user={} public_order={}",
                        desk_id,
                        ingress_desk_id,
                        user_id,
                        order_id
                    );
                    let symbol = req.symbol;
                    let sym = std::str::from_utf8(&symbol)
                        .unwrap_or("")
                        .trim_end_matches('\0');
                    let initial_margin_atoms = meta.initial_margin_atoms;
                    // The owner still selects the mode for the legacy counter API.
                    let mode = risk_engine_send.legacy_key(user_id, lightning_transport::wire::instruments::id_of(&symbol)).2;
                    // The order got its id at the ingress desk: a refusal is
                    // its final ORDER_UPDATE.
                    let forwarded_coid = meta.client_order_id();
                    let mut reject = |reason: OrderReason| {
                        let mut buf =
                            [0u8; lightning_transport::wire::ws_sbe::ORDER_UPDATE_MAX_LEN];
                        let n = encode_closed_order(order_id, forwarded_coid, reason, &mut buf);
                        if let Some(frame) =
                            CounterForwardWsFrame::new(user_id, order_id, &buf[..n])
                        {
                            if let Some(pub_) = counter_forward_resp_pubs.get_mut(&ingress_desk_id)
                            {
                                if pub_.publish_ws_frame(&frame).is_err() {
                                    log_counter_forward_publish_failure(
                                        &counter_forward_publish_failures,
                                        "owner_reject_to_ingress",
                                    );
                                }
                            }
                        }
                    };

                    // An unknown side or unknown terms cannot be stored
                    // (orders.side / order_type are constrained): such an
                    // order has an id but no row. The ingress validated
                    // both, so this means mismatched versions: counted.
                    let Some(side) = lightning_transport::side_from_wire(req.side) else {
                        count_forward_refusal_without_row(order_id, "invalid side");
                        reject(OrderReason::InvalidSide);
                        continue;
                    };
                    let Some(mut row_meta) = order_meta_from_forward(meta, side) else {
                        count_forward_refusal_without_row(order_id, "invalid order type");
                        reject(OrderReason::InvalidOrderType);
                        continue;
                    };
                    // The order got its id at the ingress desk: every refusal
                    // here records it in the order's row (D7).
                    row_meta.terms.flags = row_meta.terms.flags.with_margin_mode(mode);
                    let refuse_row = |reason: OrderReason| {
                        publish_frame(
                            &persist_local_rejection,
                            &order_upsert_frame(
                                order_id,
                                &row_meta,
                                reason.status(),
                                Some(reason),
                                0.0,
                            ),
                        );
                    };
                    // Position / OI caps mirror the direct WS path (O(1)).
                    // Listed: the ingress desk ran normalize_order_shape
                    // before forwarding.
                    let fwd_rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(sym);
                    if let Err(reason) = risk_engine_send.check_position_limit(
                        user_id,
                        lightning_transport::wire::instruments::id_of(&symbol),
                        req.quantity_lots,
                        fwd_rules.max_position_lots,
                    ) {
                        refuse_row(reason);
                        reject(reason);
                        continue;
                    }
                    if let Err(reason) = risk_engine_send.check_symbol_oi_limit(
                        lightning_transport::wire::instruments::id_of(&symbol),
                        req.quantity_lots,
                        fwd_rules.max_symbol_oi_lots,
                    ) {
                        refuse_row(reason);
                        reject(reason);
                        continue;
                    }
                    // T2 halt gate: order ENTRY is blocked for a
                    // halted symbol (cancels/liquidations still
                    // flow). reduce_only orders are de-risking,
                    // so they are allowed through a halt.
                    if req.reduce_only == 0 && exchange_config_send.is_halted(sym) {
                        refuse_row(OrderReason::InstrumentNotTrading);
                        reject(OrderReason::InstrumentNotTrading);
                        continue;
                    }
                    // reduce-only gate (testnet): reject orders
                    // that would increase exposure; cap to the
                    // position size otherwise.
                    if req.reduce_only != 0 {
                        match risk_engine_send.check_reduce_only(
                            user_id,
                            lightning_transport::wire::instruments::id_of(&symbol),
                            side,
                            req.quantity_lots,
                        ) {
                            Ok(_capped) => {}
                            Err(reason) => {
                                refuse_row(reason);
                                reject(reason);
                                continue;
                            }
                        }
                    }
                    let order_notional = lightning_domain::risk::calc::calc_notional_atoms(
                        fwd_rules
                            .price_to_ticks(meta.freeze_price)
                            .unwrap_or(req.price_ticks),
                        req.quantity_lots,
                        fwd_rules.notional_scale,
                    );
                    if let Err(reason) = risk_tiers_send.check(&risk_engine_send,
                        user_id,
                        lightning_transport::wire::instruments::id_of(&symbol),
                        order_notional,
                        fwd_rules,
                    ) {
                        refuse_row(reason);
                        reject(reason);
                        continue;
                    }
                    if let Err(reason) =
                        risk_engine_send.reserve_order(user_id, initial_margin_atoms, fwd_rules.default_leverage, Some((lightning_transport::wire::instruments::id_of(&symbol), side)))
                    {
                        refuse_row(reason);
                        reject(reason);
                        continue;
                    }
                    remember_runtime_order(
                        mode,
                        &order_meta_cache,
                        order_id,
                        user_id,
                        meta.freeze_price,
                        meta.qty,
                        side,
                        symbol,
                        initial_margin_atoms,
                        row_meta.terms.time_in_force,
                        row_meta.client_order_id,
                    );
                    pending_meta.insert(order_id, row_meta);
                    forward_origin_send.insert(order_id, ingress_desk_id);
                    let refused = if conflicts(user_id, &symbol, mode, side) {
                        Some(OrderReason::ReduceOnlyWouldIncrease)
                    } else { match order_pubs
                        .get_mut(sym)
                        .map(|pub_| pub_.publish_new_order(&req))
                    {
                        Some(Ok(())) => None,
                        Some(Err(_)) => {
                            log_counter_forward_publish_failure(
                                &counter_forward_publish_failures,
                                "owner_to_engine_new_order",
                            );
                            Some(OrderReason::SystemBusy)
                        }
                        None => Some(OrderReason::InvalidSymbol),
                    }};
                    if let Some(reason) = refused {
                        forward_origin_send.remove(&order_id);
                        refuse_unpublished_order(
                            order_id,
                            &pending_meta,
                            &order_meta_cache,
                            &risk_engine_send,
                            &persist_local_rejection,
                            reason,
                        );
                        reject(reason);
                    }
                }
                CounterForwardMsg::Cancel(fwd) => {
                    let mut req = fwd.req;
                    let public_order_id = req.order_id;
                    if let Some(engine_order_id) = public_to_engine_send
                        .get(&public_order_id)
                        .map(|e| *e.value())
                    {
                        req.order_id = engine_order_id;
                    }
                    let instrument = order_meta_cache.get(&{ req.order_id })
                        .filter(|meta| meta.user_id == req.participant_id as i64)
                        .map(|meta| lightning_transport::wire::instruments::id_of(&meta.symbol));
                    if let Some(instrument_id) = instrument {
                        submit_cancel(lightning_transport::RoutedCancel {
                            order_id: req.order_id,
                            participant_id: req.participant_id,
                            response_stream_id: req.response_stream_id,
                            instrument_id,
                        }, &mut order_pubs, &user_tx);
                    } else {
                        notify_cancel_rejected(&user_tx, req.participant_id, public_order_id, OrderReason::OrderNotLive);
                    }
                }
                CounterForwardMsg::WsFrame(_) => {}
            }
        }
        for _ in 0..counter_forward_drain_budget {
            let Some(msg) = counter_forward_rx.pop() else {
                break;
            };
            did_work = true;
            match msg {
                CounterForwardMsg::NewOrder(fwd) => {
                    let req = fwd.req;
                    let user_id = req.participant_id as i64;
                    let order_id = req.client_order_id;
                    let owner = lightning_domain::counter_shard::owner_shard_for_user_id(user_id);
                    if let Some(pub_) = counter_forward_cmd_pubs.get_mut(&owner) {
                        counter_forward_debug!(
                            "cf_ingress_new desk={} owner={} user={} public_order={}",
                            desk_id,
                            owner,
                            user_id,
                            order_id
                        );
                        if pub_.publish_new_order(&fwd).is_err() {
                            log_counter_forward_publish_failure(
                                &counter_forward_publish_failures,
                                "ingress_to_owner_new_order",
                            );
                            // The order has its id (and this desk sent no row
                            // for it): it ends rejected / system_busy.
                            if let Some(tx) = user_tx.get(user_id) {
                                let frame = closed_order_frame(
                                    order_id,
                                    fwd.meta.client_order_id(),
                                    OrderReason::SystemBusy,
                                );
                                let _ = tx.try_send((frame, order_id));
                            }
                        }
                    }
                }
                CounterForwardMsg::Cancel(fwd) => {
                    let req = fwd.req;
                    let user_id = req.participant_id as i64;
                    let cancel_order_id = req.order_id;
                    let owner = lightning_domain::counter_shard::owner_shard_for_user_id(user_id);
                    if let Some(pub_) = counter_forward_cmd_pubs.get_mut(&owner) {
                        counter_forward_debug!(
                            "cf_ingress_cancel desk={} owner={} user={} public_order={}",
                            desk_id,
                            owner,
                            user_id,
                            cancel_order_id
                        );
                        if pub_.publish_cancel(&fwd).is_err() {
                            log_counter_forward_publish_failure(
                                &counter_forward_publish_failures,
                                "ingress_to_owner_cancel",
                            );
                            if let Some(tx) = user_tx.get(user_id) {
                                let _ = tx.try_send((
                                    lightning_transport::wire::ws_sbe::encode_error("system busy"),
                                    req.order_id,
                                ));
                            }
                        }
                    }
                }
                CounterForwardMsg::WsFrame(_) => {}
            }
        }
        while let Some(cmd) = aeron_cmd_rx.pop() {
            did_work = true;
            if queue_metrics {
                metric_drained += 1;
            }
            match cmd {
                AeronCmd::NewOrder(req) => submit_local(&req, &mut order_pubs),
                AeronCmd::Cancel(req) => submit_cancel(req, &mut order_pubs, &user_tx),
                AeronCmd::BatchCancel(reqs) => {
                    for req in &reqs {
                        submit_cancel(*req, &mut order_pubs, &user_tx);
                    }
                }
                AeronCmd::LiquidationCancel(reqs) => {
                    for req in &reqs {
                        // Liquidation retries open orders on its next pass.
                        let _ = publish_cancel(req, &mut order_pubs);
                    }
                }
                AeronCmd::BatchNewOrder(reqs) => {
                    for req in &reqs {
                        submit_local(req, &mut order_pubs);
                    }
                }
            }
            if oms_mode && (pending_priority.is_some() || !liq_cmd_rx.is_empty()) {
                break;
            }
        }
        idle.idle(did_work);
        if queue_metrics && metric_last.elapsed() >= std::time::Duration::from_secs(1) {
            let len = aeron_cmd_rx.len();
            tracing::warn!(
                "aeron_cmd queue: len={} max_len={} drained_per_s={}",
                len,
                metric_max_len,
                metric_drained,
            );
            metric_last = std::time::Instant::now();
            metric_drained = 0;
            metric_max_len = len;
        }
    }
}

/// A forwarded order refused before it could be described as a row.
fn count_forward_refusal_without_row(order_id: u64, reason: &str) {
    static COUNTER: std::sync::OnceLock<Arc<lightning_infra::metrics::Counter>> =
        std::sync::OnceLock::new();
    let counter = COUNTER.get_or_init(|| {
        lightning_infra::metrics::counter("oms_forward_refusals_without_row_total")
    });
    counter.inc();
    let n = counter.get();
    if n == 1 || n % 10_000 == 0 {
        tracing::warn!(
            order_id,
            reason,
            n,
            "forwarded order refused without a row (version mismatch?)"
        );
    }
}

/// The final ORDER_UPDATE of an order refused after it got its id, into a
/// fixed buffer (no heap on this thread).
fn encode_closed_order(
    order_id: u64,
    client_order_id: Option<lightning_model::ClientOrderId>,
    reason: OrderReason,
    buf: &mut [u8; lightning_transport::wire::ws_sbe::ORDER_UPDATE_MAX_LEN],
) -> usize {
    lightning_transport::wire::ws_sbe::encode_order_update_into(
        &lightning_transport::wire::ws_sbe::WsOrderUpdate {
            order_id,
            status: reason.status(),
            reason: Some(reason),
            client_order_id,
            filled_qty: 0.0,
            last_fill_price: 0.0,
            ts_ms: crate::runtime::now_ms() as u64,
            trade_id: 0,
        },
        buf,
    )
}

/// [`encode_closed_order`] as the owned frame a personal channel takes.
fn closed_order_frame(
    order_id: u64,
    client_order_id: Option<lightning_model::ClientOrderId>,
    reason: OrderReason,
) -> Vec<u8> {
    let mut buf = [0u8; lightning_transport::wire::ws_sbe::ORDER_UPDATE_MAX_LEN];
    let n = encode_closed_order(order_id, client_order_id, reason, &mut buf);
    buf[..n].to_vec()
}
