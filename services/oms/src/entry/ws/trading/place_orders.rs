use super::*;

pub(super) async fn ws_place_orders(
    batch_id: String,
    orders: Vec<serde_json::Value>,
    session: &mut WsSession,
    state: &AppState,
    user_lock: Option<&crate::gateway_link::UserLock>,
) -> Option<Vec<u8>> {
    let user_id = match session.user_id {
        Some(id) => id,
        None => return Some(ws_sbe::encode_error("Not authenticated")),
    };
    // Batch costs one place-token per contained order.
    for _ in 0..orders.len() {
        if let Err(reason) = state
            .rate_limiter
            .try_consume(user_id, crate::entry::rate_limit::OpClass::Place)
        {
            return Some(ws_sbe::encode_error(reason));
        }
    }
    if !is_user_owned_by_this_desk(state, user_id) {
        return Some(ws_sbe::encode_error(&wrong_counter_shard_message(
            user_id,
            state.desk_id,
        )));
    }

    // Cap batch at 40 orders.
    let orders = if orders.len() > 40 {
        &orders[..40]
    } else {
        &orders[..]
    };

    // ── Aeron fast path: parse all → parallel DB freeze → batch-publish ──────────
    // All DB freezes run concurrently (bids freeze USDT, asks freeze BTC — different
    // rows so they don't contend). Then all N SBE requests are published in one Aeron
    // write so the engine sees the full batch before the next 10ms depth snapshot.
    if state.aeron_cmd_tx.is_some() {
        use lightning_transport::wire::sbe::NewOrderRequest as SbeNewOrder;
        use lightning_transport::{pack_str16, OrderMeta};

        struct V {
            order_id: u64,
            freeze_asset: String,
            freeze_amount: f64,
            initial_margin_atoms: i64,
            notional_atoms: i64,
            sbe_req: SbeNewOrder,
            meta: OrderMeta, // used for pending_meta.insert on freeze success
        }

        // (client_order_id_num, order_id, status_byte): collected in order for encode_orders_placed
        let mut sbe_results: Vec<(u64, u64, u8)> = Vec::with_capacity(orders.len());
        let mut validated: Vec<V> = Vec::with_capacity(orders.len());

        for order_val in orders.iter() {
            let coid = order_val
                .get("client_order_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned();

            macro_rules! rej {
                ($r:expr) => {{
                    let _ = $r;
                    sbe_results.push((0, 0, ws_sbe::WS_STATUS_REJECTED));
                    continue;
                }};
            }

            let symbol = match order_val.get("symbol").and_then(|v| v.as_str()) {
                Some(s) => s.to_owned(),
                None => rej!("Missing symbol"),
            };
            let side = match order_val.get("side").and_then(|v| v.as_str()) {
                Some(s) => s.to_owned(),
                None => rej!("Missing side"),
            };
            let order_type = order_val
                .get("order_type")
                .and_then(|v| v.as_str())
                .unwrap_or("limit")
                .to_owned();
            let time_in_force: Option<String> = order_val
                .get("time_in_force")
                .and_then(|v| v.as_str())
                .map(|s| s.to_ascii_lowercase());
            let price: Option<f64> = order_val.get("price").and_then(|v| v.as_f64());
            let qty = match order_val
                .get("qty")
                .or_else(|| order_val.get("quantity"))
                .and_then(|v| v.as_f64())
            {
                Some(q) => q,
                None => rej!("Missing qty"),
            };
            let engine_side = match side.as_str() {
                "buy" => Side::Buy,
                "sell" => Side::Sell,
                _ => rej!("Invalid side"),
            };
            let tif = match order_type.as_str() {
                "ioc" => TimeInForce::IOC,
                "fok" => TimeInForce::FOK,
                "post_only" => TimeInForce::PostOnly,
                "market" => TimeInForce::IOC,
                "limit" | "gtc" => match time_in_force.as_deref() {
                    Some("ioc") => TimeInForce::IOC,
                    Some("fok") => TimeInForce::FOK,
                    Some("post_only") => TimeInForce::PostOnly,
                    _ => TimeInForce::GTC,
                },
                _ => rej!("Unknown order type"),
            };

            if !state.valid_symbols.is_empty() && !state.valid_symbols.contains(&symbol) {
                rej!(format!("No engine for symbol: {}", symbol));
            }
            if state.exchange_config.is_halted(&symbol) {
                rej!("trading halted for this symbol");
            }

            let (_base_asset, quote_asset) =
                symbol.split_once('_').unwrap_or(("BTC", "USDT"));
            let batch_rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(&symbol);

            let batch_fixed_shape = match lightning_domain::symbol_rules::normalize_order_shape(
                &symbol,
                &order_type,
                price,
                qty,
            ) {
                Ok(shape) => shape,
                Err(reason) => rej!(reason),
            };

            let (batch_order_price_ticks, batch_price_ticks) =
                match batch_fixed_shape.price_ticks {
                    Some(limit_ticks) => {
                        let best_bid = if engine_side == Side::Sell {
                            best_opposing_from_depth(state, &symbol, &side)
                                .and_then(|p| batch_rules.price_to_ticks(p).ok())
                        } else {
                            None
                        };
                        (limit_ticks, limit_ticks.max(best_bid.unwrap_or(0)))
                    }
                    None => {
                        let Some((best_ticks, protection_ticks)) = market_price_band_ticks(
                            state,
                            None,
                            &symbol,
                            engine_side,
                            batch_fixed_shape.quantity_lots,
                            batch_rules,
                        ) else {
                            rej!("Insufficient visible depth for market-order margin");
                        };
                        let margin_ticks = if engine_side == Side::Buy {
                            protection_ticks
                        } else {
                            best_ticks
                        };
                        (protection_ticks, margin_ticks)
                    }
                };
            let freeze_price_val = batch_rules.ticks_to_price(batch_price_ticks);

            let batch_notional_atoms = if batch_price_ticks > 0 {
                lightning_domain::risk::calc::calc_notional_atoms(
                    batch_price_ticks,
                    batch_fixed_shape.quantity_lots,
                    batch_rules.notional_scale,
                )
            } else {
                0
            };
            let batch_initial_margin_atoms = if batch_notional_atoms > 0 {
                lightning_domain::risk::calc::calc_initial_margin_atoms(
                    batch_notional_atoms,
                    batch_rules.default_leverage,
                )
            } else {
                0
            };

            if batch_initial_margin_atoms <= 0 {
                rej!("Unable to determine margin requirement");
            }

            let margin_usdt =
                lightning_domain::money::AmountAtoms::from_atoms(batch_initial_margin_atoms)
                    .to_f64();

            let order_id = state.next_order_id.fetch_add(1, Ordering::Relaxed);
            let mut sym_bytes = [0u8; 16];
            let sb = symbol.as_bytes();
            sym_bytes[..sb.len().min(16)].copy_from_slice(&sb[..sb.len().min(16)]);
            let side_byte: u8 = if engine_side == Side::Buy { 0 } else { 1 };
            let tif_byte: u8 = match tif {
                TimeInForce::GTC => 0,
                TimeInForce::IOC => 1,
                TimeInForce::FOK => 2,
                TimeInForce::PostOnly => 3,
            };

            let meta = OrderMeta {
                user_id,
                symbol: sym_bytes,
                side: side_byte,
                order_type: pack_str16(&order_type),
                price,
                qty,
                client_order_id: coid.clone(),
                freeze_price: freeze_price_val,
                initial_margin_atoms: batch_initial_margin_atoms,
                provisional_persisted: false,
                first_reply_slot: None,
                liq_price_ticks: 0,
            };
            let sbe_req = SbeNewOrder {
                client_order_id: order_id,
                participant_id: user_id as u64,
                price_ticks: batch_order_price_ticks,
                quantity_lots: batch_fixed_shape.quantity_lots,
                side: side_byte,
                time_in_force: tif_byte,
                response_stream_id: state.response_stream_id,
                reduce_only: 0,
                _pad: [0; 9],
                symbol: sym_bytes,
            };
            validated.push(V {
                order_id,
                freeze_asset: quote_asset.to_owned(),
                freeze_amount: margin_usdt,
                initial_margin_atoms: batch_initial_margin_atoms,
                notional_atoms: batch_notional_atoms,
                sbe_req,
                meta,
            });
        }

        let admit_batch = || {
            let _guard = user_lock.map(|lock| lock.state.lock().unwrap_or_else(|poison| poison.into_inner()));
            // Phase 2 + 3: in-memory freeze check + build aeron_batch (no DB on hot path).
            let mut aeron_batch: smallvec::SmallVec<[SbeNewOrder; 32]> =
                smallvec::SmallVec::new();
            for v in validated {
                let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(
                    lightning_transport::unpack_str16(&v.meta.symbol).unwrap_or("BTC_USDT"),
                );
                let position_ok = state
                    .risk_engine
                    .check_position_limit(
                        user_id,
                        &v.meta.symbol,
                        v.sbe_req.quantity_lots,
                        rules.max_position_lots,
                    )
                    .is_ok();
                let oi_ok = state
                    .risk_engine
                    .check_symbol_oi_limit(
                        &v.meta.symbol,
                        v.sbe_req.quantity_lots,
                        rules.max_symbol_oi_lots,
                    )
                    .is_ok();
                let tier_ok = state
                    .risk_engine
                    .check_leverage_tier(
                        user_id,
                        &v.meta.symbol,
                        v.notional_atoms,
                        rules.notional_scale,
                        state.risk_tiers.as_slice(),
                        rules.default_leverage,
                    )
                    .is_ok();
                if !position_ok || !oi_ok || !tier_ok {
                    sbe_results.push((0, 0, ws_sbe::WS_STATUS_REJECTED));
                    continue;
                }
                let margin_reserved = state
                    .risk_engine
                    .check_and_reserve_margin(user_id, v.initial_margin_atoms)
                    .is_ok();
                if margin_reserved
                    && try_freeze_cache(
                        &state.account_cache,
                        user_id,
                        &v.freeze_asset,
                        v.freeze_amount,
                    )
                {
                    if let Some(user_assets) = state.account_cache.get(&user_id) {
                        if let Some(snapshot) =
                            user_assets.get(v.freeze_asset.as_str()).copied()
                        {
                            let bal = snapshot.balance();
                            let frz = snapshot.frozen();
                            if let Some(tx) = state.user_tx.get(user_id) {
                                let _ = tx.try_send((
                                    ws_sbe::encode_balance_update(
                                        &v.freeze_asset,
                                        bal,
                                        bal - frz,
                                        frz,
                                    ),
                                    0,
                                ));
                            }
                        }
                    }
                    let order_id = v.order_id;
                    sbe_results.push((order_id, order_id, ws_sbe::WS_STATUS_OPEN));
                    state.pending_meta.insert(v.order_id, v.meta);
                    aeron_batch.push(v.sbe_req);
                } else {
                    if margin_reserved {
                        state
                            .risk_engine
                            .release_order_margin(user_id, v.initial_margin_atoms);
                    }
                    sbe_results.push((0, 0, ws_sbe::WS_STATUS_REJECTED));
                }
            }

            if !aeron_batch.is_empty() {
                if let Some(ref tx) = state.aeron_cmd_tx {
                    if tx
                        .push(lightning_transport::AeronCmd::BatchNewOrder(aeron_batch))
                        .is_err()
                    {
                        // Nothing reached the engine: roll back every
                        // reservation made while assembling this batch.
                        for &(_, order_id, status) in &sbe_results {
                            if order_id == 0 || status != ws_sbe::WS_STATUS_OPEN {
                                continue;
                            }
                            if let Some((_, meta)) = state.pending_meta.remove(&order_id) {
                                state.risk_engine.release_order_margin(
                                    meta.user_id,
                                    meta.initial_margin_atoms,
                                );
                                let symbol = lightning_transport::unpack_str16(&meta.symbol)
                                    .unwrap_or("BTC_USDT");
                                let (_, quote) =
                                    symbol.split_once('_').unwrap_or(("BTC", "USDT"));
                                release_cache_frozen(
                                    &state.account_cache,
                                    meta.user_id,
                                    quote,
                                    lightning_domain::money::AmountAtoms::from_atoms(
                                        meta.initial_margin_atoms,
                                    )
                                    .to_f64(),
                                );
                            }
                        }
                        return Some(ws_sbe::encode_error(
                            "system busy — aeron command queue full",
                        ));
                    }
                }
            }

            Some(ws_sbe::encode_orders_placed(&batch_id, &sbe_results))
        };
        return if let Some(lock) = user_lock {
            let _output = lock.replies.lock().unwrap_or_else(|poison| poison.into_inner());
            lightning_transport::gateway_link::ws_reply::with_reply_backpressure(admit_batch)
        } else {
            admit_batch()
        };
    }

    // ── Standalone engine path ─────────────────────────────────────────────────────
    let mut sa_results: Vec<(u64, u64, u8)> = Vec::with_capacity(orders.len());

    for order_val in orders {
        let coid = order_val
            .get("client_order_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        macro_rules! sa_rej {
            ($r:expr) => {{
                let _ = ($r, &coid);
                sa_results.push((0, 0, ws_sbe::WS_STATUS_REJECTED));
                continue;
            }};
        }
        let symbol = match order_val.get("symbol").and_then(|v| v.as_str()) {
            Some(s) => s.to_owned(),
            None => sa_rej!("Missing symbol"),
        };
        let side = match order_val.get("side").and_then(|v| v.as_str()) {
            Some(s) => s.to_owned(),
            None => sa_rej!("Missing side"),
        };
        let order_type = order_val
            .get("order_type")
            .and_then(|v| v.as_str())
            .unwrap_or("limit")
            .to_owned();
        let time_in_force: Option<String> = order_val
            .get("time_in_force")
            .and_then(|v| v.as_str())
            .map(|s| s.to_ascii_lowercase());
        let price: Option<f64> = order_val.get("price").and_then(|v| v.as_f64());
        let qty = match order_val
            .get("qty")
            .or_else(|| order_val.get("quantity"))
            .and_then(|v| v.as_f64())
        {
            Some(q) => q,
            None => sa_rej!("Missing qty"),
        };

        let engine_side = match side.as_str() {
            "buy" => Side::Buy,
            "sell" => Side::Sell,
            _ => sa_rej!("Invalid side"),
        };

        let tif = match order_type.as_str() {
            "ioc" => TimeInForce::IOC,
            "fok" => TimeInForce::FOK,
            "post_only" => TimeInForce::PostOnly,
            "market" => TimeInForce::IOC,
            "limit" | "gtc" => match time_in_force.as_deref() {
                Some("ioc") => TimeInForce::IOC,
                Some("fok") => TimeInForce::FOK,
                Some("post_only") => TimeInForce::PostOnly,
                _ => TimeInForce::GTC,
            },
            _ => sa_rej!("Unknown order type"),
        };

        // ── Standalone engine path ───────────────────────────────────
        let engine_opt: Option<Arc<Mutex<MatchingEngine>>> = state
            .engines
            .as_ref()
            .and_then(|m| m.get(&symbol).map(|e| e.value().clone()));
        if state.engines.is_some() && engine_opt.is_none() {
            sa_rej!(format!("Unknown symbol: {}", symbol));
        }
        let engine = match engine_opt {
            Some(e) => e,
            None => sa_rej!("No matching engine configured"),
        };

        let now_ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);

        let (base_asset, quote_asset) = symbol.split_once('_').unwrap_or(("BTC", "USDT"));
        let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(&symbol);

        let best_opposing_price: Option<f64> = {
            let eng = engine.lock().unwrap();
            let levels = eng.get_top_levels(1, engine_side == Side::Sell);
            levels.first().map(|(p, _)| rules.ticks_to_price(*p))
        };

        let freeze_price_val: f64 = if side == "buy" {
            price.or(best_opposing_price).unwrap_or(0.0)
        } else {
            0.0
        };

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
            let _ = e;
            sa_results.push((0, 0, ws_sbe::WS_STATUS_REJECTED));
            continue;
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
            Ok(o) => o,
            Err(_reason) => {
                sa_results.push((0, 0, ws_sbe::WS_STATUS_REJECTED));
                continue;
            }
        };

        let engine_order = if fixed_order.is_market {
            Order::new_market(
                fixed_order.id,
                fixed_order.side,
                fixed_order.quantity_lots,
                fixed_order.timestamp,
            )
        } else {
            Order::new(
                fixed_order.id,
                fixed_order.side,
                fixed_order.price_ticks,
                fixed_order.quantity_lots,
                fixed_order.time_in_force,
                fixed_order.timestamp,
            )
        };

        // Freeze funds.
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

        let frozen_asset = if side == "buy" {
            quote_asset
        } else {
            base_asset
        };
        match freeze_result {
            Err(_e) => {
                let _ = sqlx::query("DELETE FROM orders WHERE id=$1")
                    .bind(db_order_id)
                    .execute(state.db.as_ref())
                    .await;
                sa_results.push((0, 0, ws_sbe::WS_STATUS_REJECTED));
                continue;
            }
            Ok(snapshot) if snapshot.balance_atoms > 0 || snapshot.frozen_atoms >= 0 => {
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
            Ok(_) => {}
        }

        let engine_result = {
            let mut eng = engine.lock().unwrap();
            eng.place_order(engine_order)
        };
        let result = match engine_result {
            Ok(r) => r,
            Err(_e) => {
                let _ = sqlx::query("DELETE FROM orders WHERE id = $1")
                    .bind(db_order_id)
                    .execute(state.db.as_ref())
                    .await;
                if side == "buy" {
                    let p = price.or(best_opposing_price).unwrap_or(0.0);
                    if p > 0.0 {
                        let _ = repo.release_frozen(user_id, quote_asset, p * qty).await;
                    }
                } else {
                    let _ = repo.release_frozen(user_id, base_asset, qty).await;
                }
                sa_results.push((0, 0, ws_sbe::WS_STATUS_REJECTED));
                continue;
            }
        };

        let db_status = db_status_from_engine(result.status).as_str();
        let filled_qty = rules.lots_to_quantity(result.filled_lots);
        let _ = sqlx::query(
            "UPDATE orders SET status = $1, filled_atoms = $2, updated_at = NOW() WHERE id = $3",
        )
        .bind(db_status)
        .bind(filled_qty)
        .bind(db_order_id)
        .execute(state.db.as_ref())
        .await;

        if result.status == OrderStatus::Rejected {
            if side == "buy" {
                let p = price.or(best_opposing_price).unwrap_or(0.0);
                if p > 0.0 {
                    let _ = repo.release_frozen(user_id, quote_asset, p * qty).await;
                }
            } else {
                let _ = repo.release_frozen(user_id, base_asset, qty).await;
            }
            sa_results.push((0, 0, ws_sbe::WS_STATUS_REJECTED));
            continue;
        }

        sa_results.push((
            db_order_id as u64,
            db_order_id as u64,
            ws_sbe::WS_STATUS_OPEN,
        ));
    }

    Some(ws_sbe::encode_orders_placed(&batch_id, &sa_results))
}
