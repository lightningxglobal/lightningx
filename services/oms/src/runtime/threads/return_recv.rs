use super::*;

pub(crate) fn run_return_recv(
    oms_mode: bool,
    thread_name_recv: String,
    persist_pub: Arc<
        crossbeam_queue::ArrayQueue<lightning_transport::wire::persist_event::PersistFrame>,
    >,
    user_tx: Arc<crate::entry::rest::UserTxRegistry>,
    risk_engine: Arc<lightning_domain::risk::RiskEngine>,
    exchange_config_recv: Arc<crate::exchange_config::ExchangeConfig>,
    order_meta_cache: Arc<DashMap<u64, OrderRuntimeMeta>>,
    recv_cf_resp_pubs: std::collections::HashMap<
        u16,
        lightning_transport::aeron::aeron_transport::CounterForwardPublisher,
    >,
    mut order_update_sub: Option<DeskOrderUpdateSubscriber>,
    mut counter_forward_resp_sub: Option<
        lightning_transport::aeron::aeron_transport::CounterForwardSubscriber,
    >,
    desk_id: u64,
    oms_return_rx: Option<crossbeam_channel::Receiver<OmsReturnEvent>>,
    oms_user_locks: Option<Arc<[crate::gateway_link::UserLock]>>,
    desk_user_locks: Option<Arc<[crate::gateway_link::UserLock]>>,
    pending_meta: Arc<DashMap<u64, lightning_transport::OrderMeta>>,
    pending_orders: Arc<
        DashMap<u64, tokio::sync::oneshot::Sender<lightning_transport::OrderUpdateMsg>>,
    >,
    forward_origin_recv: Arc<DashMap<u64, u16>>,
    public_to_engine_recv: Arc<DashMap<u64, u64>>,
    engine_to_public_recv: Arc<DashMap<u64, u64>>,
    response_stream_id: i32,
    spin_tracer: Option<Arc<lightning_transport::tracer::ExchangeTracer>>,
) {
    if !oms_mode {
        pin_current_thread_to_core("DESK_RECV_CORE", &thread_name_recv);
    }
    // Frames are staged while user locks are held and published after
    // the burst (D12: never publish under a lock), in both modes.
    let persist_queue = persist_pub;
    // The conductors this thread drives stay driven while it spins on a
    // full persist queue.
    for client in [
        order_update_sub.as_ref().map(|sub| sub.client()),
        counter_forward_resp_sub.as_ref().map(|sub| sub.client()),
    ]
    .into_iter()
    .flatten()
    {
        drive_conductor_while_spinning(client);
    }
    let staged = SettlementStagedFrames::default();
    let persist_pub = &staged;
    let mut deferred_maker_fills: HashMap<u64, Vec<SettleTradeEntry>> = HashMap::new();
    let mut deferred_cancels: HashMap<u64, OrderUpdateMsg> = HashMap::new();
    let settle_maker = |entry| {
        process_db_cmd(
            DbCmd::BatchSettleTrade {
                entries: [entry; 64],
                count: 1,
            },
            &user_tx,
            &persist_pub,
            &risk_engine,
            &exchange_config_recv,
            &order_meta_cache,
        );
    };
    let mut idle = lightning_infra::idle::Idle::from_env(if oms_mode {
        "OMS_AERON_SPIN"
    } else {
        "DESK_SPIN"
    });
    let counter_forward_response_failures = AtomicU64::new(0);
    let mut counter_forward_resp_pubs = recv_cf_resp_pubs;
    // Accumulator for CANCELLED events observed in one poll burst.
    // Each entry carries the order id and its cumulative fill, looked
    // up via OrderRuntimeMeta when CANCELED arrives; flushing it only
    // publishes the terminal status — no PG SELECT/UPDATE.
    // (maker order id, price, qty, trade id); the trade id is None from
    // engines that predate it.
    let mut taker_executions: HashMap<u64, smallvec::SmallVec<[(u64, f64, f64, Option<u64>); 4]>> =
        HashMap::new();
    let mut cancel_batch: [CancelReleaseEntry; 64] = [CancelReleaseEntry {
        id: 0,
        user_id: 0,
        filled: 0.0,
        reason: OrderReason::UserCanceled,
    }; 64];
    let mut cancel_count: usize = 0;

    // Same pattern for ACCEPTED — flushed as one
    // DbCmd::BatchUpsertOrder (~11× faster than per-id INSERT;
    // see examples/bench_upsert_order).
    let mut accepted_batch: [OrderInsertEntry; 64] = [OrderInsertEntry {
        id: 0,
        user_id: 0,
        do_freeze: false,
        frame: PersistFrame::zero(),
    }; 64];
    let mut accepted_count: usize = 0;

    // Engine rejections of orders without placement metadata here,
    // published once per burst.
    let mut reject_batch: [RejectEntry; 64] = [RejectEntry {
        id: 0,
        user_id: 0,
        reason: OrderReason::EngineUnavailable,
    }; 64];
    let mut reject_count: usize = 0;
    // Hot-path warning counters: rate-limited to once per 10K.
    // At 400K conns the unrate-limited warns were costing ~1.7 s
    // of CPU per test inside the recv-spin critical section.
    let lost_order_updates = AtomicU64::new(0);
    let full_channels = AtomicU64::new(0);
    let mut sequence_fence = OrderUpdateFence::new();
    loop {
        let mut did_work = false;

        if let Some(sub) = &mut order_update_sub {
            sub.do_work();
        }
        if let Some(sub) = &mut counter_forward_resp_sub {
            sub.do_work();
        }
        while let Some(msg) = counter_forward_resp_sub.as_mut().and_then(|sub| sub.poll()) {
            did_work = true;
            if let CounterForwardMsg::WsFrame(frame) = msg {
                let user_id = frame.user_id;
                let public_order_id = frame.order_id;
                let len = frame.len;
                counter_forward_debug!(
                    "cf_ingress_ws_frame desk={} user={} public_order={} len={}",
                    desk_id,
                    user_id,
                    public_order_id,
                    len
                );
                if let Some(tx) = user_tx.get(user_id) {
                    let _ = tx.try_send((frame.payload().to_vec(), public_order_id));
                }
            }
        }

        let event = oms_return_rx.as_ref().and_then(|rx| rx.try_recv().ok());
        if oms_mode {
            idle.idle(event.is_some());
            if event.is_none() {
                continue;
            }
        }
        let received = match &event {
            Some(OmsReturnEvent::Order(_, ts)) => *ts,
            _ => 0,
        };
        let user_lock = event
            .as_ref()
            .zip(oms_user_locks.as_ref())
            .and_then(|(event, locks)| {
                let user_id = event.user_id();
                (user_id > 0).then(|| crate::gateway_link::user_state_lock(locks, user_id))
            });
        let mut process_returns = || {
            let _guard =
                user_lock.map(|lock| lock.state.lock().expect("OMS user state lock poisoned"));
            let mut private = match event {
                Some(OmsReturnEvent::Order(mut msg, _)) => {
                    // Recovery can retire an interrupted trigger that never reached the book.
                    if msg.kind() == Some(OrderUpdateKind::CancelRejected)
                        && msg.exact_reason == OrderReason::OrderNotLive.code()
                    {
                        let absent = OrderUpdateMsg::cancelled(msg.order_id, 0, msg.participant_id, 0.0, msg.timestamp);
                        if !oms_ignores_unconfirmed_cancel(&order_meta_cache, &risk_engine, &absent) {
                            msg = absent;
                        }
                    }
                    if oms_ignores_unconfirmed_cancel(&order_meta_cache, &risk_engine, &msg) {
                        // Older matchers reported a missing order as a zero-quantity cancel.
                        notify_cancel_rejected(&user_tx, msg.participant_id, msg.order_id, OrderReason::OrderNotLive);
                        did_work = true;
                        None
                    } else if oms_cancel_waits_for_fill(&order_meta_cache, &msg) {
                        deferred_cancels.insert(msg.order_id, msg);
                        did_work = true;
                        None
                    } else {
                        Some(msg)
                    }
                }
                Some(OmsReturnEvent::Trade(entry)) => {
                    did_work = true;
                    publish_matching_trade_event(&persist_pub, &entry);
                    if entry.maker_uid > 0 {
                        if pending_meta.contains_key(&(entry.maker_id as u64)) {
                            deferred_maker_fills
                                .entry(entry.maker_id as u64)
                                .or_default()
                                .push(entry);
                        } else {
                            settle_maker(entry);
                        }
                    }
                    let maker_id = entry.maker_id as u64;
                    if deferred_cancels
                        .get(&maker_id)
                        .is_some_and(|msg| !oms_cancel_waits_for_fill(&order_meta_cache, msg))
                    {
                        deferred_cancels.remove(&maker_id)
                    } else {
                        None
                    }
                }
                None => None,
            };
            let private_order_id = private.map(|msg| msg.order_id);
            let mut burst_messages = 0usize;
            // Process order updates — complete pending REST/WS requests.
            while let Some(msg) = if let Some(sub) = &mut order_update_sub {
                sub.poll()
            } else {
                private.take()
            } {
                did_work = true;
                // Single desk: a burst can be long; publish what it has staged
                // every few messages, between per-message locks, so staging
                // stays bounded and frames are not held back.
                burst_messages += 1;
                if !oms_mode && burst_messages % DESK_FLUSH_EVERY == 0 {
                    staged.flush(&persist_queue);
                }
                // Copy packed struct fields to locals to avoid misaligned refs.
                let sequence: u64 = msg.sequence;
                if oms_user_locks.is_none() && !sequence_fence.observe(msg.source(), sequence, desk_id) {
                    continue;
                }
                let order_id: u64 = msg.order_id;
                let client_order_id: u64 = msg.client_order_id;
                let participant_id: u64 = msg.participant_id;
                let fill_qty: f64 = msg.fill_qty;
                let fill_price: f64 = msg.fill_price;
                let update_ts: u64 = msg.timestamp;
                let Some(kind) = msg.kind() else {
                    tracing::warn!("order update with unknown kind {} dropped", { msg.kind });
                    continue;
                };
                if kind == OrderUpdateKind::CancelRejected {
                    let reason = OrderReason::from_code(msg.exact_reason).unwrap_or(OrderReason::SystemBusy);
                    notify_cancel_rejected(&user_tx, participant_id, order_id, reason);
                    continue;
                }
                // The engine publishes a boot close on every response stream.
                // OMS shards get only their own users from the dispatcher; a
                // single desk preloads every user's orders, so only the desk
                // that owns the user applies it (one release, one push).
                if !oms_mode
                    && msg.engine_cancel_reason().is_some()
                    && !lightning_domain::counter_shard::is_user_owned_by_desk(
                        participant_id as i64,
                        desk_id as u16,
                    )
                {
                    continue;
                }
                // Single desk: settle under the user's lock, which transfers
                // take too (OMS workers already hold it for the whole event).
                let _desk_guard = desk_user_locks
                    .as_deref()
                    .filter(|_| participant_id > 0)
                    .map(|locks| {
                        crate::gateway_link::user_state_lock(locks, participant_id as i64)
                            .state
                            .lock()
                            .unwrap_or_else(|poison| poison.into_inner())
                    });
                if kind == OrderUpdateKind::TakerExecution {
                    if pending_meta
                        .get(&order_id)
                        .is_some_and(|meta| meta.user_id == participant_id as i64)
                    {
                        let fills = taker_executions.entry(order_id).or_default();
                        if !fills
                            .iter()
                            .any(|(maker, _, _, _)| *maker == client_order_id)
                        {
                            fills.push((
                                client_order_id,
                                fill_price,
                                fill_qty,
                                msg.taker_trade_id(),
                            ));
                        }
                    }
                    continue;
                }
                let taker_fills = taker_executions.remove(&client_order_id);
                // Owner-filter: every desk subscribes to OrderUpdate via
                // Aeron fan-out, so without this check each desk re-runs
                // user_tx routing + persist publish + risk updates
                // for ALL orders — 4 desks = 4× duplicate work
                // and 4× write amplification into pg-writer/redis-writer.
                //
                // Skip if neither (a) the user has a live WS connection
                // on this desk, nor (b) a REST request is awaiting this
                // order_id locally, nor (c) this desk originated the
                // order (pending_meta still holds client_order_id).
                // Any one being true means "this is my order".
                let lookup_id_for_pending = if kind == OrderUpdateKind::Rejected {
                    client_order_id
                } else {
                    order_id
                };
                // REJECTED has order_id 0: its runtime meta is under the OMS id.
                let owned = (oms_mode && runtime_user_id(&order_meta_cache, lookup_id_for_pending) == participant_id as i64)
                || user_tx.get(participant_id as i64).is_some()
                || pending_orders.contains_key(&lookup_id_for_pending)
                || pending_meta.contains_key(&lookup_id_for_pending)
                || pending_meta.contains_key(&client_order_id)
                || forward_origin_recv.contains_key(&lookup_id_for_pending)
                || forward_origin_recv.contains_key(&client_order_id)
                // An accepted REST order still owns its cancel
                // response after the request waiter is gone.
                || (kind == OrderUpdateKind::Canceled
                    && fill_qty > 0.0
                    && runtime_user_id(&order_meta_cache, order_id)
                        == participant_id as i64
                    && participant_id != 0);
                if !owned {
                    audit_untracked_rejection(&persist_pub, oms_user_locks.is_some(), response_stream_id, &msg);
                    continue;
                }
                // if let Some(ref t) = spin_tracer { t.record(MS_AERON_UPDATE_RECV, client_order_id); }
                // For WS fast-path orders, pending_meta holds the order
                // details. On ACCEPTED we INSERT the DB row; on REJECTED/CANCELLED
                // we release the order's margin and drop the meta.
                // Cache user_id synchronously before removing from pending_meta
                // so the trade handler can resolve UIDs without any DB round-trip.
                //
                // REJECTED messages have order_id=0 (engine never assigned one);
                // use client_order_id (= desk's internal order_id) for the lookup.
                let lookup_id = if kind == OrderUpdateKind::Rejected {
                    client_order_id
                } else {
                    order_id
                };
                // Route to waiting REST request (pending_orders) if any.
                if let Some((_, tx)) = pending_orders.remove(&lookup_id) {
                    let _ = tx.send(msg);
                }
                if kind == OrderUpdateKind::Accepted {
                    remap_runtime_order_id(&order_meta_cache, client_order_id, order_id);
                    if let Some((_, ingress)) = forward_origin_recv.remove(&client_order_id) {
                        forward_origin_recv.insert(order_id, ingress);
                        public_to_engine_recv.insert(client_order_id, order_id);
                        engine_to_public_recv.insert(order_id, client_order_id);
                    }
                }
                let mut ws_meta = pending_meta
                    .remove(&lookup_id)
                    .or_else(|| {
                        if lookup_id == client_order_id {
                            None
                        } else {
                            pending_meta.remove(&client_order_id)
                        }
                    })
                    .map(|(_, m)| m);
                let mut first_reply_slot = ws_meta
                    .as_mut()
                    .and_then(|meta| meta.first_reply_slot.take());
                if let Some(slot) = &first_reply_slot {
                    use lightning_transport::trace;
                    if received != 0 {
                        trace::record_at(trace::MS_OMS_UPDATE_RECV, slot.trace_id(), received);
                    } else {
                        trace::record(trace::MS_OMS_UPDATE_RECV, slot.trace_id());
                    }
                }
                if let Some(meta_ref) = ws_meta.as_ref() {
                    if kind != OrderUpdateKind::Rejected {
                        // Pending_meta has the authoritative freeze_price:
                        // the price the order's margin was reserved at (see
                        // the entry paths). Overwrite the preliminary value
                        // stored at NewOrder/BatchNewOrder time so cancel
                        // releases use the right amount. side/symbol/qty
                        // unchanged.
                        remember_runtime_order(
                            meta_ref.terms.flags.margin_mode().expect("admitted order mode"),
                            &order_meta_cache,
                            order_id,
                            meta_ref.user_id,
                            meta_ref.freeze_price,
                            meta_ref.qty,
                            meta_ref.side,
                            meta_ref.symbol,
                            meta_ref.initial_margin_atoms,
                            meta_ref.terms.time_in_force,
                            meta_ref.client_order_id,
                        );
                        // remember_runtime_order always zeros liq_price_ticks;
                        // restore it so on_fill settles the user at the correct price.
                        if meta_ref.liq_price_ticks != 0 || meta_ref.terms.flags.reduce_only() {
                            if let Some(mut entry) = order_meta_cache.get_mut(&order_id) {
                                entry.liq_price_ticks = meta_ref.liq_price_ticks;
                                entry.reduce_only = meta_ref.terms.flags.reduce_only();
                            }
                        }
                    }
                }
                // The order's status and reason after this update. The engine
                // marks an IOC partial fill with remaining=0 (fills to settle,
                // no live remainder): it closes canceled / ioc_remainder.
                // Without placement metadata (e.g. after an OMS restart) the
                // runtime meta, preloaded from the order's row or recorded at
                // send time, has the time in force.
                let known_order = runtime_meta(&order_meta_cache, lookup_id);
                let time_in_force = match (&ws_meta, &known_order) {
                    (Some(m), _) => m.terms.time_in_force,
                    (None, Some(known)) => known.time_in_force,
                    (None, None) => TimeInForce::GTC,
                };
                // The engine's own cancel (a boot close) names its reason;
                // otherwise the reason this OMS noted when it sent the cancel.
                let requested_cancel = if kind == OrderUpdateKind::Canceled {
                    msg.engine_cancel_reason().or_else(|| {
                        runtime_meta(&order_meta_cache, order_id).and_then(|m| m.cancel_reason)
                    })
                } else {
                    None
                };
                let Some((status, reason)) = update_outcome(&msg, time_in_force, requested_cancel)
                else {
                    continue;
                };
                let ioc_closed =
                    kind == OrderUpdateKind::PartialFill && status == OrderStatus::Canceled;
                // The customer's view of this update (status / reason from
                // update_outcome, the order's client order id, cumulative fill).
                let ws_update = {
                    let client_order_id = ws_meta
                        .as_ref()
                        .and_then(|m| m.client_order_id)
                        .or_else(|| known_order.and_then(|k| k.client_order_id));
                    let filled_before = known_order.map_or(0.0, |k| k.filled);
                    let fill =
                        matches!(kind, OrderUpdateKind::PartialFill | OrderUpdateKind::Filled);
                    lightning_transport::wire::ws_sbe::WsOrderUpdate {
                        margin_mode: ws_meta.as_ref().and_then(|m| m.terms.flags.margin_mode())
                            .or_else(|| known_order.map(|m| m.margin_mode)),
                        order_id,
                        status,
                        reason,
                        client_order_id,
                        filled_qty: match kind {
                            _ if fill => filled_before + fill_qty,
                            OrderUpdateKind::Canceled => filled_before,
                            _ => 0.0,
                        },
                        last_fill_price: if fill { fill_price } else { 0.0 },
                        // Engine timestamps are Unix nanoseconds.
                        ts_ms: update_ts / 1_000_000,
                        // The last trade this fill update covers (0 when the
                        // engine sent no trade id).
                        trade_id: if fill {
                            taker_fills
                                .as_ref()
                                .and_then(|fills| fills.last())
                                .and_then(|f| f.3)
                                .unwrap_or(0)
                        } else {
                            0
                        },
                    }
                };
                // Fixed buffer: no heap here; only the personal channel takes
                // an owned frame.
                let mut frame_buf = [0u8; lightning_transport::wire::ws_sbe::ORDER_UPDATE_MAX_LEN];
                let mut frame_for = |order_id: u64| {
                    let update = lightning_transport::wire::ws_sbe::WsOrderUpdate {
                        order_id,
                        ..ws_update
                    };
                    let n = lightning_transport::wire::ws_sbe::encode_order_update_into(
                        &update,
                        &mut frame_buf,
                    );
                    frame_buf[..n].to_vec()
                };
                let audit_meta = ws_meta
                    .as_ref()
                    .map(|m| OrderRuntimeMeta {
                        user_id: m.user_id,
                        freeze_price: m.freeze_price,
                        quantity: m.qty,
                        filled: 0.0,
                        last_maker_trade_seq: None,
                        side: m.side,
                        symbol: m.symbol,
                        remaining_margin_atoms: m.initial_margin_atoms,
                        liq_price_ticks: m.liq_price_ticks,
                        cancel_reason: None,
                        recovered_pending_trigger: false,
                        margin_mode: m.terms.flags.margin_mode().expect("admitted order mode"),
                        reduce_only: m.terms.flags.reduce_only(),
                        time_in_force: m.terms.time_in_force,
                        client_order_id: m.client_order_id,
                    })
                    .or(known_order);
                publish_matching_order_event(&persist_pub, response_stream_id, &msg, kind, audit_meta.as_ref());
                let mut update_pushed = false;

                // For the client's place-order SLA, ACCEPTED is the
                // critical update. Send it before cache/persist batch
                // work below so persistence cannot sit in front of the
                // WS notification on the recv spin thread.
                if kind == OrderUpdateKind::Accepted {
                    // if let Some(ref t) = spin_tracer { t.record(MS_WS_UPDATE_SEND, client_order_id); }
                    let public_order_id = engine_to_public_recv
                        .get(&order_id)
                        .map(|e| *e.value())
                        .unwrap_or(order_id);
                    let upd = frame_for(public_order_id);
                    if let Some(ingress) = forward_origin_recv
                        .get(&order_id)
                        .map(|e| *e.value())
                        .or_else(|| {
                            forward_origin_recv
                                .get(&client_order_id)
                                .map(|e| *e.value())
                        })
                    {
                        counter_forward_debug!(
                            "cf_owner_accept desk={} ingress={} user={} engine_order={} public_order={}",
                            desk_id,
                            ingress,
                            participant_id,
                            order_id,
                            public_order_id
                        );
                        if let Some(frame) =
                            CounterForwardWsFrame::new(participant_id as i64, public_order_id, &upd)
                        {
                            if let Some(pub_) = counter_forward_resp_pubs.get_mut(&ingress) {
                                if pub_.publish_ws_frame(&frame).is_err() {
                                    log_counter_forward_publish_failure(
                                        &counter_forward_response_failures,
                                        "owner_accept_to_ingress",
                                    );
                                }
                            }
                        }
                    }
                    if let Some(slot) = first_reply_slot.take() {
                        slot.send((upd, client_order_id));
                    } else if let Some(tx) = user_tx.get(participant_id as i64) {
                        if tx.try_send((upd, client_order_id)).is_err() {
                            let n = full_channels.fetch_add(1, Ordering::Relaxed) + 1;
                            if n % 10_000 == 0 {
                                tracing::warn!(
                                    "personal channel full — order_update dropped (total: {n})"
                                );
                            }
                        }
                        // if let Some(ref t) = spin_tracer { t.record(MS_USER_TX_SENT, client_order_id); }
                    }
                    update_pushed = true;
                }

                if let Some(meta) = ws_meta.as_ref() {
                    if kind == OrderUpdateKind::Accepted {
                        // Accumulate into the batched-INSERT buffer.
                        // Flushed below as a single DbCmd::BatchUpsertOrder
                        // after the poll burst ends (~11× faster than
                        // per-id UpsertOrder; see bench_upsert_order).
                        if accepted_count >= 64 {
                            process_db_cmd(
                                DbCmd::BatchUpsertOrder {
                                    entries: accepted_batch,
                                    count: accepted_count as u8,
                                },
                                &user_tx,
                                &persist_pub,
                                &risk_engine,
                                &exchange_config_recv,
                                &order_meta_cache,
                            );
                            accepted_count = 0;
                        }
                        accepted_batch[accepted_count] = OrderInsertEntry {
                            id: order_id as i64,
                            user_id: meta.user_id,
                            do_freeze: true,
                            frame: order_upsert_frame(order_id, meta, status, reason, 0.0),
                        };
                        accepted_count += 1;
                    } else if matches!(kind, OrderUpdateKind::PartialFill | OrderUpdateKind::Filled)
                        || kind == OrderUpdateKind::Canceled
                    {
                        // The first engine event of an order that did not rest
                        // first (a taker filled on arrival, a GTC order partially
                        // filled on arrival, an IOC cancelled): no ACCEPTED came
                        // before it, so this is the order's whole row, already
                        // in its status.
                        let cumulative = if kind == OrderUpdateKind::Canceled {
                            0.0
                        } else {
                            fill_qty
                        };
                        publish_frame(
                            &persist_pub,
                            &order_upsert_frame(order_id, meta, status, reason, cumulative),
                        );
                    }
                    if kind == OrderUpdateKind::Rejected {
                        release_rejected_reservation(
                            client_order_id,
                            meta,
                            &risk_engine,
                            &persist_pub,
                            reason.unwrap_or(OrderReason::EngineUnavailable),
                        );
                    } else if kind == OrderUpdateKind::Canceled {
                        // A liquidation order reserved nothing to release.
                        if meta.initial_margin_atoms > 0 && meta.liq_price_ticks == 0 {
                            risk_engine
                                .release_order_margin(meta.user_id, meta.initial_margin_atoms);
                        }
                        // B1: if a liquidation IOC was CANCELLED (e.g. no
                        // liquidity), re-arm the account so run_risk_tick
                        // retries on the next tick.
                        if meta.liq_price_ticks != 0 {
                            risk_engine.rearm_liquidation(meta.user_id);
                        }
                    }
                } else {
                    // Subsequent updates to an order whose row already exists.
                    if kind == OrderUpdateKind::Canceled {
                        // Release futures margin reserved at order placement.
                        // Without runtime meta (e.g. order placed before this
                        // desk-server restart and not yet rehydrated) nothing
                        // is released here.
                        // This path handles GTC ACCEPTED→CANCELLED: pending_meta
                        // was consumed on ACCEPTED so ws_meta is None above.
                        if let Some(m) = runtime_meta(&order_meta_cache, order_id) {
                            if m.remaining_margin_atoms > 0 && m.liq_price_ticks == 0 {
                                risk_engine
                                    .release_order_margin(m.user_id, m.remaining_margin_atoms);
                            }
                        }
                        if let Some(frame) = crate::risk::risk_persist::risk_account_frame(
                            &risk_engine,
                            participant_id as i64,
                        ) {
                            publish_frame(&persist_pub, &frame);
                        }
                        let entry = CancelReleaseEntry {
                            user_id: participant_id as i64,
                            reason: reason.unwrap_or(OrderReason::UserCanceled),
                            ..cancel_release_entry(&order_meta_cache, order_id)
                        };
                        if cancel_count >= 64 {
                            publish_accepted_first(
                                &accepted_batch,
                                &mut accepted_count,
                                cancel_batch.iter().map(|e| e.id),
                                |cmd| {
                                    process_db_cmd(
                                        cmd,
                                        &user_tx,
                                        &persist_pub,
                                        &risk_engine,
                                        &exchange_config_recv,
                                        &order_meta_cache,
                                    )
                                },
                            );
                            process_db_cmd(
                                DbCmd::BatchCancelConfirmed {
                                    entries: cancel_batch,
                                    count: cancel_count as u8,
                                },
                                &user_tx,
                                &persist_pub,
                                &risk_engine,
                                &exchange_config_recv,
                                &order_meta_cache,
                            );
                            cancel_count = 0;
                        }
                        cancel_batch[cancel_count] = entry;
                        cancel_count += 1;
                    } else if kind == OrderUpdateKind::Rejected && known_order.is_none() {
                        // Rule: a row is owed only for an order this OMS placed
                        // or preloaded as live. One it never knew has no row
                        // here to close and nothing to describe a new one.
                        count_reject_without_meta(client_order_id, false);
                    } else if kind == OrderUpdateKind::Rejected {
                        // A rejected order without placement metadata here: its
                        // row is closed with the reason (REJECTED carries the
                        // OMS's id in client_order_id; order_id is 0).
                        count_reject_without_meta(client_order_id, true);
                        if reject_count >= 64 {
                            publish_accepted_first(
                                &accepted_batch,
                                &mut accepted_count,
                                reject_batch.iter().map(|e| e.id),
                                |cmd| {
                                    process_db_cmd(
                                        cmd,
                                        &user_tx,
                                        &persist_pub,
                                        &risk_engine,
                                        &exchange_config_recv,
                                        &order_meta_cache,
                                    )
                                },
                            );
                            process_db_cmd(
                                DbCmd::BatchRejectOrder {
                                    entries: reject_batch,
                                    count: reject_count as u8,
                                },
                                &user_tx,
                                &persist_pub,
                                &risk_engine,
                                &exchange_config_recv,
                                &order_meta_cache,
                            );
                            reject_count = 0;
                        }
                        reject_batch[reject_count] = RejectEntry {
                            id: client_order_id as i64,
                            user_id: participant_id as i64,
                            reason: reason.unwrap_or(OrderReason::EngineUnavailable),
                        };
                        reject_count += 1;
                    } else {
                        let previous = runtime_meta(&order_meta_cache, order_id)
                            .map_or(0.0, |order| order.filled);
                        publish_accepted_first(
                            &accepted_batch,
                            &mut accepted_count,
                            std::iter::once(order_id as i64),
                            |cmd| {
                                process_db_cmd(
                                    cmd,
                                    &user_tx,
                                    &persist_pub,
                                    &risk_engine,
                                    &exchange_config_recv,
                                    &order_meta_cache,
                                )
                            },
                        );
                        process_db_cmd(
                            DbCmd::UpdateStatus {
                                id: order_id as i64,
                                user_id: participant_id as i64,
                                filled: previous + fill_qty,
                                status,
                                reason,
                            },
                            &user_tx,
                            &persist_pub,
                            &risk_engine,
                            &exchange_config_recv,
                            &order_meta_cache,
                        );
                    }
                }

                if let Some(slot) = first_reply_slot {
                    // A REJECTED update has order_id 0: the order's id is the
                    // OMS id it was sent with. Status / reason as for every
                    // update, so an engine refusal with a canceled-range reason
                    // reads canceled here too.
                    let reply_order_id = if kind == OrderUpdateKind::Rejected {
                        client_order_id
                    } else {
                        order_id
                    };
                    slot.send((frame_for(reply_order_id), client_order_id));
                } else if !update_pushed {
                    // Push order_update to user's personal WS channel.
                    let user_id = participant_id as i64;
                    // if let Some(ref t) = spin_tracer { t.record(MS_WS_UPDATE_SEND, client_order_id); }
                    // Single DashMap lookup — was previously two (is_none() +
                    // if let Some()), each taking a shard lock.
                    let maybe_tx = user_tx.get(user_id);
                    if maybe_tx.is_none() {
                        // Rate-limited counter — at 400K conns this used to
                        // hit ~175K times/test, each `tracing::warn!` is
                        // ~10µs format + stderr lock → ~1.7s of pure log
                        // time on the recv-spin's critical path. Now we
                        // count and only print every 10K.
                        let n = lost_order_updates.fetch_add(1, Ordering::Relaxed) + 1;
                        if n % 10_000 == 0 {
                            tracing::warn!("no WS channel — order_update lost (total: {n})");
                        }
                    }
                    if let Some(tx) = maybe_tx {
                        let reply_order_id = if kind == OrderUpdateKind::Rejected {
                            client_order_id
                        } else {
                            order_id
                        };
                        let upd = frame_for(reply_order_id);
                        if let Some(ingress) = forward_origin_recv
                            .get(&order_id)
                            .map(|e| *e.value())
                            .or_else(|| {
                                forward_origin_recv
                                    .get(&client_order_id)
                                    .map(|e| *e.value())
                            })
                        {
                            let public_order_id = engine_to_public_recv
                                .get(&order_id)
                                .map(|e| *e.value())
                                .unwrap_or(client_order_id);
                            let upd = frame_for(public_order_id);
                            if let Some(frame) =
                                CounterForwardWsFrame::new(user_id, public_order_id, &upd)
                            {
                                if let Some(pub_) = counter_forward_resp_pubs.get_mut(&ingress) {
                                    if pub_.publish_ws_frame(&frame).is_err() {
                                        log_counter_forward_publish_failure(
                                            &counter_forward_response_failures,
                                            "owner_update_to_ingress_local_tx",
                                        );
                                    }
                                }
                            }
                        }
                        if tx.try_send((upd, 0)).is_err() {
                            let n = full_channels.fetch_add(1, Ordering::Relaxed) + 1;
                            if n % 10_000 == 0 {
                                tracing::warn!(
                                    "personal channel full — order_update dropped (total: {n})"
                                );
                            }
                        }
                    } else if let Some(ingress) = forward_origin_recv
                        .get(&order_id)
                        .map(|e| *e.value())
                        .or_else(|| {
                            forward_origin_recv
                                .get(&client_order_id)
                                .map(|e| *e.value())
                        })
                    {
                        let public_order_id = engine_to_public_recv
                            .get(&order_id)
                            .map(|e| *e.value())
                            .unwrap_or(client_order_id);
                        let upd = frame_for(public_order_id);
                        if let Some(frame) =
                            CounterForwardWsFrame::new(user_id, public_order_id, &upd)
                        {
                            if let Some(pub_) = counter_forward_resp_pubs.get_mut(&ingress) {
                                if pub_.publish_ws_frame(&frame).is_err() {
                                    log_counter_forward_publish_failure(
                                        &counter_forward_response_failures,
                                        "owner_update_to_ingress_no_local_tx",
                                    );
                                }
                            }
                        }
                    }
                }

                // Phase 2: update position state on every fill.
                // The user whose fill settled here; pushed once the terminal
                // release below has run too.
                let mut settled_user = None;
                if oms_mode
                    && matches!(
                        kind,
                        OrderUpdateKind::Accepted
                            | OrderUpdateKind::Canceled
                            | OrderUpdateKind::Rejected
                    )
                    && user_tx.channels(participant_id as i64)
                        & lightning_transport::gateway_link::oms_link::ACCOUNT
                        != 0
                {
                    settled_user = Some(participant_id as i64);
                }
                if kind == OrderUpdateKind::Filled || kind == OrderUpdateKind::PartialFill {
                    if let Some(meta) = runtime_meta(&order_meta_cache, order_id) {
                        settled_user = Some(meta.user_id);
                        // The single-desk lock above is keyed on the participant.
                        debug_assert!(
                            desk_user_locks.is_none() || meta.user_id == participant_id as i64
                        );
                        let sym_end = meta.symbol.iter().position(|&b| b == 0).unwrap_or(16);
                        let sym_str =
                            std::str::from_utf8(&meta.symbol[..sym_end]).unwrap_or("BTC_USDT");
                        // Listed: an order's symbol (entry rejects unlisted symbols; the boot preload refuses stored ones).
                        let rules =
                            lightning_domain::symbol_rules::SymbolRules::for_symbol(sym_str);
                        let fallback = [(0, fill_price, fill_qty, None)];
                        let fills = taker_fills
                            .as_deref()
                            .filter(|fills| {
                                fills
                                    .iter()
                                    .map(|(_, _, qty, _)| rules.quantity_to_lots(*qty).unwrap_or(0))
                                    .sum::<i64>()
                                    == rules.quantity_to_lots(fill_qty).unwrap_or(0)
                            })
                            .unwrap_or(&fallback);
                        if fills.first().is_some_and(|fill| fill.0 == 0) {
                            tracing::warn!(order_id, "taker execution details unavailable");
                        }
                        for &(maker_order_id, fill_price, fill_qty, trade_id) in fills {
                            let fp_ticks = (fill_price / rules.price_tick).round() as i64;
                            let fq_lots = rules.quantity_to_lots(fill_qty).unwrap_or(0);
                            if fq_lots <= 0 {
                                continue;
                            }
                            let notional = lightning_domain::risk::calc::calc_notional_atoms(
                                fp_ticks,
                                fq_lots,
                                rules.notional_scale,
                            );
                            // Liquidation orders have no reserved order_margin (the close
                            // side has no margin requirement). Pass 0 so on_fill does not
                            // deduct from order_margin that was never reserved.
                            if meta.liq_price_ticks != 0 {
                                if let Some(ref t) = spin_tracer {
                                    t.record(MS_LIQ_FILL_RECV, order_id);
                                }
                            }
                            let fill_margin = if meta.liq_price_ticks != 0 {
                                0
                            } else {
                                lightning_domain::risk::calc::calc_initial_margin_atoms(
                                    notional,
                                    rules.default_leverage,
                                )
                            };
                            // Only what this order still had reserved
                            // leaves order margin; on_fill_reserved takes
                            // the rest of the fill's margin from available.
                            let consumed = if meta.liq_price_ticks == 0 {
                                runtime_consume_fill_margin(
                                    &order_meta_cache,
                                    order_id,
                                    fill_qty,
                                    fill_margin,
                                )
                                .unwrap_or(0)
                            } else {
                                0
                            };
                            let previous = crate::risk::account_push::previous_side(
                                &user_tx,
                                &risk_engine,
                                meta.user_id,
                                &meta.symbol, meta.margin_mode,
                            );
                            let key = (meta.user_id, lightning_transport::wire::instruments::id_of(&meta.symbol), meta.margin_mode);
                            let realized = risk_engine.on_fill_for(
                                key,
                                meta.side,
                                fp_ticks,
                                fq_lots,
                                fill_margin,
                                consumed,
                                rules.notional_scale,
                                rules.default_leverage,
                                rules.maintenance_rate_bps,
                                meta.liq_price_ticks,
                            );
                            // S7: taker fee (liquidation orders pay
                            // none — their spread already funds the
                            // exchange).
                            let taker_fee = if meta.liq_price_ticks == 0 {
                                let (_, taker_rate_e6) = exchange_config_recv.fee_rates_e6(sym_str);
                                lightning_domain::risk::calc::fee_atoms_e6(notional, taker_rate_e6)
                            } else {
                                0
                            };
                            // The taker's side of the trade, and the trade
                            // row too (the maker's owner publishes the same
                            // row; pg-writer keeps one per (symbol, trade id)),
                            // so the row exists even if that owner lost the
                            // maker order. Without the engine's trade id there
                            // is no row key: none is invented, the fill row is
                            // skipped and counted.
                            let ts_ms = (update_ts / 1_000_000) as i64;
                            match trade_id {
                                Some(trade_id) => {
                                    let fill = fill_payload(
                                        meta.margin_mode, meta.symbol,
                                        trade_id,
                                        order_id as i64,
                                        meta.user_id,
                                        meta.side,
                                        lightning_model::Liquidity::Taker,
                                        fill_price,
                                        fill_qty,
                                        taker_fee,
                                        realized,
                                        ts_ms,
                                    );
                                    publish_frame(&persist_pub, &PersistFrame::fill_insert(fill));
                                    crate::risk::account_push::settled_fill(
                                        &user_tx,
                                        &risk_engine,
                                        meta.symbol,
                                        meta.margin_mode, previous,
                                        &fill,
                                    );
                                    if maker_order_id != 0 {
                                        publish_frame(
                                            &persist_pub,
                                            &PersistFrame::trade_insert_v2(trade_payload(
                                                &SettleTradeEntry {
                                                    sequence: trade_id,
                                                    taker_id: order_id as i64,
                                                    maker_id: maker_order_id as i64,
                                                    taker_uid: meta.user_id,
                                                    maker_uid: 0,
                                                    price: fill_price,
                                                    qty: fill_qty,
                                                    side: meta.side,
                                                    symbol: meta.symbol,
                                                },
                                                ts_ms,
                                            )),
                                        );
                                    }
                                }
                                None => count_fill_missing_trade_id(order_id),
                            }
                            if meta.reduce_only {
                                risk_engine.release_close(meta.user_id, order_id, Some(fq_lots));
                            }
                            risk_engine.charge_fee(meta.user_id, taker_fee);
                            // S1.3: persist the margin state this fill
                            // produced. Absolute-state frames (position
                            // row, account row, insurance fund) ride the
                            // same journaled persist stream as orders/
                            // trades — pg-writer applies them in the
                            // same exactly-once transaction.
                            for frame in crate::risk::risk_persist::margin_state_frames_for(
                                &risk_engine, key,
                            ) {
                                publish_frame(&persist_pub, &frame);
                            }
                        }
                    }
                }

                // A forwarded order's ingress desk holds the user's socket. The
                // terminal step below forgets the route, so look it up now.
                let forward_to = settled_user.and_then(|_| {
                    let ingress = forward_origin_recv
                        .get(&order_id)
                        .map(|e| *e.value())
                        .or_else(|| {
                            forward_origin_recv
                                .get(&client_order_id)
                                .map(|e| *e.value())
                        })?;
                    let public_order_id = engine_to_public_recv
                        .get(&order_id)
                        .map(|e| *e.value())
                        .unwrap_or(client_order_id);
                    Some((ingress, public_order_id))
                });

                if status.is_terminal() {
                    if let Some(meta) = audit_meta.filter(|m| m.liq_price_ticks != 0) {
                        let id = if order_id != 0 { order_id } else { client_order_id };
                        if let Some(delta) = risk_engine.finish_insured_ioc(meta.user_id, id) {
                            publish_frame(&persist_pub, &PersistFrame::insurance_settlement(id, delta));
                        }
                    }
                    if reason == Some(OrderReason::IocRemainder) {
                        if let Some(meta) = audit_meta.filter(|m| m.liq_price_ticks != 0) {
                            let side = match meta.side {
                                Side::Buy => lightning_domain::risk::PositionSide::Short,
                                Side::Sell => lightning_domain::risk::PositionSide::Long,
                            };
                            let forced_id = if order_id != 0 { order_id } else { client_order_id };
                            if let Some(symbol) = lightning_transport::unpack_str16(&meta.symbol) {
                                let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(symbol);
                                let filled = if ws_update.filled_qty == 0.0 {
                                    Ok(0)
                                } else {
                                    rules.quantity_to_lots(ws_update.filled_qty)
                                };
                                if let (Ok(ordered), Ok(filled)) = (rules.quantity_to_lots(meta.quantity), filled) {
                                    let key = (meta.user_id, lightning_transport::wire::instruments::id_of(&meta.symbol), meta.margin_mode);
                                    risk_engine.record_remainder_for(
                                        key, side,
                                        lightning_domain::risk::LiquidationRemainder {
                                            order_id: forced_id, qty_lots: ordered - filled,
                                        },
                                    );
                                    // The liquidator learns the remainder from the persist stream.
                                    for frame in crate::risk::risk_persist::margin_state_frames_for(
                                        &risk_engine, key,
                                    ) {
                                        publish_frame(&persist_pub, &frame);
                                    }
                                }
                            }
                            risk_engine.rearm_liquidation(meta.user_id);
                        }
                    }
                    if kind == OrderUpdateKind::Filled || ioc_closed {
                        if let Some(meta) = runtime_meta(&order_meta_cache, order_id) {
                            // Liquidation orders reserved nothing; their fills
                            // consume nothing either.
                            if meta.remaining_margin_atoms > 0 && meta.liq_price_ticks == 0 {
                                risk_engine.release_order_margin(
                                    meta.user_id,
                                    meta.remaining_margin_atoms,
                                );
                                if let Some(frame) = crate::risk::risk_persist::risk_account_frame(
                                    &risk_engine,
                                    meta.user_id,
                                ) {
                                    publish_frame(&persist_pub, &frame);
                                }
                            }
                        }
                    }
                    forward_origin_recv.remove(&order_id);
                    forward_origin_recv.remove(&client_order_id);
                    if let Some((_, public_order_id)) = engine_to_public_recv.remove(&order_id) {
                        public_to_engine_recv.remove(&public_order_id);
                    }
                    if let Some((_, engine_order_id)) =
                        public_to_engine_recv.remove(&client_order_id)
                    {
                        engine_to_public_recv.remove(&engine_order_id);
                    }
                    if let Some(meta) = audit_meta.filter(|m| m.reduce_only) {
                        risk_engine.release_close(meta.user_id, client_order_id, None);
                        if order_id != client_order_id {
                            risk_engine.release_close(meta.user_id, order_id, None);
                        }
                    }
                    remove_runtime_order(&order_meta_cache, order_id, client_order_id);
                }
                if let Some(user_id) = settled_user {
                    match forward_to {
                        None => {
                            crate::risk::account_push::push_stored(&user_tx, &risk_engine, user_id)
                        }
                        // Read and encode the account once for both sockets.
                        Some((ingress, public_order_id)) => {
                            if let Some(account) =
                                crate::risk::account_push::stored_frame(&risk_engine, user_id)
                            {
                                if let Some(frame) =
                                    CounterForwardWsFrame::new(user_id, public_order_id, &account)
                                    && let Some(pub_) = counter_forward_resp_pubs.get_mut(&ingress)
                                    && pub_.publish_ws_frame(&frame).is_err()
                                {
                                    log_counter_forward_publish_failure(
                                        &counter_forward_response_failures,
                                        "owner_account_to_ingress",
                                    );
                                }
                                crate::risk::account_push::send_frame(&user_tx, user_id, account);
                            }
                        }
                    }
                }
            }

            // Settle batch lives on aeron-recv-public — nothing to flush here.

            // Flush per-burst ACCEPTED accumulator as one batched
            // multi-row INSERT + grouped freeze UPDATE. Cuts work for
            // an MM 20-id place cycle from 40 round-trips (2 per id)
            // to ~3 total.
            if accepted_count > 0 {
                process_db_cmd(
                    DbCmd::BatchUpsertOrder {
                        entries: accepted_batch,
                        count: accepted_count as u8,
                    },
                    &user_tx,
                    &persist_pub,
                    &risk_engine,
                    &exchange_config_recv,
                    &order_meta_cache,
                );
                accepted_count = 0;
            }

            // Flush the per-burst rejection accumulator.
            if reject_count > 0 {
                process_db_cmd(
                    DbCmd::BatchRejectOrder {
                        entries: reject_batch,
                        count: reject_count as u8,
                    },
                    &user_tx,
                    &persist_pub,
                    &risk_engine,
                    &exchange_config_recv,
                    &order_meta_cache,
                );
                reject_count = 0;
            }

            // Flush the per-burst CANCELLED accumulator as one batched
            // DB cmd. Cuts DB work for an MM 20-id cancel cycle from
            // 60 round-trips (3 per id) to ~3 total.
            if cancel_count > 0 {
                process_db_cmd(
                    DbCmd::BatchCancelConfirmed {
                        entries: cancel_batch,
                        count: cancel_count as u8,
                    },
                    &user_tx,
                    &persist_pub,
                    &risk_engine,
                    &exchange_config_recv,
                    &order_meta_cache,
                );
                cancel_count = 0;
            }

            if let Some(order_id) = private_order_id
                && !pending_meta.contains_key(&order_id)
                && let Some(entries) = deferred_maker_fills.remove(&order_id)
            {
                for entry in entries {
                    settle_maker(entry);
                }
            }
        };
        if oms_mode {
            {
                let _output = user_lock
                    .map(|lock| lock.replies.lock().expect("OMS user reply lock poisoned"));
                lightning_transport::gateway_link::ws_reply::with_reply_backpressure(
                    process_returns,
                );
            }
        } else {
            process_returns();
        }
        staged.flush(&persist_queue);

        if !oms_mode {
            idle.idle(did_work);
        }
    }
}

/// Messages a single-desk burst handles between flushes of its staged frames.
const DESK_FLUSH_EVERY: usize = 64;

/// Publishes the burst's collected ACCEPTED inserts now if any of `ids`
/// is among them. An order's insert frame must go out before any later
/// frame for it (fill, cancel, rejection): redis-writer ignores an update
/// for an order it does not hold yet, and the late insert would then put a
/// closed order back into the open-order sets. Each order is handled by
/// one return thread, so publish order here is the order consumers see.
fn publish_accepted_first(
    batch: &[OrderInsertEntry; 64],
    count: &mut usize,
    mut ids: impl Iterator<Item = i64>,
    publish: impl FnOnce(DbCmd),
) {
    let pending = &batch[..*count];
    if !pending.is_empty() && ids.any(|id| pending.iter().any(|e| e.id == id)) {
        publish(DbCmd::BatchUpsertOrder {
            entries: *batch,
            count: *count as u8,
        });
        *count = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn batch_of(ids: &[i64]) -> ([OrderInsertEntry; 64], usize) {
        let mut batch = [OrderInsertEntry {
            id: 0,
            user_id: 7,
            do_freeze: true,
            frame: PersistFrame::zero(),
        }; 64];
        for (slot, &id) in batch.iter_mut().zip(ids) {
            slot.id = id;
            slot.frame = order_fill_frame(id as u64, 0, 0.0, OrderStatus::Open, None);
            // The row frame of an accepted order.
            slot.frame.kind = PersistKind::OrderUpsertV2 as u8;
        }
        (batch, ids.len())
    }

    /// An order accepted and filled in one poll burst: its insert must be
    /// published before the fill, or redis-writer drops the fill (no hash
    /// yet) and the late insert re-adds a closed order to the open sets.
    #[test]
    fn accepted_insert_goes_out_before_a_later_frame_for_the_same_order() {
        let persist = std::sync::Arc::new(crossbeam_queue::ArrayQueue::new(8));
        let risk = std::sync::Arc::new(lightning_domain::risk::RiskEngine::new());
        let (batch, mut count) = batch_of(&[11, 12]);

        // A frame for an order not in the batch leaves the batch alone.
        let publish = |cmd| process_db_cmd_for_test(cmd, &persist, &risk);
        publish_accepted_first(&batch, &mut count, [99].into_iter(), publish);
        assert_eq!((count, persist.len()), (2, 0));

        publish_accepted_first(&batch, &mut count, [12].into_iter(), publish);
        assert_eq!(count, 0, "the batch went out");
        process_db_cmd_for_test(
            DbCmd::UpdateStatus {
                id: 12,
                user_id: 7,
                filled: 0.01,
                status: OrderStatus::PartiallyFilled,
                reason: None,
            },
            &persist,
            &risk,
        );

        let frames: Vec<PersistFrame> = std::iter::from_fn(|| persist.pop()).collect();
        let order: Vec<(u8, i64)> = frames
            .iter()
            .filter(|f| f.kind().is_some_and(PersistKind::is_lossless))
            .map(|f| {
                (
                    f.kind,
                    i64::from_ne_bytes(f.payload[..8].try_into().unwrap()),
                )
            })
            .collect();
        let (upsert, fill) = (
            PersistKind::OrderUpsertV2 as u8,
            PersistKind::OrderFillV3 as u8,
        );
        assert_eq!(order, vec![(upsert, 11), (upsert, 12), (fill, 12)]);
    }

    /// A rejection of an order this thread holds no metadata for closes its
    /// row under the OMS id (REJECTED carries it in client_order_id).
    #[test]
    fn reject_batch_closes_rows_with_their_reasons() {
        let persist = std::sync::Arc::new(crossbeam_queue::ArrayQueue::new(8));
        let risk = std::sync::Arc::new(lightning_domain::risk::RiskEngine::new());
        let mut entries = [RejectEntry {
            id: 0,
            user_id: 0,
            reason: OrderReason::EngineUnavailable,
        }; 64];
        entries[0] = RejectEntry {
            id: 21,
            user_id: 0,
            reason: OrderReason::PriceOutOfBand,
        };
        entries[1] = RejectEntry {
            id: 22,
            user_id: 0,
            reason: OrderReason::FokNotFilled,
        };
        process_db_cmd_for_test(
            DbCmd::BatchRejectOrder { entries, count: 2 },
            &persist,
            &risk,
        );
        let got: Vec<(i64, u8, u8)> = std::iter::from_fn(|| persist.pop())
            .map(|f| f.as_order_fill().expect("a fill frame"))
            .map(|p| (p.id, p.status, p.reason))
            .collect();
        assert_eq!(got, vec![(21, 6, 28), (22, 5, 4)]);
    }

    fn process_db_cmd_for_test(
        cmd: DbCmd,
        persist: &std::sync::Arc<crossbeam_queue::ArrayQueue<PersistFrame>>,
        risk: &std::sync::Arc<lightning_domain::risk::RiskEngine>,
    ) {
        process_db_cmd(
            cmd,
            &crate::entry::rest::UserTxRegistry::new(),
            persist,
            risk,
            &crate::exchange_config::ExchangeConfig::new(),
            &DashMap::new(),
        );
    }
}

/// An engine REJECTED for an order whose placement metadata is gone:
/// `known` = the OMS still knew the order (its row is closed), otherwise
/// nothing is published.
fn count_reject_without_meta(order_id: u64, known: bool) {
    use std::sync::OnceLock;
    static KNOWN: OnceLock<Arc<lightning_infra::metrics::Counter>> = OnceLock::new();
    static UNKNOWN: OnceLock<Arc<lightning_infra::metrics::Counter>> = OnceLock::new();
    let (counter, what) = if known {
        (
            KNOWN.get_or_init(|| {
                lightning_infra::metrics::counter("oms_rejects_without_meta_total")
            }),
            "row closed",
        )
    } else {
        (
            UNKNOWN.get_or_init(|| {
                lightning_infra::metrics::counter("oms_rejects_unknown_order_total")
            }),
            "no row published",
        )
    };
    counter.inc();
    let n = counter.get();
    if n == 1 || n % 10_000 == 0 {
        tracing::warn!(
            order_id,
            n,
            "engine reject without placement metadata: {what}"
        );
    }
}
