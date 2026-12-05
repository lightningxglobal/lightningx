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

    let order = match crate::entry::order_input::check_order(&input, lightning_model::OrderSource::ApiWs) {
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
        use crate::entry::admissions::{seen_with_fallback, Seen};
        match seen_with_fallback(admissions, &state.db, user_id, coid, &content).await {
            Ok(Seen::New) => {}
            Ok(Seen::Same(order_id)) => {
                let coid_number = coid.as_str().parse().unwrap_or(0);
                return Some(ws_sbe::encode_order_submitted(order_id, coid_number, unix_now()));
            }
            Ok(Seen::Different) => return reject(OrderReason::DuplicateClientOrderId),
            Err(e) => {
                tracing::warn!("client order id check failed for user={user_id}: {e}");
                return reject(OrderReason::SystemBusy);
            }
        }
    }
    let (symbol, side) = (input.symbol, input.side);
    let fixed_shape = order.shape;
    let engine_side = order.side;
    let terms = order.terms;
    let tif = terms.time_in_force;
    let price = order.price.map(|p| p.to_f64());
    let qty = order.qty.to_f64();

    // Look up the matching engine for this symbol; only available in standalone mode.
    let engine_opt: Option<Arc<Mutex<MatchingEngine>>> = state
        .engines
        .as_ref()
        .and_then(|m| m.get(&symbol).map(|e| e.value().clone()));
    // In standalone mode, reject unknown symbols up front.
    if state.engines.is_some() && engine_opt.is_none() {
        return reject(OrderReason::InvalidSymbol);
    }

    // Parse base/quote assets from symbol (e.g. "BTC_USDT" → "BTC", "USDT").
    // split_once skips the Vec heap allocation that splitn().collect() did.
    let (base_asset, quote_asset) = symbol.split_once('_').unwrap_or(("BTC", "USDT"));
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
                if let Some(ref engine) = engine_opt {
                    engine
                        .lock()
                        .unwrap()
                        .get_top_levels(1, true)
                        .first()
                        .map(|(p, _)| *p)
                } else {
                    best_opposing_from_depth(state, &symbol, &side)
                        .and_then(|p| rules.price_to_ticks(p).ok())
                }
            } else {
                None
            };
            (limit_ticks, limit_ticks.max(best_bid_ticks.unwrap_or(0)))
        }
        None => {
            let Some((best_ticks, protection_ticks)) = market_price_band_ticks(
                state,
                engine_opt.as_ref(),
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
    if let Some(aeron_cmd_tx) = &state.aeron_cmd_tx {
        use lightning_transport::wire::sbe::NewOrderRequest as SbeNewOrder;
        use lightning_transport::tracer::MS_WS_ORDER_RECV;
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
                response_stream_id: lightning_transport::aeron::aeron_channels::order_update_stream_for_desk(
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
            &sym16,
            fixed_shape.quantity_lots,
            rules.max_position_lots,
        ) {
            return reject(reason);
        }
        if let Err(reason) = state.risk_engine.check_symbol_oi_limit(
            &sym16,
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
            &sym16,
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
            let _guard = user_lock.map(|lock| lock.state.lock().unwrap_or_else(|poison| poison.into_inner()));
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
            };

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
            if let (
                Some(start),
                Some(pre_freeze),
                Some(post_freeze),
                Some(post_aeron),
            ) = (t0, t_pre_freeze, t_post_freeze, t_post_aeron)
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
            let _output = lock.replies.lock().unwrap_or_else(|poison| poison.into_inner());
            lightning_transport::gateway_link::ws_reply::with_reply_backpressure(admit)
        } else {
            admit()
        };
        if let (Some(admissions), Some(coid), Some(order_id)) =
            (admissions.as_deref_mut(), client_order_id, admitted.get())
        {
            admissions.admit(user_id, coid, content, order_id);
        }
        crate::runtime::publish_owed(state.persist_pub.as_deref(), staged).await;
        return reply;
    }

    // ── Standalone engine path: DB + freeze + local matching ─────────────
    let now_ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);

    let engine = match engine_opt {
        Some(e) => e,
        None => return reject(OrderReason::EngineUnavailable),
    };
    // After the id: the order's state as an ORDER_UPDATE.
    let update = |order_id: i64, status, reason, filled_qty, last_fill_price| {
        ws_sbe::encode_order_update(&ws_sbe::WsOrderUpdate {
            order_id: order_id as u64,
            status,
            reason,
            client_order_id,
            filled_qty,
            last_fill_price,
            ts_ms: now_ms(),
            trade_id: 0,
        })
    };

    // Persist to DB as PENDING before running through engine.
    // Use the shared AtomicU64 counter (same as REST path) to avoid
    // depending on a PostgreSQL sequence that doesn't exist for BIGINT PKs.
    let db_order_id = state.next_order_id.fetch_add(1, Ordering::Relaxed) as i64;
    let db_result = sqlx::query_as::<_, lightning_domain::user::models::DbOrder>(
        "INSERT INTO orders (id, user_id, symbol, side, order_type, time_in_force, source,
                             price_atoms, quantity_atoms, filled_atoms, status)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 0, 1) RETURNING *",
    )
    .bind(db_order_id)
    .bind(user_id)
    .bind(&symbol)
    .bind(i16::from(engine_side.code()))
    .bind(i16::from(terms.order_type.code()))
    .bind(i16::from(tif.code()))
    .bind(i16::from(lightning_model::OrderSource::ApiWs.code()))
    .bind(price.and_then(|x| lightning_domain::money::AmountAtoms::from_f64_round(x).ok()).map(|a| a.atoms()))
    .bind(lightning_domain::money::AmountAtoms::from_f64_round(qty).map(|a| a.atoms()).unwrap_or(0))
    .fetch_one(state.db.as_ref())
    .await;

    if let Err(e) = db_result {
        tracing::warn!("standalone order insert failed: {e}");
        return reject(OrderReason::SystemBusy);
    }
    let fixed_order = match lightning_domain::symbol_rules::FixedOrderInput::from_order_fields(
        db_order_id as u64,
        &symbol,
        engine_side,
        &input.order_type,
        order.price,
        order.qty,
        tif,
        now_ns,
    ) {
        Ok(order) => order,
        Err(reason) => return Some(update(db_order_id, OrderStatus::Rejected, Some(reason), 0.0, 0.0)),
    };
    let engine_order = Order::new(
        fixed_order.id,
        fixed_order.side,
        order_price_ticks,
        fixed_order.quantity_lots,
        fixed_order.time_in_force,
        fixed_order.timestamp,
    );

    // Freeze funds before sending to engine.
    let repo = AccountRepository::new(state.db.as_ref());
    let freeze_result = if side == "buy" {
        let freeze_amount = freeze_price_val * qty;
        if freeze_amount > 0.0 {
            repo.freeze_for_buy(user_id, quote_asset, freeze_amount)
                .await
        } else {
            Ok(AccountBalance::default())
        }
    } else {
        repo.freeze_for_sell(user_id, base_asset, qty).await
    };
    {
        let frozen_asset = if side == "buy" {
            quote_asset
        } else {
            base_asset
        };
        match freeze_result {
            Err(e) => {
                let _ = sqlx::query(
                    "UPDATE orders SET status = 6, reason = 39, updated_at = NOW() WHERE id = $1",
                )
                .bind(db_order_id)
                .execute(state.db.as_ref())
                .await;
                tracing::warn!("standalone freeze failed: {e}");
                return Some(update(db_order_id, OrderStatus::Rejected, Some(OrderReason::SystemBusy), 0.0, 0.0));
            }
            Ok(snapshot) if snapshot.balance_atoms > 0 || snapshot.frozen_atoms >= 0 => {
                // Push WS balance_update from RETURNING values.
                if let Some(tx) = state.user_tx.get(user_id) {
                    let _ = tx.try_send((
                        ws_sbe::encode_balance_update(
                            frozen_asset,
                            snapshot.balance(),
                            snapshot.available(),
                            snapshot.frozen(),
                        ),
                        0,
                    ));
                }
            }
            Ok(_) => {} // no-op freeze (zero amount)
        }
    }

    let result = {
        let engine_result = {
            let mut eng = engine.lock().unwrap();
            eng.place_order(engine_order)
        };
        match engine_result {
            Ok(r) => r,
            Err(e) => {
                let _ = sqlx::query(
                    "UPDATE orders SET status = 6, reason = 39, updated_at = NOW() WHERE id = $1",
                )
                .bind(db_order_id)
                .execute(state.db.as_ref())
                .await;
                if side == "buy" {
                    let p = price.unwrap_or(freeze_price_val);
                    if p > 0.0 {
                        let _ = repo.release_frozen(user_id, quote_asset, p * qty).await;
                    }
                } else {
                    let _ = repo.release_frozen(user_id, base_asset, qty).await;
                }
                tracing::warn!("standalone engine refused the order: {e}");
                return Some(update(db_order_id, OrderStatus::Rejected, Some(OrderReason::SystemBusy), 0.0, 0.0));
            }
        }
    };

    // Map engine status to (DB, WS) status strings. IOC/FOK that
    // partially fill come back as Cancelled with filled>0 — the
    // meaningful event for the trader is the partial fill, not the
    // trailing cancel of the remainder, so surface PARTIAL_FILL.
    let db_status = i16::from(result.status.code());
    let filled_qty = rules.lots_to_quantity(result.filled_lots);

    // Update DB with fill info.
    let _ = sqlx::query(
        "UPDATE orders SET status = $1, filled_atoms = $2, reason = $4, updated_at = NOW() WHERE id = $3",
    )
    .bind(db_status)
    .bind(filled_qty)
    .bind(db_order_id)
    .bind(result.reason.map(|r| i16::from(r.code())))
    .execute(state.db.as_ref())
    .await;

    // Zero-fill IOC / market / FOK / PostOnly (formerly `Rejected`).
    if result.status == OrderStatus::Canceled && result.filled_lots == 0 {
        // Release frozen funds — no fills occurred.
        if side == "buy" {
            let p = price.unwrap_or(freeze_price_val);
            if p > 0.0 {
                let _ = repo.release_frozen(user_id, quote_asset, p * qty).await;
            }
        } else {
            let _ = repo.release_frozen(user_id, base_asset, qty).await;
        }
        return Some(update(db_order_id, result.status, result.reason, 0.0, 0.0));
    }

    let ts = unix_now();

    // Settle fills and broadcast trade events.
    if filled_qty > 0.0 {
        let total_filled = filled_qty;
        // Weighted average price across all fills for market-event broadcasting.
        let avg_fill_price = if !result.fills.is_empty() {
            let cost: f64 = result
                .fills
                .iter()
                .map(|&(_, p, q)| rules.ticks_to_price(p) * rules.lots_to_quantity(q))
                .sum();
            cost / total_filled
        } else {
            price.unwrap_or(freeze_price_val)
        };
        let fill_price = avg_fill_price;

        // Per-fill: settle both taker and maker atomically, record trade, update maker order.
        for &(maker_order_id, fp_ticks, fq_lots) in &result.fills {
            if fp_ticks <= 0 || fq_lots <= 0 {
                continue;
            }
            let fp = rules.ticks_to_price(fp_ticks);
            let fq = rules.lots_to_quantity(fq_lots);

            let maker_uid: Option<i64> =
                sqlx::query_scalar("SELECT user_id FROM orders WHERE id = $1")
                    .bind(maker_order_id as i64)
                    .fetch_optional(state.db.as_ref())
                    .await
                    .unwrap_or(None);

            let (buyer_id, seller_id) = if side == "buy" {
                (user_id, maker_uid.unwrap_or(0))
            } else {
                (maker_uid.unwrap_or(0), user_id)
            };

            if buyer_id > 0 && seller_id > 0 {
                // Release taker's over-frozen (limit buy filled at better price).
                if side == "buy" {
                    let over = price.map(|lp| (lp - fp) * fq).unwrap_or(0.0).max(0.0);
                    if over > 0.0 {
                        let _ = repo.release_frozen(user_id, quote_asset, over).await;
                    }
                }
                // Trade row + four account legs + fund audit: ONE transaction.
                let (buy_oid, sell_oid) = if side == "buy" {
                    (result.order_id as i64, maker_order_id as i64)
                } else {
                    (maker_order_id as i64, result.order_id as i64)
                };
                let trade_rec = lightning_storage::pg::account_repository::SettleTradeRecord {
                    symbol: symbol.to_string(),
                    buy_order_id: buy_oid,
                    sell_order_id: sell_oid,
                };
                let _ = repo
                    .settle_trade_atoms(
                        buyer_id,
                        seller_id,
                        base_asset,
                        quote_asset,
                        lightning_domain::money::AmountAtoms::from_f64_round(fp)
                            .unwrap_or(lightning_domain::money::AmountAtoms::ZERO),
                        lightning_domain::money::AmountAtoms::from_f64_round(fq)
                            .unwrap_or(lightning_domain::money::AmountAtoms::ZERO),
                        lightning_domain::money::AmountAtoms::ZERO,
                        lightning_domain::money::AmountAtoms::ZERO,
                        Some(&trade_rec),
                    )
                    .await;

                // Notify maker of balance change and position change.
                if let Some(maker_id) = maker_uid {
                    let (m_debit, m_credit) = if side == "buy" {
                        (base_asset, quote_asset)
                    } else {
                        (quote_asset, base_asset)
                    };
                    for asset in [m_debit, m_credit] {
                        if let Ok(acc) = repo.get_account(maker_id, asset).await {
                            if let Some(tx) = state.user_tx.get(maker_id) {
                                let _ = tx.try_send((
                                    ws_sbe::encode_balance_update(
                                        asset,
                                        lightning_domain::money::AmountAtoms::from_atoms(
                                            acc.balance_atoms,
                                        )
                                        .to_f64(),
                                        lightning_domain::money::AmountAtoms::from_atoms(
                                            acc.balance_atoms - acc.frozen_atoms,
                                        )
                                        .to_f64(),
                                        lightning_domain::money::AmountAtoms::from_atoms(
                                            acc.frozen_atoms,
                                        )
                                        .to_f64(),
                                    ),
                                    0,
                                ));
                            }
                        }
                    }
                    if let Some(pos) = crate::positions::position_for_user_asset(
                        state.db.as_ref(),
                        maker_id,
                        base_asset,
                    )
                    .await
                    {
                        if let Some(tx) = state.user_tx.get(maker_id) {
                            let _ = tx.try_send((
                                ws_sbe::encode_position_update(
                                    base_asset,
                                    pos.quantity,
                                    pos.entry_price,
                                ),
                                0,
                            ));
                        }
                    }
                }
            }

            // Update maker order status and filled quantity in DB; then push order_update.
            // RETURNING `filled` gives the post-update cumulative qty so the WS payload
            // matches taker semantics — frontend treats `filled_qty` as cumulative.
            let maker_row: Option<(i16, f64)> = sqlx::query_as(
                "UPDATE orders SET filled_atoms = filled_atoms + $1,
                 status = CASE WHEN filled_atoms + $1 >= quantity_atoms THEN 4 ELSE 3 END,
                 updated_at = NOW() WHERE id = $2
                 RETURNING status, filled_atoms::float8 / 100000000.0",
            )
            .bind(lightning_domain::money::AmountAtoms::from_f64_round(fq).map(|a| a.atoms()).unwrap_or(0))
            .bind(maker_order_id as i64)
            .fetch_optional(state.db.as_ref())
            .await
            .unwrap_or(None);

            // Notify maker of their order state change.
            if let (Some(maker_id), Some((new_status, new_filled))) = (maker_uid, maker_row)
            {
                let maker_status = if new_status == i16::from(OrderStatus::Filled.code()) {
                    OrderStatus::Filled
                } else {
                    OrderStatus::PartiallyFilled
                };
                if let Some(tx) = state.user_tx.get(maker_id) {
                    // Standalone mode keeps no client order id for makers.
                    let maker_update = ws_sbe::WsOrderUpdate {
                        order_id: maker_order_id,
                        status: maker_status,
                        reason: None,
                        client_order_id: None,
                        filled_qty: new_filled,
                        last_fill_price: fp,
                        ts_ms: now_ms(),
                        trade_id: 0,
                    };
                    let _ = tx.try_send((ws_sbe::encode_order_update(&maker_update), 0));
                }
            }

            // Insert trade record with both sides.
            let (buy_oid, sell_oid) = if side == "buy" {
                (Some(db_order_id), Some(maker_order_id as i64))
            } else {
                (Some(maker_order_id as i64), Some(db_order_id))
            };
            let _ = sqlx::query(
                "INSERT INTO trades (symbol, buy_order_id, sell_order_id, price_atoms, quantity_atoms, created_at)
                 VALUES ($1, $2, $3, $4, $5, NOW())",
            )
            .bind(&symbol).bind(buy_oid).bind(sell_oid)
            .bind(lightning_domain::money::AmountAtoms::from_f64_round(fp).map(|a| a.atoms()).unwrap_or(0))
            .bind(lightning_domain::money::AmountAtoms::from_f64_round(fq).map(|a| a.atoms()).unwrap_or(0))
            .execute(state.db.as_ref())
            .await;
        }

        // Release unfilled frozen amount for IOC/FOK that partially filled.
        // Formerly `Cancelled || Rejected`, which never held here (the engine
        // never produced `Cancelled`; `Rejected` returned above). Translated
        // literally so this path keeps its behaviour.
        if result.status == OrderStatus::Canceled && result.filled_lots == 0 {
            let unfilled = qty - total_filled;
            if unfilled > 0.0 {
                let (rel_asset, rel_amount) = if side == "buy" {
                    (quote_asset, price.unwrap_or(freeze_price_val) * unfilled)
                } else {
                    (base_asset, unfilled)
                };
                let _ = repo.release_frozen(user_id, rel_asset, rel_amount).await;
            }
        }

        let taker_side = if side == "buy" { Side::Buy } else { Side::Sell };
        let _ = state.market_fanout.send_owned(ws_sbe::encode_trade(
            fill_price,
            total_filled,
            taker_side.code(),
            ts,
            &symbol,
        ));

        // Live ticker/kline/agg updates are produced from trade events,
        // not PostgreSQL.

        broadcast_depth_pub(state, &symbol);

        // Push order_update + balance_update to this user's personal channel.
        // The engine's own status and reason: an IOC partial is already
        // terminal (canceled, ioc_remainder).
        if let Some(tx) = state.user_tx.get(user_id) {
            let _ = tx.try_send((update(db_order_id, result.status, result.reason, total_filled, fill_price), 0));
        }

        // Send balance_update so frontend can refresh balances.
        let (debit_asset, credit_asset) = if side == "buy" {
            (quote_asset, base_asset)
        } else {
            (base_asset, quote_asset)
        };
        for asset in [debit_asset, credit_asset] {
            if let Ok(acc) = repo.get_account(user_id, asset).await {
                if let Some(tx) = state.user_tx.get(user_id) {
                    let _ = tx.try_send((
                        ws_sbe::encode_balance_update(
                            asset,
                            lightning_domain::money::AmountAtoms::from_atoms(acc.balance_atoms)
                                .to_f64(),
                            lightning_domain::money::AmountAtoms::from_atoms(
                                acc.balance_atoms - acc.frozen_atoms,
                            )
                            .to_f64(),
                            lightning_domain::money::AmountAtoms::from_atoms(acc.frozen_atoms)
                                .to_f64(),
                        ),
                        0,
                    ));
                }
            }
        }

        // Position update for the base asset whose holdings just changed.
        if let Some(pos) = crate::positions::position_for_user_asset(
            state.db.as_ref(),
            user_id,
            base_asset,
        )
        .await
        {
            if let Some(tx) = state.user_tx.get(user_id) {
                let _ = tx.try_send((
                    ws_sbe::encode_position_update(
                        base_asset,
                        pos.quantity,
                        pos.entry_price,
                    ),
                    0,
                ));
            }
        }
    } else if result.status == OrderStatus::Open {
        // GTC limit order resting in the book. Frozen funds STAY frozen
        // until it fills or the user cancels — releasing here would
        // double-spend when the maker fills later.
        if let Some(tx) = state.user_tx.get(user_id) {
            let _ = tx.try_send((update(db_order_id, OrderStatus::Open, None, 0.0, 0.0), 0));
        }
        // New resting order changes the book — push depth so the
        // frontend reflects it without waiting for the 2s tick.
        broadcast_depth_pub(state, &symbol);
    } else {
        // No fill, not resting — IOC/FOK fully rejected, market with no
        // matchable book. Release all frozen funds and notify CANCELED.
        let (rel_asset, rel_amount) = if side == "buy" {
            let p = price.unwrap_or(freeze_price_val);
            (quote_asset, p * qty)
        } else {
            (base_asset, qty)
        };
        if rel_amount > 0.0 {
            let _ = repo.release_frozen(user_id, rel_asset, rel_amount).await;
        }

        // Notify user the order is CANCELED so frontend can drop it from openOrders.
        if let Some(tx) = state.user_tx.get(user_id) {
            let _ = tx.try_send((update(db_order_id, result.status, result.reason, 0.0, 0.0), 0));
        }

        // Refresh frontend balance for the released asset (frozen → available).
        if rel_amount > 0.0 {
            if let Ok(acc) = repo.get_account(user_id, rel_asset).await {
                if let Some(tx) = state.user_tx.get(user_id) {
                    let _ = tx.try_send((
                        ws_sbe::encode_balance_update(
                            rel_asset,
                            lightning_domain::money::AmountAtoms::from_atoms(acc.balance_atoms)
                                .to_f64(),
                            lightning_domain::money::AmountAtoms::from_atoms(
                                acc.balance_atoms - acc.frozen_atoms,
                            )
                            .to_f64(),
                            lightning_domain::money::AmountAtoms::from_atoms(acc.frozen_atoms)
                                .to_f64(),
                        ),
                        0,
                    ));
                }
            }
        }
    }

    Some(ws_sbe::encode_order_accepted(
        db_order_id as u64,
        0,
        price.unwrap_or(0.0),
        qty,
        engine_side.code(),
        &symbol,
        ts,
    ))
}
