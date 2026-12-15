use super::*;

pub(super) async fn ws_place_order(
    input: PlaceOrderInput,
    session: &mut WsSession,
    state: &AppState,
    personal_tx: &WsReplySender,
    user_lock: Option<&crate::gateway_link::UserLock>,
    mut admissions: Option<&mut crate::entry::admissions::Admissions>,
) -> Option<Vec<u8>> {
    // The order's created_at: when the OMS received it.
    let received_ms = crate::runtime::now_ms();
    let Some(user_id) = session.user_id else {
        return Some(ws_sbe::encode_auth_error("not authenticated"));
    };
    // Every refusal below comes before an order id: ORDER_REJECTED with
    // the reason and the client order id when that one was valid.
    let early_coid = input.client_order_id().ok().flatten();
    if state
        .rate_limiter
        .try_consume(user_id, crate::entry::rate_limit::OpClass::Place)
        .is_err()
    {
        return order_rejected(OrderReason::RateLimited, early_coid);
    }
    let is_local_owner = is_user_owned_by_this_desk(state, user_id);

    let order =
        match crate::entry::order_input::check_order(&input, lightning_model::OrderSource::ApiWs) {
            Ok(order) => order,
            Err((reason, coid)) => return order_rejected(reason, coid),
        };
    let client_order_id = order.client_order_id;
    let reject = |reason| order_rejected(reason, client_order_id);
    // Client order id dedupe (split worker only; single-desk WS has
    // none): the same order again answers with the original order id,
    // other content under the id is a duplicate.
    let content = crate::entry::admissions::OrderContent::of(&input.symbol, &order);
    if let (Some(admissions), Some(coid)) = (admissions.as_deref(), client_order_id) {
        use crate::entry::admissions::Seen;
        match admissions.seen(user_id, coid, &content) {
            Seen::New => {}
            Seen::Same(order_id) => {
                let coid_number = coid.as_str().parse().unwrap_or(0);
                return Some(ws_sbe::encode_order_submitted(
                    order_id,
                    coid_number,
                    unix_now(),
                ));
            }
            Seen::Different => return reject(OrderReason::DuplicateClientOrderId),
        }
    }
    let (symbol, side) = (input.symbol, input.side);
    let fixed_shape = order.shape;
    let engine_side = order.side;
    let terms = order.terms;
    let tif = terms.time_in_force;
    let qty = order.qty.to_f64();

    // Listed: check_order above rejected unlisted symbols.
    let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(&symbol);

    // Market orders are converted to protected IOC limits. The risk
    // price covers every visible level needed by the requested size;
    // insufficient visible depth is rejected instead of under-reserving.
    let (order_price_ticks, margin_price_ticks) = match fixed_shape.price_ticks {
        Some(limit_ticks) => {
            // A sell can execute immediately above its limit, so use at
            // least the current best bid when calculating notional.
            let best_bid_ticks = if engine_side == Side::Sell {
                best_opposing_from_depth(state, &symbol, &side)
                    .and_then(|p| rules.price_to_ticks(p).ok())
            } else {
                None
            };
            (limit_ticks, limit_ticks.max(best_bid_ticks.unwrap_or(0)))
        }
        None => {
            let Some((best_ticks, protection_ticks)) = market_price_band_ticks(
                state,
                &symbol,
                engine_side,
                fixed_shape.quantity_lots,
                rules,
            ) else {
                // Not enough visible depth to price a market order's margin.
                return reject(OrderReason::PriceOutOfBand);
            };
            let margin_ticks = if engine_side == Side::Buy {
                protection_ticks
            } else {
                best_ticks
            };
            (protection_ticks, margin_ticks)
        }
    };
    let freeze_price_val = rules.ticks_to_price(margin_price_ticks);
    // The price sent to the engine: the limit, or a market order's cap.
    let sent_price = rules.ticks_to_price(order_price_ticks);

    // ── Aeron fast path: skip DB + freeze in critical path ──────────────
    // Order ID assigned atomically; DB INSERT + fund freeze happen
    // in the Aeron event loop after the engine confirms ACCEPTED.
    let aeron_cmd_tx = &state.aeron_cmd_tx;
    use lightning_transport::tracer::MS_WS_ORDER_RECV;
    use lightning_transport::wire::sbe::NewOrderRequest as SbeNewOrder;
    use lightning_transport::{AeronCmd, OrderMeta};

    // PERF DIAG (off by default): sample ~1/256 PlaceOrders per-section timing.
    // Enable via WS_PLACE_PROFILE=1 env on desk-server.
    let dbg = ws_place_profile_enabled();
    let t0 = if dbg {
        Some(std::time::Instant::now())
    } else {
        None
    };

    // Reject unknown symbols immediately — before sending order_submitted —
    // so clients don't track phantom orders waiting for a response that
    // arrives as order_rejected after the pending entry is gone.
    if !state.valid_symbols.is_empty() && !state.valid_symbols.contains(&symbol) {
        return reject(OrderReason::InvalidSymbol);
    }
    if let Err(reason) = state.catalog.check(
        &symbol, fixed_shape.price_ticks, fixed_shape.quantity_lots, false,
    ) {
        return reject(reason);
    }
    if state.exchange_config.is_halted(&symbol) {
        return reject(OrderReason::InstrumentNotTrading);
    }

    // Futures margin model: freeze initial_margin (notional / leverage) in USDT.
    let effective_price_ticks = margin_price_ticks;

    let initial_margin_atoms = if effective_price_ticks > 0 {
        let notional_atoms = lightning_domain::risk::calc::calc_notional_atoms(
            effective_price_ticks,
            fixed_shape.quantity_lots,
            rules.notional_scale,
        );
        lightning_domain::risk::calc::calc_initial_margin_atoms(
            notional_atoms,
            rules.default_leverage,
        )
    } else {
        0
    };

    if initial_margin_atoms <= 0 {
        // A margin that rounds to nothing: the order is too small.
        return reject(OrderReason::BelowMinNotional);
    }

    if !is_local_owner {
        let Some(counter_forward_tx) = &state.counter_forward_tx else {
            tracing::warn!("{}", wrong_counter_shard_message(user_id, state.desk_id));
            return reject(OrderReason::SystemBusy);
        };
        // D12: refuse before the id while the persist queue is near
        // full (no id, no row). No `.await` from here to the enqueue.
        if !crate::runtime::persist_admits(state.persist_pub.as_deref()) {
            return reject(OrderReason::SystemBusy);
        }
        let owner_desk_id = owner_shard_for_user_id(user_id);
        let order_id = state.next_order_id.fetch_add(1, Ordering::Relaxed);
        let mut sym_bytes = [0u8; 16];
        let sb = symbol.as_bytes();
        sym_bytes[..sb.len().min(16)].copy_from_slice(&sb[..sb.len().min(16)]);
        if let Some(ref t) = state.tracer {
            t.record_sym(MS_WS_ORDER_RECV, order_id, &sym_bytes);
        }
        let sbe_req = SbeNewOrder {
            client_order_id: order_id,
            participant_id: user_id as u64,
            price_ticks: order_price_ticks,
            quantity_lots: fixed_shape.quantity_lots,
            side: lightning_transport::side_to_wire(engine_side),
            time_in_force: lightning_transport::tif_to_wire(tif),
            response_stream_id:
                lightning_transport::aeron::aeron_channels::order_update_stream_for_desk(
                    owner_desk_id,
                ),
            reduce_only: 0,
            _pad: [0; 9],
            symbol: sym_bytes,
        };
        let meta = CounterForwardOrderMeta::new(
            user_id,
            sym_bytes,
            lightning_transport::side_to_wire(engine_side),
            terms,
            received_ms,
            Some(sent_price),
            qty,
            freeze_price_val,
            initial_margin_atoms,
            client_order_id.as_ref(),
        );
        let msg = CounterForwardMsg::NewOrder(CounterForwardNewOrder::new(
            state.desk_id,
            sbe_req,
            meta,
        ));
        if counter_forward_tx.push(msg).is_err() {
            // The order has an id: its row records the refusal (D7).
            // Nothing was reserved here; the owner reserves.
            use crate::runtime::PersistSink;
            if let Some(meta) = crate::runtime::order_meta_from_forward(meta, engine_side) {
                let staged = crate::runtime::StagedPersistFrames::default();
                staged.enqueue(crate::runtime::order_upsert_frame(
                    order_id,
                    &meta,
                    OrderStatus::Rejected,
                    Some(lightning_model::OrderReason::SystemBusy),
                    0.0,
                ));
                crate::runtime::publish_owed(state.persist_pub.as_deref(), staged).await;
            }
            return Some(ws_sbe::encode_order_update(&ws_sbe::WsOrderUpdate {
                order_id,
                status: OrderStatus::Rejected,
                reason: Some(OrderReason::SystemBusy),
                client_order_id,
                filled_qty: 0.0,
                last_fill_price: 0.0,
                ts_ms: now_ms(),
                trade_id: 0,
            }));
        }
        return if ws_inline_order_submitted_enabled() {
            Some(ws_sbe::encode_order_submitted(
                order_id,
                order_id,
                unix_now(),
            ))
        } else {
            None
        };
    }

    let t_pre_freeze = if t0.is_some() {
        Some(std::time::Instant::now())
    } else {
        None
    };
    // Position / open-interest caps (both O(1); 0 in rules = disabled).
    let sym16 = lightning_transport::pack_str16(&symbol);
    if let Err(reason) = state.risk_engine.check_position_limit(
        user_id,
        lightning_transport::wire::instruments::id_of(&sym16),
        fixed_shape.quantity_lots,
        rules.max_position_lots,
    ) {
        return reject(reason);
    }
    if let Err(reason) = state.risk_engine.check_symbol_oi_limit(
        lightning_transport::wire::instruments::id_of(&sym16),
        fixed_shape.quantity_lots,
        rules.max_symbol_oi_lots,
    ) {
        return reject(reason);
    }
    let order_notional = lightning_domain::risk::calc::calc_notional_atoms(
        margin_price_ticks,
        fixed_shape.quantity_lots,
        rules.notional_scale,
    );
    if let Err(reason) = state.risk_engine.check_leverage_tier(
        user_id,
        lightning_transport::wire::instruments::id_of(&sym16),
        order_notional,
        rules.notional_scale,
        state.risk_tiers.as_slice(),
        rules.default_leverage,
    ) {
        return reject(reason);
    }
    // Reserve output capacity before submitting the command. A slow
    // writer can pause this socket without blocking Aeron response handling.
    let Some(first_reply_slot) = personal_tx.clone().reserve_owned().await else {
        return reject(OrderReason::SystemBusy);
    };
    let trace_id = session.trace_id;
    let first_reply_slot = first_reply_slot.with_trace_id(trace_id);
    // D12: refuse before the id and the reservation while the persist
    // queue is near full (no id, no row). Checked after the last
    // `.await` before the enqueue, as the headroom proof requires.
    if !crate::runtime::persist_admits(state.persist_pub.as_deref()) {
        return reject(OrderReason::SystemBusy);
    }
    // Frames owed by this admission are staged under the locks and
    // published after they are released (D12).
    let staged = crate::runtime::StagedPersistFrames::default();
    // The id of the order once it reached the engine queue.
    let admitted = std::cell::Cell::new(None);
    let admit = || {
        let _guard = user_lock.map(|lock| {
            lock.state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
        });
        if let Err(reason) = state
            .risk_engine
            .check_and_reserve_margin(user_id, initial_margin_atoms)
        {
            return reject(reason);
        }

        let t_post_freeze = if t0.is_some() {
            Some(std::time::Instant::now())
        } else {
            None
        };

        let order_id = state.next_order_id.fetch_add(1, Ordering::Relaxed);
        // Build sym_bytes first so the tracer checkpoint carries the symbol.
        let mut sym_bytes = [0u8; 16];
        let sb = symbol.as_bytes();
        sym_bytes[..sb.len().min(16)].copy_from_slice(&sb[..sb.len().min(16)]);
        if let Some(ref t) = state.tracer {
            t.record_sym(MS_WS_ORDER_RECV, order_id, &sym_bytes);
        }

        let sbe_req = SbeNewOrder {
            client_order_id: order_id,
            participant_id: user_id as u64,
            price_ticks: order_price_ticks,
            quantity_lots: fixed_shape.quantity_lots,
            side: lightning_transport::side_to_wire(engine_side),
            time_in_force: lightning_transport::tif_to_wire(tif),
            response_stream_id: state.response_stream_id,
            reduce_only: 0,
            _pad: [0; 9],
            symbol: sym_bytes,
        }
        .with_trace_id(trace_id);

        state.pending_meta.insert(
            order_id,
            OrderMeta {
                user_id,
                symbol: sym_bytes,
                side: engine_side,
                terms,
                created_at_ms: received_ms,
                parent_order_id: None,
                price: Some(sent_price),
                qty,
                client_order_id,
                freeze_price: freeze_price_val,
                initial_margin_atoms,
                first_reply_slot: Some(first_reply_slot),
                liq_price_ticks: 0,
            },
        );

        let queue_too_deep = aeron_cmd_latency_cap()
            .map(|cap| aeron_cmd_tx.len() >= cap)
            .unwrap_or(false);
        if queue_too_deep || aeron_cmd_tx.push(AeronCmd::NewOrder(sbe_req)).is_err() {
            // ArrayQueue full — apply backpressure to the client. The
            // order has an id: release it and record the refusal (D7).
            if let Some((_, meta)) = state.pending_meta.remove(&order_id) {
                crate::runtime::release_rejected_reservation(
                    order_id,
                    &meta,
                    &state.risk_engine,
                    &staged,
                    lightning_model::OrderReason::SystemBusy,
                );
            }
            // The order has an id and a row: it is closed, not refused.
            return Some(ws_sbe::encode_order_update(&ws_sbe::WsOrderUpdate {
                order_id,
                status: OrderStatus::Rejected,
                reason: Some(OrderReason::SystemBusy),
                client_order_id,
                filled_qty: 0.0,
                last_fill_price: 0.0,
                ts_ms: now_ms(),
                trade_id: 0,
            }));
        }
        admitted.set(Some(order_id));
        // if let Some(ref t) = state.tracer {
        //     t.record_sym(MS_CMD_RING_PUSHED, order_id, &sym_bytes);
        // }
        let t_post_aeron = if t0.is_some() {
            Some(std::time::Instant::now())
        } else {
            None
        };

        let reply = if ws_inline_order_submitted_enabled() {
            Some(ws_sbe::encode_order_submitted(
                order_id,
                order_id,
                unix_now(),
            ))
        } else {
            None
        };
        if let (Some(start), Some(pre_freeze), Some(post_freeze), Some(post_aeron)) =
            (t0, t_pre_freeze, t_post_freeze, t_post_aeron)
        {
            let t_done = std::time::Instant::now();
            use std::sync::atomic::{AtomicU64, Ordering};
            static SAMPLE_CTR: AtomicU64 = AtomicU64::new(0);
            let n = SAMPLE_CTR.fetch_add(1, Ordering::Relaxed);
            if n % 256 == 0 {
                tracing::info!(
                    "place_profile #{}  pre_freeze={}µs  freeze={}µs  aeron_send={}µs  reply_build={}µs  total={}µs",
                    n,
                    pre_freeze.duration_since(start).as_micros(),
                    post_freeze.duration_since(pre_freeze).as_micros(),
                    post_aeron.duration_since(post_freeze).as_micros(),
                    t_done.duration_since(post_aeron).as_micros(),
                    t_done.duration_since(start).as_micros(),
                );
            }
        }
        reply
    };
    let reply = if let Some(lock) = user_lock {
        let _output = lock
            .replies
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        lightning_transport::gateway_link::ws_reply::with_reply_backpressure(admit)
    } else {
        admit()
    };
    if let (Some(admissions), Some(coid), Some(order_id)) =
        (admissions.as_deref_mut(), client_order_id, admitted.get())
    {
        admissions.admit(user_id, coid, content, order_id);
    }
    if admitted.get().is_some() {
        // The engine's reply answers this request from here on.
        session.trace_id = 0;
    }
    crate::runtime::publish_owed(state.persist_pub.as_deref(), staged).await;
    reply
}
