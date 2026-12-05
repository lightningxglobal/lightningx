use super::*;

pub(crate) fn run_return_recv(
    oms_mode: bool,
    thread_name_recv: String,
    persist_pub: Arc<crossbeam_queue::ArrayQueue<lightning_transport::wire::persist_event::PersistFrame>>,
    public_market_data_enabled: bool,
    account_cache: Arc<DashMap<i64, std::collections::HashMap<String, lightning_domain::money::AccountBalance>>>,
    user_tx: Arc<crate::entry::rest::UserTxRegistry>,
    vwap_cache: Arc<DashMap<(i64, String), crate::entry::rest::VwapStats>>,
    risk_engine: Arc<lightning_domain::risk::RiskEngine>,
    exchange_config_recv: Arc<crate::exchange_config::ExchangeConfig>,
    order_meta_cache: Arc<DashMap<u64, OrderRuntimeMeta>>,
    recv_cf_resp_pubs: std::collections::HashMap<u16, lightning_transport::aeron::aeron_transport::CounterForwardPublisher>,
    mut order_update_sub: Option<DeskOrderUpdateSubscriber>,
    mut counter_forward_resp_sub: Option<lightning_transport::aeron::aeron_transport::CounterForwardSubscriber>,
    desk_id: u64,
    oms_return_rx: Option<crossbeam_channel::Receiver<OmsReturnEvent>>,
    oms_user_locks: Option<Arc<[crate::gateway_link::UserLock]>>,
    desk_user_locks: Option<Arc<[crate::gateway_link::UserLock]>>,
    pending_meta: Arc<DashMap<u64, lightning_transport::OrderMeta>>,
    pending_orders: Arc<DashMap<u64, tokio::sync::oneshot::Sender<lightning_transport::OrderUpdateMsg>>>,
    forward_origin_recv: Arc<DashMap<u64, u16>>,
    public_to_engine_recv: Arc<DashMap<u64, u64>>,
    engine_to_public_recv: Arc<DashMap<u64, u64>>,
    response_stream_id: i32,
    spin_tracer: Option<Arc<lightning_transport::tracer::ExchangeTracer>>,
) {
    if !oms_mode {
        pin_current_thread_to_core("DESK_RECV_CORE", &thread_name_recv);
    }
    let persist_queue = persist_pub;
    let staged = StagedPersistFrames::default();
    let persist_pub = if oms_mode {
        ReturnPersist::Oms(&staged)
    } else {
        ReturnPersist::Desk(&persist_queue)
    };
    let mut deferred_maker_fills: HashMap<u64, Vec<SettleTradeEntry>> = HashMap::new();
    let mut deferred_cancels: HashMap<u64, OrderUpdateMsg> = HashMap::new();
    let settle_maker = |entry| {
        process_db_cmd(
            DbCmd::BatchSettleTrade {
                entries: [entry; 64],
                count: 1,
                wallet: if public_market_data_enabled { TradeWallet::MakerOnly } else { TradeWallet::Disabled },
            },
            &account_cache, &user_tx, &persist_pub, &vwap_cache, &risk_engine,
            &exchange_config_recv, &order_meta_cache,
        );
    };
    let mut idle = lightning_infra::idle::Idle::from_env(if oms_mode { "OMS_AERON_SPIN" } else { "DESK_SPIN" });
    let counter_forward_response_failures = AtomicU64::new(0);
    let mut counter_forward_resp_pubs = recv_cf_resp_pubs;
    // Accumulator for CANCELLED events observed in one poll burst.
    // PR5b: each entry carries the fully-resolved (user_id,
    // asset, release_amount), looked up via OrderRuntimeMeta
    // when CANCELED arrives. DB worker becomes pure cache-mutate
    // + publish — no PG SELECT/UPDATE.
    let mut taker_executions: HashMap<u64, smallvec::SmallVec<[(u64, f64, f64); 4]>> =
        HashMap::new();
    let mut cancel_batch: [CancelReleaseEntry; 64] = [CancelReleaseEntry {
        id: 0, filled: 0.0, user_id: 0, asset: [0; 16], release_amount: 0.0,
    }; 64];
    let mut cancel_count: usize = 0;

    // Same pattern for ACCEPTED — flushed as one
    // DbCmd::BatchUpsertOrder (~11× faster than per-id INSERT;
    // see examples/bench_upsert_order).
    let mut accepted_batch: [OrderInsertEntry; 64] = [OrderInsertEntry {
        id: 0, user_id: 0, symbol: [0; 16], side: 0,
        order_type: [0; 16], price: 0.0, qty: 0.0, filled: 0.0,
        status: 0, freeze_price: 0.0, do_freeze: false,
        client_order_id: [0; 32],
    }; 64];
    let mut accepted_count: usize = 0;

    // FILLED / REJECTED rows deleted in one DELETE…ANY per burst
    // (~9× faster locally; see examples/bench_delete_order).
    let mut delete_batch: [i64; 64] = [0; 64];
    let mut delete_count: usize = 0;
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
        let user_lock = event.as_ref().zip(oms_user_locks.as_ref())
            .and_then(|(event, locks)| {
                let user_id = event.user_id();
                (user_id > 0).then(|| crate::gateway_link::user_state_lock(locks, user_id))
            });
        let mut process_returns = || {
        let _guard = user_lock.map(|lock| lock.state.lock().expect("OMS user state lock poisoned"));
        let mut private = match event {
            Some(OmsReturnEvent::Order(msg)) => {
                if oms_cancel_waits_for_fill(&order_meta_cache, &msg) {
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
                        deferred_maker_fills.entry(entry.maker_id as u64)
                            .or_default().push(entry);
                    } else {
                        settle_maker(entry);
                    }
                }
                let maker_id = entry.maker_id as u64;
                if deferred_cancels.get(&maker_id)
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
        // Process order updates — complete pending REST/WS requests.
        while let Some(msg) = if let Some(sub) = &mut order_update_sub {
            sub.poll()
        } else {
            private.take()
        } {
            did_work = true;
            use lightning_transport::order_update_kind;
            // Copy packed struct fields to locals to avoid misaligned refs.
            let sequence: u64 = msg.sequence;
            if oms_user_locks.is_none() && !sequence_fence.observe(sequence, desk_id) {
                continue;
            }
            let order_id: u64 = msg.order_id;
            let client_order_id: u64 = msg.client_order_id;
            let participant_id: u64 = msg.participant_id;
            let fill_qty: f64 = msg.fill_qty;
            let fill_price: f64 = msg.fill_price;
            let remaining_qty: f64 = msg.remaining_qty;
            let update_ts: u64 = msg.timestamp;
            let kind: u8 = msg.kind;
            // Single desk: settle under the user's lock, which transfers
            // take too (OMS workers already hold it for the whole event).
            let _desk_guard = desk_user_locks.as_deref()
                .filter(|_| participant_id > 0)
                .map(|locks| crate::gateway_link::user_state_lock(locks, participant_id as i64)
                    .state.lock().unwrap_or_else(|poison| poison.into_inner()));
            if kind == order_update_kind::TAKER_EXECUTION {
                if pending_meta.get(&order_id)
                    .is_some_and(|meta| meta.user_id == participant_id as i64)
                {
                    let fills = taker_executions.entry(order_id).or_default();
                    if !fills.iter().any(|(maker, _, _)| *maker == client_order_id) {
                        fills.push((client_order_id, fill_price, fill_qty));
                    }
                }
                continue;
            }
            let taker_fills = taker_executions.remove(&client_order_id);
            // The engine marks an IOC partial fill with remaining=0:
            // it has fills to settle but no live remainder in the book.
            let terminal_ioc_partial = kind == order_update_kind::PARTIAL_FILL
                && remaining_qty <= 0.0;
            // Owner-filter: every desk subscribes to OrderUpdate via
            // Aeron fan-out, so without this check each desk re-runs
            // user_tx routing + persist publish + account_cache
            // mutate for ALL orders — 4 desks = 4× duplicate work
            // and 4× write amplification into pg-writer/redis-writer.
            //
            // Skip if neither (a) the user has a live WS connection
            // on this desk, nor (b) a REST request is awaiting this
            // order_id locally, nor (c) this desk originated the
            // order (pending_meta still holds client_order_id).
            // Any one being true means "this is my order".
            let lookup_id_for_pending = if kind == order_update_kind::REJECTED {
                client_order_id
            } else {
                order_id
            };
            let owned = (oms_mode && runtime_user_id(&order_meta_cache, order_id) == participant_id as i64)
                || user_tx.get(participant_id as i64).is_some()
                || pending_orders.contains_key(&lookup_id_for_pending)
                || pending_meta.contains_key(&lookup_id_for_pending)
                || pending_meta.contains_key(&client_order_id)
                || forward_origin_recv.contains_key(&lookup_id_for_pending)
                || forward_origin_recv.contains_key(&client_order_id)
                // An accepted REST order still owns its cancel
                // response after the request waiter is gone.
                || (kind == order_update_kind::CANCELLED
                    && fill_qty > 0.0
                    && runtime_user_id(&order_meta_cache, order_id)
                        == participant_id as i64
                    && participant_id != 0);
            if !owned {
                continue;
            }
            // if let Some(ref t) = spin_tracer { t.record(MS_AERON_UPDATE_RECV, client_order_id); }
            // For WS fast-path orders, pending_meta holds the order
            // details. On ACCEPTED we INSERT the DB row + freeze funds.
            // On REJECTED/CANCELLED we just drop the meta (no freeze happened).
            // Cache user_id synchronously before removing from pending_meta
            // so the trade handler can resolve UIDs without any DB round-trip.
            //
            // REJECTED messages have order_id=0 (engine never assigned one);
            // use client_order_id (= desk's internal order_id) for the lookup.
            let lookup_id = if kind == order_update_kind::REJECTED { client_order_id } else { order_id };
            // Route to waiting REST request (pending_orders) if any.
            if let Some((_, tx)) = pending_orders.remove(&lookup_id) {
                let _ = tx.send(msg);
            }
            if kind == order_update_kind::ACCEPTED {
                remap_runtime_order_id(
                    &order_meta_cache,
                    client_order_id,
                    order_id,
                );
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
            if let Some(meta_ref) = ws_meta.as_ref() {
                if kind != order_update_kind::REJECTED {
                    // Pending_meta has the authoritative freeze_price
                    // (best_opposing for markets, limit price for buys,
                    // 0 for sells). Overwrite the preliminary value
                    // stored at NewOrder/BatchNewOrder time so cancel
                    // releases use the right amount. side/symbol/qty
                    // unchanged.
                    remember_runtime_order(
                        &order_meta_cache,
                        order_id,
                        meta_ref.user_id,
                        meta_ref.freeze_price,
                        meta_ref.qty,
                        meta_ref.side,
                        meta_ref.symbol,
                        meta_ref.initial_margin_atoms,
                    );
                    // remember_runtime_order always zeros liq_price_ticks;
                    // restore it so on_fill settles the user at the correct price.
                    if meta_ref.liq_price_ticks != 0 {
                        if let Some(mut entry) = order_meta_cache.get_mut(&order_id) {
                            entry.liq_price_ticks = meta_ref.liq_price_ticks;
                        }
                    }
                }
            }
            // client_order_id is only available on the first event (ACCEPTED).
            let ws_client_oid = ws_meta.as_ref().map(|m| m.client_order_id.as_str());
            if let Some(meta) = ws_meta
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
                })
                .or_else(|| runtime_meta(&order_meta_cache, order_id))
            {
                publish_matching_order_event(
                    &persist_pub,
                    sequence,
                    response_stream_id,
                    kind,
                    order_id,
                    client_order_id,
                    participant_id,
                    fill_price,
                    fill_qty,
                    remaining_qty,
                    update_ts,
                    &meta,
                );
            }
            let mut update_pushed = false;

            // For the client's place-order SLA, ACCEPTED is the
            // critical update. Send it before cache/persist batch
            // work below so persistence cannot sit in front of the
            // WS notification on the recv spin thread.
            if kind == order_update_kind::ACCEPTED {
                // if let Some(ref t) = spin_tracer { t.record(MS_WS_UPDATE_SEND, client_order_id); }
                let ts = msg.timestamp;
                let public_order_id = engine_to_public_recv
                    .get(&order_id)
                    .map(|e| *e.value())
                    .unwrap_or(order_id);
                let upd = lightning_transport::wire::ws_sbe::encode_order_update(
                    public_order_id, 0, lightning_transport::wire::ws_sbe::WS_STATUS_OPEN,
                    fill_qty, fill_price, ts,
                );
                if let Some(ingress) = forward_origin_recv
                    .get(&order_id)
                    .map(|e| *e.value())
                    .or_else(|| forward_origin_recv.get(&client_order_id).map(|e| *e.value()))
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
                            tracing::warn!("personal channel full — order_update dropped (total: {n})");
                        }
                    }
                    // if let Some(ref t) = spin_tracer { t.record(MS_USER_TX_SENT, client_order_id); }
                }
                update_pushed = true;
            }

            if let Some(meta) = ws_meta.as_ref() {
                if kind == order_update_kind::ACCEPTED {
                    // Accumulate into the batched-INSERT buffer.
                    // Flushed below as a single DbCmd::BatchUpsertOrder
                    // after the poll burst ends (~11× faster than
                    // per-id UpsertOrder; see bench_upsert_order).
                    if accepted_count >= 64 {
                        process_db_cmd(DbCmd::BatchUpsertOrder {
                                entries: accepted_batch,
                                count: accepted_count as u8,
                            }, &account_cache, &user_tx, &persist_pub, &vwap_cache, &risk_engine, &exchange_config_recv, &order_meta_cache);
                        accepted_count = 0;
                    }
                    accepted_batch[accepted_count] = OrderInsertEntry {
                        id:              order_id as i64,
                        user_id:         meta.user_id,
                        symbol:          meta.symbol,
                        side:            meta.side,
                        order_type:      meta.order_type,
                        price:           meta.price.unwrap_or(0.0),
                        qty:             meta.qty,
                        filled:          0.0,
                        status:          DbOrderStatus::Pending.as_u8(),
                        freeze_price:    meta.freeze_price,
                        do_freeze:       true,
                        client_order_id: db_cmd::str_bytes(ws_client_oid.unwrap_or("")),
                    };
                    accepted_count += 1;
                } else if matches!(kind, order_update_kind::PARTIAL_FILL | order_update_kind::FILLED)
                    || kind == order_update_kind::CANCELLED
                {
                    let status = if terminal_ioc_partial {
                        DbOrderStatus::Canceled
                    } else {
                        db_status_from_update_kind(kind)
                    };
                    let cumulative = if kind == order_update_kind::CANCELLED {
                        0.0
                    } else {
                        fill_qty
                    };
                    process_db_cmd(DbCmd::UpsertOrder {
                        id:              order_id as i64,
                        user_id:         meta.user_id,
                        symbol:          meta.symbol,
                        side:            meta.side,
                        order_type:      meta.order_type,
                        price:           meta.price.unwrap_or(0.0),
                        qty:             meta.qty,
                        filled:          cumulative,
                        status:          status.as_u8(),
                        freeze_price:    meta.freeze_price,
                        do_freeze:       false,
                        client_order_id: db_cmd::str_bytes(ws_client_oid.unwrap_or("")),
                    }, &account_cache, &user_tx, &persist_pub, &vwap_cache, &risk_engine, &exchange_config_recv, &order_meta_cache);
                }
                if kind == order_update_kind::REJECTED {
                    release_rejected_reservation(client_order_id, meta, &account_cache, &risk_engine, &user_tx, &persist_pub);
                } else if kind == order_update_kind::CANCELLED {
                    if meta.initial_margin_atoms > 0 {
                        risk_engine.release_order_margin(meta.user_id, meta.initial_margin_atoms);
                    }
                    // B1: if a liquidation IOC was CANCELLED (e.g. no
                    // liquidity), re-arm the account to LiquidationPending
                    // so run_risk_tick retries on the next tick.
                    if meta.liq_price_ticks != 0 {
                        risk_engine.set_account_status_if(
                            meta.user_id,
                            lightning_domain::risk::RiskStatus::Liquidating,
                            lightning_domain::risk::RiskStatus::LiquidationPending,
                        );
                    }
                    process_db_cmd(DbCmd::ReleaseReservation {
                        user_id: meta.user_id,
                        symbol: meta.symbol,
                        margin_atoms: meta.initial_margin_atoms,
                    }, &account_cache, &user_tx, &persist_pub, &vwap_cache, &risk_engine, &exchange_config_recv, &order_meta_cache);
                }
            } else {
                // Subsequent updates to an order whose row already exists.
                if kind == order_update_kind::CANCELLED {
                    // PR5b: resolve (user_id, asset, release_amount)
                    // from runtime meta — was a PG SELECT in the DB
                    // worker before. Skip the entry if we have no
                    // meta (e.g. order placed before this desk-server
                    // restart and not yet rehydrated) — falling
                    // through is safe; the order simply won't have
                    // funds released by this path, but cache state
                    // remains correct because no freeze happened on
                    // our side either.
                    //
                    // Release futures margin reserved at order placement.
                    // This path handles GTC ACCEPTED→CANCELLED: pending_meta
                    // was consumed on ACCEPTED so ws_meta is None above.
                    if let Some(m) = runtime_meta(&order_meta_cache, order_id) {
                        if m.remaining_margin_atoms > 0 {
                            risk_engine.release_order_margin(
                                m.user_id,
                                m.remaining_margin_atoms,
                            );
                        }
                    }
                    if let Some(frame) = crate::risk::risk_persist::risk_account_frame(
                        &risk_engine, participant_id as i64,
                    ) {
                        publish_frame(&persist_pub, &frame);
                    }
                    let entry = runtime_meta(&order_meta_cache, order_id)
                        .and_then(|m| {
                            if m.remaining_margin_atoms <= 0 {
                                return Some(CancelReleaseEntry {
                                    id: order_id as i64,
                                    filled: m.filled,
                                    user_id: m.user_id,
                                    asset: [0; 16],
                                    release_amount: 0.0,
                                });
                            }
                            let sym_end = m.symbol.iter().position(|&b| b == 0).unwrap_or(16);
                            let symbol = std::str::from_utf8(&m.symbol[..sym_end]).ok()?;
                            let (_, quote) = symbol.split_once('_')?;
                            let asset_str = quote;
                            let amount = AmountAtoms::from_atoms(
                                m.remaining_margin_atoms,
                            )
                            .to_f64();
                            let mut asset_bytes = [0u8; 16];
                            let ab = asset_str.as_bytes();
                            let n = ab.len().min(16);
                            asset_bytes[..n].copy_from_slice(&ab[..n]);
                            Some(CancelReleaseEntry {
                                id: order_id as i64,
                                filled: m.filled,
                                user_id: m.user_id,
                                asset: asset_bytes,
                                release_amount: amount,
                            })
                        })
                        .unwrap_or(CancelReleaseEntry {
                            id: order_id as i64,
                            filled: 0.0,
                            user_id: 0,
                            asset: [0; 16],
                            release_amount: 0.0,
                        });
                    if cancel_count >= 64 {
                        process_db_cmd(DbCmd::BatchCancelConfirmed {
                                entries: cancel_batch,
                                count: cancel_count as u8,
                            }, &account_cache, &user_tx, &persist_pub, &vwap_cache, &risk_engine, &exchange_config_recv, &order_meta_cache);
                        cancel_count = 0;
                    }
                    cancel_batch[cancel_count] = entry;
                    cancel_count += 1;
                } else if kind == order_update_kind::REJECTED {
                    // Batched DELETE for rejected orders without placement metadata.
                    if delete_count >= 64 {
                        process_db_cmd(DbCmd::BatchDeleteOrder {
                                ids: delete_batch,
                                count: delete_count as u8,
                            }, &account_cache, &user_tx, &persist_pub, &vwap_cache, &risk_engine, &exchange_config_recv, &order_meta_cache);
                        delete_count = 0;
                    }
                    delete_batch[delete_count] = order_id as i64;
                    delete_count += 1;
                } else {
                    let status = if terminal_ioc_partial {
                        DbOrderStatus::Canceled
                    } else {
                        db_status_from_update_kind(kind)
                    };
                    let previous = runtime_meta(&order_meta_cache, order_id)
                        .map_or(0.0, |order| order.filled);
                    process_db_cmd(DbCmd::UpdateStatus {
                        id:     order_id as i64,
                        status: status.as_u8(),
                        filled: previous + fill_qty,
                    }, &account_cache, &user_tx, &persist_pub, &vwap_cache, &risk_engine, &exchange_config_recv, &order_meta_cache);
                }
            }

            if let Some(slot) = first_reply_slot {
                let (reply_order_id, status) = if kind == order_update_kind::REJECTED {
                    (client_order_id, lightning_transport::wire::ws_sbe::WS_STATUS_REJECTED)
                } else if terminal_ioc_partial {
                    (order_id, lightning_transport::wire::ws_sbe::WS_STATUS_CANCELED)
                } else {
                    (order_id, lightning_transport::wire::ws_sbe::ws_status_byte_from_str(
                        ws_status_from_update_kind(kind).as_str(),
                    ))
                };
                let frame = lightning_transport::wire::ws_sbe::encode_order_update(
                    reply_order_id, 0, status, fill_qty, fill_price, update_ts,
                );
                slot.send((frame, client_order_id));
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
                    let status_byte = if terminal_ioc_partial {
                        lightning_transport::wire::ws_sbe::WS_STATUS_CANCELED
                    } else {
                        lightning_transport::wire::ws_sbe::ws_status_byte_from_str(
                            ws_status_from_update_kind(kind).as_str(),
                        )
                    };
                    let ts = msg.timestamp;
                    let upd = lightning_transport::wire::ws_sbe::encode_order_update(
                        order_id, 0, status_byte, fill_qty, fill_price, ts,
                    );
                    if let Some(ingress) = forward_origin_recv
                        .get(&order_id)
                        .map(|e| *e.value())
                        .or_else(|| forward_origin_recv.get(&client_order_id).map(|e| *e.value()))
                    {
                        let public_order_id = engine_to_public_recv
                            .get(&order_id)
                            .map(|e| *e.value())
                            .unwrap_or(client_order_id);
                        let upd = lightning_transport::wire::ws_sbe::encode_order_update(
                            public_order_id, 0, status_byte, fill_qty, fill_price, ts,
                        );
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
                            tracing::warn!("personal channel full — order_update dropped (total: {n})");
                        }
                    }
                } else if let Some(ingress) = forward_origin_recv
                    .get(&order_id)
                    .map(|e| *e.value())
                    .or_else(|| forward_origin_recv.get(&client_order_id).map(|e| *e.value()))
                {
                    let status_byte = if terminal_ioc_partial {
                        lightning_transport::wire::ws_sbe::WS_STATUS_CANCELED
                    } else {
                        lightning_transport::wire::ws_sbe::ws_status_byte_from_str(
                            ws_status_from_update_kind(kind).as_str(),
                        )
                    };
                    let ts = msg.timestamp;
                    let public_order_id = engine_to_public_recv
                        .get(&order_id)
                        .map(|e| *e.value())
                        .unwrap_or(client_order_id);
                    let upd = lightning_transport::wire::ws_sbe::encode_order_update(
                        public_order_id, 0, status_byte, fill_qty, fill_price, ts,
                    );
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
            if kind == order_update_kind::FILLED
                || kind == order_update_kind::PARTIAL_FILL
            {
                if let Some(meta) = runtime_meta(&order_meta_cache, order_id) {
                    // The single-desk lock above is keyed on the participant.
                    debug_assert!(desk_user_locks.is_none() || meta.user_id == participant_id as i64);
                    let sym_end =
                        meta.symbol.iter().position(|&b| b == 0).unwrap_or(16);
                    let sym_str = std::str::from_utf8(&meta.symbol[..sym_end])
                        .unwrap_or("BTC_USDT");
                    let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(sym_str);
                    let fallback = [(0, fill_price, fill_qty)];
                    let fills = taker_fills.as_deref().filter(|fills| {
                        fills.iter().map(|(_, _, qty)| rules.quantity_to_lots(*qty).unwrap_or(0)).sum::<i64>()
                            == rules.quantity_to_lots(fill_qty).unwrap_or(0)
                    }).unwrap_or(&fallback);
                    if fills.first().is_some_and(|fill| fill.0 == 0) {
                        tracing::warn!(order_id, "taker execution details unavailable");
                    }
                    for &(maker_order_id, fill_price, fill_qty) in fills {
                        let fp_ticks = (fill_price / rules.price_tick).round() as i64;
                        let fq_lots = rules.quantity_to_lots(fill_qty).unwrap_or(0);
                        if fq_lots <= 0 { continue; }
                            let notional =
                                lightning_domain::risk::calc::calc_notional_atoms(
                                    fp_ticks, fq_lots, rules.notional_scale,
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
                                    notional, rules.default_leverage,
                                )
                            };
                            if meta.liq_price_ticks == 0 {
                                runtime_consume_fill_margin(
                                    &order_meta_cache,
                                    order_id,
                                    fill_qty,
                                    fill_margin,
                                );
                            }
                            let realized = risk_engine.on_fill(
                                meta.user_id,
                                meta.symbol,
                                meta.side,
                                fp_ticks,
                                fq_lots,
                                fill_margin,
                                rules.notional_scale,
                                rules.default_leverage,
                                rules.maintenance_rate_bps,
                                meta.liq_price_ticks,
                            );
                            if maker_order_id != 0 {
                                publish_trade_side_pnl(
                                    &persist_pub, client_order_id as i64, maker_order_id as i64,
                                    meta.side, client_order_id as i64, realized,
                                );
                            }
                            if meta.liq_price_ticks == 0 {
                                let sym_end = meta
                                    .symbol
                                    .iter()
                                    .position(|&b| b == 0)
                                    .unwrap_or(16);
                                let symbol = std::str::from_utf8(
                                    &meta.symbol[..sym_end],
                                )
                                .unwrap_or("BTC_USDT");
                                let (_, quote) =
                                    symbol.split_once('_').unwrap_or(("BTC", "USDT"));
                                release_and_publish_frozen(
                                    &account_cache,
                                    &persist_pub,
                                    meta.user_id,
                                    quote,
                                    fill_margin,
                                );
                            }
                            // S7: taker fee (liquidation orders pay
                            // none — their spread already funds the
                            // exchange).
                            if meta.liq_price_ticks == 0 {
                                let (_, taker_bps) = exchange_config_recv.fee_bps(sym_str);
                                let fill_notional =
                                    lightning_domain::risk::calc::calc_notional_atoms(
                                        fp_ticks, fq_lots, rules.notional_scale,
                                    );
                                risk_engine.charge_fee(
                                    meta.user_id,
                                    lightning_domain::risk::calc::fee_atoms(
                                        fill_notional, taker_bps,
                                    ),
                                );
                            }
                        // S1.3: persist the margin state this fill
                        // produced. Absolute-state frames (position
                        // row, account row, insurance fund) ride the
                        // same journaled persist stream as orders/
                        // trades — pg-writer applies them in the
                        // same exactly-once transaction.
                        for frame in
                            crate::risk::risk_persist::margin_state_frames(
                                &risk_engine,
                                meta.user_id,
                                &meta.symbol,
                            )
                        {
                            publish_frame(&persist_pub, &frame);
                        }
                        if oms_mode && public_market_data_enabled {
                            apply_oms_wallet_fill(
                                &account_cache, &user_tx, &persist_pub, &vwap_cache,
                                meta.user_id, sym_str, meta.side, fill_price, fill_qty,
                            );
                        }
                    }
                }
            }

            if kind == order_update_kind::FILLED
                || terminal_ioc_partial
                || kind == order_update_kind::CANCELLED
                || kind == order_update_kind::REJECTED
            {
                if kind == order_update_kind::FILLED || terminal_ioc_partial {
                    if let Some(meta) = runtime_meta(&order_meta_cache, order_id) {
                        if meta.remaining_margin_atoms > 0 {
                            risk_engine.release_order_margin(
                                meta.user_id,
                                meta.remaining_margin_atoms,
                            );
                            let sym_end = meta
                                .symbol
                                .iter()
                                .position(|&b| b == 0)
                                .unwrap_or(16);
                            let symbol = std::str::from_utf8(
                                &meta.symbol[..sym_end],
                            )
                            .unwrap_or("BTC_USDT");
                            let (_, quote) =
                                symbol.split_once('_').unwrap_or(("BTC", "USDT"));
                            release_and_publish_frozen(
                                &account_cache,
                                &persist_pub,
                                meta.user_id,
                                quote,
                                meta.remaining_margin_atoms,
                            );
                            if let Some(frame) = crate::risk::risk_persist::risk_account_frame(
                                &risk_engine, meta.user_id,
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
                if let Some((_, engine_order_id)) = public_to_engine_recv.remove(&client_order_id) {
                    engine_to_public_recv.remove(&engine_order_id);
                }
                remove_runtime_order(&order_meta_cache, order_id, client_order_id);
            }
        }

        // Settle batch lives on aeron-recv-public — nothing to flush here.

        // Flush per-burst ACCEPTED accumulator as one batched
        // multi-row INSERT + grouped freeze UPDATE. Cuts work for
        // an MM 20-id place cycle from 40 round-trips (2 per id)
        // to ~3 total.
        if accepted_count > 0 {
            process_db_cmd(DbCmd::BatchUpsertOrder {
                    entries: accepted_batch,
                    count: accepted_count as u8,
                }, &account_cache, &user_tx, &persist_pub, &vwap_cache, &risk_engine, &exchange_config_recv, &order_meta_cache);
            accepted_count = 0;
        }

        // Flush per-burst FILLED/REJECTED DELETE accumulator.
        // ~9× faster than per-id DELETE (examples/bench_delete_order).
        if delete_count > 0 {
            process_db_cmd(DbCmd::BatchDeleteOrder {
                    ids: delete_batch,
                    count: delete_count as u8,
                }, &account_cache, &user_tx, &persist_pub, &vwap_cache, &risk_engine, &exchange_config_recv, &order_meta_cache);
            delete_count = 0;
        }

        // Flush the per-burst CANCELLED accumulator as one batched
        // DB cmd. Cuts DB work for an MM 20-id cancel cycle from
        // 60 round-trips (3 per id) to ~3 total.
        if cancel_count > 0 {
            process_db_cmd(DbCmd::BatchCancelConfirmed {
                    entries: cancel_batch,
                    count: cancel_count as u8,
                }, &account_cache, &user_tx, &persist_pub, &vwap_cache, &risk_engine, &exchange_config_recv, &order_meta_cache);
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
                let _output = user_lock.map(|lock| lock.replies.lock().expect("OMS user reply lock poisoned"));
                lightning_transport::gateway_link::ws_reply::with_reply_backpressure(process_returns);
            }
            staged.flush(&persist_queue);
        } else {
            process_returns();
        }

        if !oms_mode {
            idle.idle(did_work);
        }
    }
}
