use super::*;

pub(super) async fn ws_place_order(
    client_order_id: String,
    symbol: String,
    side: String,
    order_type: String,
    time_in_force: Option<String>,
    price: Option<f64>,
    qty: f64,
    session: &mut WsSession,
    state: &AppState,
    personal_tx: &WsReplySender,
    user_lock: Option<&crate::gateway_link::UserLock>,
) -> Option<Vec<u8>> {
    let user_id = match session.user_id {
        Some(id) => id,
        None => return Some(ws_sbe::encode_order_rejected(0, "Not authenticated")),
    };
    if let Err(reason) = state
        .rate_limiter
        .try_consume(user_id, crate::entry::rate_limit::OpClass::Place)
    {
        return Some(ws_sbe::encode_order_rejected(0, reason));
    }
    let is_local_owner = is_user_owned_by_this_desk(state, user_id);

    // Client is responsible for ensuring client_order_id uniqueness
    // — no server-side idempotency check. The DB UNIQUE constraint
    // on (user_id, client_order_id) is the only safety net; if a
    // duplicate slips through, the pg-writer INSERT fails and the
    // duplicate is logged. Removing this check eliminates the
    // Redis HGET (~50µs) + PG SELECT fallback (~ms at saturation)
    // on the WS place_order hot path, which was the dominant
    // bottleneck at 400K conns (609 sqlx pool slow-acquire warnings,
    // place avg 6 s).

    let fixed_shape = match lightning_domain::symbol_rules::normalize_order_shape(
        &symbol,
        &order_type,
        price,
        qty,
    ) {
        Ok(shape) => shape,
        Err(reason) => return Some(ws_sbe::encode_order_rejected(0, &reason)),
    };

    let engine_side = match side.as_str() {
        "buy" => Side::Buy,
        "sell" => Side::Sell,
        _ => return Some(ws_sbe::encode_order_rejected(0, "Invalid side")),
    };

    let tif = match order_type.as_str() {
        "ioc" => TimeInForce::IOC,
        "fok" => TimeInForce::FOK,
        "post_only" => TimeInForce::PostOnly,
        "market" => TimeInForce::IOC,
        "limit" | "gtc" => {
            // Honour separate time_in_force field when order_type is generic "limit".
            match time_in_force.as_deref() {
                Some("ioc") => TimeInForce::IOC,
                Some("fok") => TimeInForce::FOK,
                Some("post_only") => TimeInForce::PostOnly,
                _ => TimeInForce::GTC,
            }
        }
        _ => return Some(ws_sbe::encode_order_rejected(0, "Unknown order type")),
    };

    // Look up the matching engine for this symbol; only available in standalone mode.
    let engine_opt: Option<Arc<Mutex<MatchingEngine>>> = state
        .engines
        .as_ref()
        .and_then(|m| m.get(&symbol).map(|e| e.value().clone()));
    // In standalone mode, reject unknown symbols up front.
    if state.engines.is_some() && engine_opt.is_none() {
        return Some(ws_sbe::encode_order_rejected(
            0,
            &format!("Unknown symbol: {}", symbol),
        ));
    }

    // Parse base/quote assets from symbol (e.g. "BTC_USDT" → "BTC", "USDT").
    // split_once skips the Vec heap allocation that splitn().collect() did.
    let (base_asset, quote_asset) = symbol.split_once('_').unwrap_or(("BTC", "USDT"));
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
                return Some(ws_sbe::encode_order_rejected(
                    0,
                    "Insufficient visible depth for market-order margin",
                ));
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

    // ── Aeron fast path: skip DB + freeze in critical path ──────────────
    // Order ID assigned atomically; DB INSERT + fund freeze happen
    // in the Aeron event loop after the engine confirms ACCEPTED.
    if let Some(aeron_cmd_tx) = &state.aeron_cmd_tx {
        use lightning_transport::wire::sbe::NewOrderRequest as SbeNewOrder;
        use lightning_transport::tracer::MS_WS_ORDER_RECV;
        use lightning_transport::{pack_str16, AeronCmd, OrderMeta};

        // PERF DIAG (off by default): sample ~1/256 PlaceOrders per-section timing.
        // Enable via WS_PLACE_PROFILE=1 env on desk-server.
        let dbg = ws_place_profile_enabled();
        let t0 = if dbg {
            Some(std::time::Instant::now())
        } else {
            None
        };
        // Skip the per-place balance_update push by default — it adds
        // a second WS frame per place to the client, which would
        // double the queued-frame drain cost on the client's NEXT
        // place read. Keep gated for backwards-compat clients that
        // expect the snapshot.
        let push_bal = ws_push_bal_enabled();

        // Reject unknown symbols immediately — before sending order_submitted —
        // so clients don't track phantom orders waiting for a response that
        // arrives as order_rejected after the pending entry is gone.
        if !state.valid_symbols.is_empty() && !state.valid_symbols.contains(&symbol) {
            return Some(ws_sbe::encode_order_rejected(
                0,
                &format!("No engine for symbol: {}", symbol),
            ));
        }
        if state.exchange_config.is_halted(&symbol) {
            return Some(ws_sbe::encode_order_rejected(
                0,
                "trading halted for this symbol",
            ));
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
            return Some(ws_sbe::encode_order_rejected(
                0,
                "Unable to determine margin requirement",
            ));
        }

        if !is_local_owner {
            let Some(counter_forward_tx) = &state.counter_forward_tx else {
                return Some(ws_sbe::encode_order_rejected(
                    0,
                    &wrong_counter_shard_message(user_id, state.desk_id),
                ));
            };
            let owner_desk_id = owner_shard_for_user_id(user_id);
            let order_id = state.next_order_id.fetch_add(1, Ordering::Relaxed);
            let mut sym_bytes = [0u8; 16];
            let sb = symbol.as_bytes();
            sym_bytes[..sb.len().min(16)].copy_from_slice(&sb[..sb.len().min(16)]);
            if let Some(ref t) = state.tracer {
                t.record_sym(MS_WS_ORDER_RECV, order_id, &sym_bytes);
            }
            let side_byte: u8 = if engine_side == Side::Buy { 0 } else { 1 };
            let tif_byte: u8 = match tif {
                TimeInForce::GTC => 0,
                TimeInForce::IOC => 1,
                TimeInForce::FOK => 2,
                TimeInForce::PostOnly => 3,
            };
            let sbe_req = SbeNewOrder {
                client_order_id: order_id,
                participant_id: user_id as u64,
                price_ticks: order_price_ticks,
                quantity_lots: fixed_shape.quantity_lots,
                side: side_byte,
                time_in_force: tif_byte,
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
                side_byte,
                &order_type,
                price,
                qty,
                freeze_price_val,
                initial_margin_atoms,
                &client_order_id,
            );
            let msg = CounterForwardMsg::NewOrder(CounterForwardNewOrder::new(
                state.desk_id,
                sbe_req,
                meta,
            ));
            if counter_forward_tx.push(msg).is_err() {
                return Some(ws_sbe::encode_order_rejected(0, "system busy"));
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
            return Some(ws_sbe::encode_order_rejected(0, reason));
        }
        if let Err(reason) = state.risk_engine.check_symbol_oi_limit(
            &sym16,
            fixed_shape.quantity_lots,
            rules.max_symbol_oi_lots,
        ) {
            return Some(ws_sbe::encode_order_rejected(0, reason));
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
            return Some(ws_sbe::encode_order_rejected(0, reason));
        }
        // Reserve output capacity before submitting the command. A slow
        // writer can pause this socket without blocking Aeron response handling.
        let Some(first_reply_slot) = personal_tx.clone().reserve_owned().await else {
            return Some(ws_sbe::encode_order_rejected(0, "reply queue unavailable"));
        };
        let admit = || {
            let _guard = user_lock.map(|lock| lock.state.lock().unwrap_or_else(|poison| poison.into_inner()));
            if let Err(reason) = state
                .risk_engine
                .check_and_reserve_margin(user_id, initial_margin_atoms)
            {
                return Some(ws_sbe::encode_order_rejected(0, reason));
            }

            let margin_usdt =
                lightning_domain::money::AmountAtoms::from_atoms(initial_margin_atoms).to_f64();
            if !try_freeze_cache(&state.account_cache, user_id, quote_asset, margin_usdt) {
                state
                    .risk_engine
                    .release_order_margin(user_id, initial_margin_atoms);
                return Some(ws_sbe::encode_order_rejected(0, "Insufficient balance"));
            }
            let (freeze_asset, freeze_amount): (&str, f64) = (quote_asset, margin_usdt);

            let t_post_freeze = if t0.is_some() {
                Some(std::time::Instant::now())
            } else {
                None
            };
            if push_bal {
                if let Some(user_assets) = state.account_cache.get(&user_id) {
                    if let Some(snapshot) = user_assets.get(freeze_asset).copied() {
                        let bal = snapshot.balance();
                        let frz = snapshot.frozen();
                        if let Some(tx) = state.user_tx.get(user_id) {
                            let _ = tx.try_send((
                                ws_sbe::encode_balance_update(
                                    freeze_asset,
                                    bal,
                                    bal - frz,
                                    frz,
                                ),
                                0,
                            ));
                        }
                    }
                }
            }
            let t_post_balupd = if t0.is_some() {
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
            let side_byte: u8 = if engine_side == Side::Buy { 0 } else { 1 };
            let tif_byte: u8 = match tif {
                TimeInForce::GTC => 0,
                TimeInForce::IOC => 1,
                TimeInForce::FOK => 2,
                TimeInForce::PostOnly => 3,
            };

            let sbe_req = SbeNewOrder {
                client_order_id: order_id,
                participant_id: user_id as u64,
                price_ticks: order_price_ticks,
                quantity_lots: fixed_shape.quantity_lots,
                side: side_byte,
                time_in_force: tif_byte,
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
                    side: side_byte,
                    order_type: pack_str16(&order_type),
                    price,
                    qty,
                    client_order_id: client_order_id.clone(),
                    freeze_price: freeze_price_val,
                    initial_margin_atoms,
                    provisional_persisted: false,
                    first_reply_slot: Some(first_reply_slot),
                    liq_price_ticks: 0,
                },
            );

            let queue_too_deep = aeron_cmd_latency_cap()
                .map(|cap| aeron_cmd_tx.len() >= cap)
                .unwrap_or(false);
            if queue_too_deep || aeron_cmd_tx.push(AeronCmd::NewOrder(sbe_req)).is_err() {
                // ArrayQueue full — apply backpressure to the client.
                state.pending_meta.remove(&order_id);
                state
                    .risk_engine
                    .release_order_margin(user_id, initial_margin_atoms);
                release_cache_frozen(
                    &state.account_cache,
                    user_id,
                    freeze_asset,
                    freeze_amount,
                );
                return Some(ws_sbe::encode_order_rejected(0, "system busy"));
            }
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
                Some(post_bal),
                Some(post_aeron),
            ) = (t0, t_pre_freeze, t_post_freeze, t_post_balupd, t_post_aeron)
            {
                let t_done = std::time::Instant::now();
                use std::sync::atomic::{AtomicU64, Ordering};
                static SAMPLE_CTR: AtomicU64 = AtomicU64::new(0);
                let n = SAMPLE_CTR.fetch_add(1, Ordering::Relaxed);
                if n % 256 == 0 {
                    tracing::info!(
                        "place_profile #{}  pre_freeze={}µs  freeze={}µs  balance_push={}µs  aeron_send={}µs  reply_build={}µs  total={}µs",
                        n,
                        pre_freeze.duration_since(start).as_micros(),
                        post_freeze.duration_since(pre_freeze).as_micros(),
                        post_bal.duration_since(post_freeze).as_micros(),
                        post_aeron.duration_since(post_bal).as_micros(),
                        t_done.duration_since(post_aeron).as_micros(),
                        t_done.duration_since(start).as_micros(),
                    );
                }
            }
            reply
        };
        return if let Some(lock) = user_lock {
            let _output = lock.replies.lock().unwrap_or_else(|poison| poison.into_inner());
            lightning_transport::gateway_link::ws_reply::with_reply_backpressure(admit)
        } else {
            admit()
        };
    }

    // ── Standalone engine path: DB + freeze + local matching ─────────────
    let now_ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);

    let engine = match engine_opt {
        Some(e) => e,
        None => {
            return Some(ws_sbe::encode_order_rejected(
                0,
                "No matching engine configured",
            ));
        }
    };

    // Persist to DB as PENDING before running through engine.
    // Use the shared AtomicU64 counter (same as REST path) to avoid
    // depending on a PostgreSQL sequence that doesn't exist for BIGINT PKs.
    let db_order_id = state.next_order_id.fetch_add(1, Ordering::Relaxed) as i64;
    let db_result = sqlx::query_as::<_, lightning_domain::user::models::DbOrder>(
        "INSERT INTO orders (id, user_id, symbol, side, order_type, price_atoms, quantity_atoms, filled_atoms, status, freeze_price_atoms)
         VALUES ($1, $2, $3, $4, $5, $6, $7, 0, 'PENDING', $8) RETURNING *",
    )
    .bind(db_order_id)
    .bind(user_id)
    .bind(&symbol)
    .bind(&side)
    .bind(&order_type)
    .bind(price.and_then(|x| lightning_domain::money::AmountAtoms::from_f64_round(x).ok()).map(|a| a.atoms()))
    .bind(lightning_domain::money::AmountAtoms::from_f64_round(qty).map(|a| a.atoms()).unwrap_or(0))
    .bind(lightning_domain::money::AmountAtoms::from_f64_round(freeze_price_val).map(|a| a.atoms()).unwrap_or(0))
    .fetch_one(state.db.as_ref())
    .await;

    if let Err(e) = db_result {
        return Some(ws_sbe::encode_order_rejected(
            0,
            &format!("DB error: {}", e),
        ));
    }
    let fixed_order = match lightning_domain::symbol_rules::FixedOrderInput::from_order_fields(
        db_order_id as u64,
        &symbol,
        engine_side,
        &order_type,
        price,
        qty,
        tif,
        now_ns,
    ) {
        Ok(order) => order,
        Err(reason) => return Some(ws_sbe::encode_order_rejected(0, &reason)),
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
                let _ = sqlx::query("DELETE FROM orders WHERE id=$1")
                    .bind(db_order_id)
                    .execute(state.db.as_ref())
                    .await;
                return Some(ws_sbe::encode_order_rejected(0, &e.to_string()));
            }
            Ok(snapshot) if snapshot.balance_atoms > 0 || snapshot.frozen_atoms >= 0 => {
                // Update cache and push WS balance_update from RETURNING values.
                state
                    .account_cache
                    .entry(user_id)
                    .or_insert_with(std::collections::HashMap::new)
                    .insert(frozen_asset.to_string(), snapshot);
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
                let _ = sqlx::query("DELETE FROM orders WHERE id = $1")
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
                return Some(ws_sbe::encode_order_rejected(0, &e.to_string()));
            }
        }
    };

    // Map engine status to (DB, WS) status strings. IOC/FOK that
    // partially fill come back as Cancelled with filled>0 — the
    // meaningful event for the trader is the partial fill, not the
    // trailing cancel of the remainder, so surface PARTIAL_FILL.
    let db_status = db_status_from_engine(result.status).as_str();
    let filled_qty = rules.lots_to_quantity(result.filled_lots);

    // Update DB with fill info.
    let _ = sqlx::query(
        "UPDATE orders SET status = $1, filled_atoms = $2, updated_at = NOW() WHERE id = $3",
    )
    .bind(db_status)
    .bind(filled_qty)
    .bind(db_order_id)
    .execute(state.db.as_ref())
    .await;

    if result.status == OrderStatus::Rejected {
        // Release frozen funds — no fills occurred.
        if side == "buy" {
            let p = price.unwrap_or(freeze_price_val);
            if p > 0.0 {
                let _ = repo.release_frozen(user_id, quote_asset, p * qty).await;
            }
        } else {
            let _ = repo.release_frozen(user_id, base_asset, qty).await;
        }
        return Some(ws_sbe::encode_order_rejected(
            0,
            "Rejected by matching engine",
        ));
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
            let maker_row: Option<(String, f64)> = sqlx::query_as(
                "UPDATE orders SET filled_atoms = filled_atoms + $1,
                 status = CASE WHEN filled_atoms + $1 >= quantity_atoms THEN 'COMPLETED' ELSE 'TRADING' END,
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
                let ws_maker_status = maker_ws_status_from_db_status(new_status.as_str());
                let status_byte = ws_status_to_byte(ws_maker_status);
                if let Some(tx) = state.user_tx.get(maker_id) {
                    let _ = tx.try_send((
                        ws_sbe::encode_order_update(
                            maker_order_id as u64,
                            0,
                            status_byte,
                            new_filled,
                            fp,
                            ts,
                        ),
                        0,
                    ));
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
        if result.status == OrderStatus::Cancelled || result.status == OrderStatus::Rejected
        {
            let unfilled = qty - total_filled;
            if unfilled > 0.0 {
                let (rel_asset, rel_amount) = if side == "buy" {
                    (quote_asset, price.unwrap_or(freeze_price_val) * unfilled)
                } else {
                    (base_asset, unfilled)
                };
                if let Ok(snapshot) =
                    repo.release_frozen(user_id, rel_asset, rel_amount).await
                {
                    if snapshot.balance_atoms > 0 || snapshot.frozen_atoms >= 0 {
                        state
                            .account_cache
                            .entry(user_id)
                            .or_insert_with(std::collections::HashMap::new)
                            .insert(rel_asset.to_string(), snapshot);
                    }
                }
            }
        }

        let side_byte: u8 = if side == "buy" { 0 } else { 1 };
        let _ = state.market_fanout.send_owned(ws_sbe::encode_trade(
            fill_price,
            total_filled,
            side_byte,
            ts,
            &symbol,
        ));

        // Live ticker/kline/agg updates are produced from trade events,
        // not PostgreSQL.

        broadcast_depth_pub(state, &symbol);

        // Push order_update + balance_update to this user's personal channel.
        let ws_status_byte =
            ws_status_to_byte(ws_status_from_engine(result.status, filled_qty > 0.0));
        if let Some(tx) = state.user_tx.get(user_id) {
            let _ = tx.try_send((
                ws_sbe::encode_order_update(
                    db_order_id as u64,
                    0,
                    ws_status_byte,
                    total_filled,
                    fill_price,
                    ts,
                ),
                0,
            ));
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
    } else if result.status == OrderStatus::Accepted {
        // GTC limit order resting in the book. Frozen funds STAY frozen
        // until it fills or the user cancels — releasing here would
        // double-spend when the maker fills later.
        if let Some(tx) = state.user_tx.get(user_id) {
            let _ = tx.try_send((
                ws_sbe::encode_order_update(
                    db_order_id as u64,
                    0,
                    ws_sbe::WS_STATUS_OPEN,
                    0.0,
                    0.0,
                    ts,
                ),
                0,
            ));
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
            let _ = tx.try_send((
                ws_sbe::encode_order_update(
                    db_order_id as u64,
                    0,
                    ws_sbe::WS_STATUS_CANCELED,
                    0.0,
                    0.0,
                    ts,
                ),
                0,
            ));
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

    let side_byte: u8 = if side == "buy" { 0 } else { 1 };
    Some(ws_sbe::encode_order_accepted(
        db_order_id as u64,
        0,
        price.unwrap_or(0.0),
        qty,
        side_byte,
        &symbol,
        ts,
    ))
}
