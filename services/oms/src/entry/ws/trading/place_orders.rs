use super::*;

pub(super) async fn ws_place_orders(
    batch_id: String,
    orders: Vec<serde_json::Value>,
    session: &mut WsSession,
    state: &AppState,
    user_lock: Option<&crate::gateway_link::UserLock>,
    mut admissions: Option<&mut crate::entry::admissions::Admissions>,
) -> Option<Vec<u8>> {
    // The orders' created_at: when the OMS received the batch.
    let received_ms = crate::runtime::now_ms();
    let user_id = match session.user_id {
        Some(id) => id,
        None => return Some(ws_sbe::encode_auth_error("not authenticated")),
    };
    // Cap batch at 40 orders.
    let orders = if orders.len() > 40 {
        &orders[..40]
    } else {
        &orders[..]
    };
    // A refusal of the whole batch before any id: every order rejected
    // with the reason.
    let refuse_all = |reason: OrderReason| {
        let results: Vec<_> = orders
            .iter()
            .map(|o| {
                (
                    coid_number(&PlaceOrderInput::from_json(o)),
                    0,
                    OrderStatus::Rejected,
                    Some(reason),
                )
            })
            .collect();
        Some(ws_sbe::encode_orders_placed(&batch_id, &results))
    };
    // Batch costs one place-token per contained order.
    for _ in 0..orders.len() {
        if state
            .rate_limiter
            .try_consume(user_id, crate::entry::rate_limit::OpClass::Place)
            .is_err()
        {
            return refuse_all(OrderReason::RateLimited);
        }
    }
    if !is_user_owned_by_this_desk(state, user_id) {
        return Some(ws_sbe::encode_error(&wrong_counter_shard_message(
            user_id,
            state.desk_id,
        )));
    }

    // ── Aeron fast path: parse all → reserve margin → batch-publish ──────────────
    // All N SBE requests are published in one Aeron write so the engine sees the
    // full batch before the next 10ms depth snapshot.
    if state.aeron_cmd_tx.is_some() {
        // D12: refuse the whole batch before any id or reservation while
        // the persist queue is near full (no ids, no rows).
        if !crate::runtime::persist_admits(state.persist_pub.as_deref()) {
            return refuse_all(OrderReason::SystemBusy);
        }
        use lightning_transport::OrderMeta;
        use lightning_transport::wire::sbe::NewOrderRequest as SbeNewOrder;

        struct V {
            // Where this order's entry goes among the results.
            index: usize,
            coid_slot: u64,
            initial_margin_atoms: i64,
            notional_atoms: i64,
            sbe_req: SbeNewOrder,
            meta: OrderMeta, // used for pending_meta.insert once margin is reserved
        }

        // (client_order_id slot, order_id, status, reason), one per order
        // in request order, for encode_orders_placed.
        let mut sbe_results: Vec<(u64, u64, OrderStatus, Option<OrderReason>)> =
            Vec::with_capacity(orders.len());
        let mut validated: Vec<V> = Vec::with_capacity(orders.len());
        // (entry index, id, content) of the orders to remember once admitted
        // (split worker dedupe only).
        let dedupe = admissions.is_some();
        let mut to_admit: smallvec::SmallVec<
            [(
                usize,
                lightning_model::ClientOrderId,
                crate::entry::admissions::OrderContent,
            ); 8],
        > = smallvec::SmallVec::new();

        for order_val in orders.iter() {
            let input = PlaceOrderInput::from_json(order_val);
            let coid_slot = coid_number(&input);
            macro_rules! rej {
                ($r:expr) => {{
                    sbe_results.push((coid_slot, 0, OrderStatus::Rejected, Some($r)));
                    continue;
                }};
            }
            let order = match crate::entry::order_input::check_order(
                &input,
                lightning_model::OrderSource::ApiWs,
            ) {
                Ok(order) => order,
                Err((reason, _)) => rej!(reason),
            };
            let content = crate::entry::admissions::OrderContent::of(&input.symbol, &order);
            if let (Some(admissions), Some(coid)) = (admissions.as_deref(), order.client_order_id) {
                use crate::entry::admissions::Seen;
                match admissions.seen(user_id, coid, &content) {
                    Seen::New => {}
                    // The same order again: its entry names the original.
                    Seen::Same(order_id) => {
                        sbe_results.push((coid_slot, order_id, OrderStatus::Pending, None));
                        continue;
                    }
                    Seen::Different => rej!(OrderReason::DuplicateClientOrderId),
                }
            }
            let symbol = input.symbol.clone();
            let side = input.side.clone();
            let engine_side = order.side;
            let terms = order.terms;
            let tif = terms.time_in_force;
            let qty = order.qty.to_f64();

            if !state.valid_symbols.is_empty() && !state.valid_symbols.contains(&symbol) {
                rej!(OrderReason::InvalidSymbol);
            }
            if state.exchange_config.is_halted(&symbol) {
                rej!(OrderReason::InstrumentNotTrading);
            }

            // Listed: check_order rejected unlisted symbols.
            let batch_rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(&symbol);
            let batch_fixed_shape = order.shape;

            let (batch_order_price_ticks, batch_price_ticks) = match batch_fixed_shape.price_ticks {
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
                        rej!(OrderReason::PriceOutOfBand);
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
                rej!(OrderReason::BelowMinNotional);
            }

            // The id is allocated once the order is admitted (below): an
            // order refused before then has no id and no row (D7).
            let mut sym_bytes = [0u8; 16];
            let sb = symbol.as_bytes();
            sym_bytes[..sb.len().min(16)].copy_from_slice(&sb[..sb.len().min(16)]);

            let meta = OrderMeta {
                user_id,
                symbol: sym_bytes,
                side: engine_side,
                terms,
                created_at_ms: received_ms,
                parent_order_id: None,
                // The price sent to the engine: the limit, or a market
                // order's cap.
                price: Some(batch_rules.ticks_to_price(batch_order_price_ticks)),
                qty,
                client_order_id: order.client_order_id,
                freeze_price: freeze_price_val,
                initial_margin_atoms: batch_initial_margin_atoms,
                first_reply_slot: None,
                liq_price_ticks: 0,
            };
            let sbe_req = SbeNewOrder {
                client_order_id: 0,
                participant_id: user_id as u64,
                price_ticks: batch_order_price_ticks,
                quantity_lots: batch_fixed_shape.quantity_lots,
                side: lightning_transport::side_to_wire(engine_side),
                time_in_force: lightning_transport::tif_to_wire(tif),
                response_stream_id: state.response_stream_id,
                reduce_only: 0,
                _pad: [0; 9],
                symbol: sym_bytes,
            };
            sbe_results.push((
                coid_slot,
                0,
                OrderStatus::Rejected,
                Some(OrderReason::SystemBusy),
            ));
            if let (Some(_), Some(coid)) = (admissions.as_deref(), order.client_order_id) {
                to_admit.push((sbe_results.len() - 1, coid, content));
            }
            validated.push(V {
                index: sbe_results.len() - 1,
                coid_slot,
                initial_margin_atoms: batch_initial_margin_atoms,
                notional_atoms: batch_notional_atoms,
                sbe_req,
                meta,
            });
        }

        // Frames owed by this admission are staged under the locks and
        // published after they are released (D12).
        let staged = crate::runtime::StagedPersistFrames::default();
        let admit_batch = || {
            let _guard = user_lock.map(|lock| {
                lock.state
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
            });
            // Phase 2 + 3: margin reservation + build aeron_batch (no DB on hot path).
            let mut aeron_batch: smallvec::SmallVec<[SbeNewOrder; 32]> = smallvec::SmallVec::new();
            // Entries of the orders given an id here (a repeat's entry names
            // an earlier order and is never rolled back).
            let mut fresh: smallvec::SmallVec<[usize; 32]> = smallvec::SmallVec::new();
            // Client order ids of the orders admitted so far in this batch:
            // a later order with one of them is a duplicate. An order
            // refused before admission leaves its id free.
            let mut batch_coids: smallvec::SmallVec<[lightning_model::ClientOrderId; 8]> =
                smallvec::SmallVec::new();
            for mut v in validated {
                let coid = v.meta.client_order_id.filter(|_| dedupe);
                if coid.is_some_and(|c| batch_coids.contains(&c)) {
                    sbe_results[v.index] = (
                        v.coid_slot,
                        0,
                        OrderStatus::Rejected,
                        Some(OrderReason::DuplicateClientOrderId),
                    );
                    continue;
                }
                // Listed: only orders whose symbol passed try_for_symbol above.
                let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(
                    lightning_transport::unpack_str16(&v.meta.symbol).unwrap_or("BTC_USDT"),
                );
                let limits = state
                    .risk_engine
                    .check_position_limit(
                        user_id,
                        lightning_transport::wire::instruments::id_of(&v.meta.symbol),
                        v.sbe_req.quantity_lots,
                        rules.max_position_lots,
                    )
                    .and_then(|()| {
                        state.risk_engine.check_symbol_oi_limit(
                            lightning_transport::wire::instruments::id_of(&v.meta.symbol),
                            v.sbe_req.quantity_lots,
                            rules.max_symbol_oi_lots,
                        )
                    })
                    .and_then(|()| {
                        state.risk_engine.check_leverage_tier(
                            user_id,
                            lightning_transport::wire::instruments::id_of(&v.meta.symbol),
                            v.notional_atoms,
                            rules.notional_scale,
                            state.risk_tiers.as_slice(),
                            rules.default_leverage,
                        )
                    })
                    .and_then(|()| {
                        state
                            .risk_engine
                            .check_and_reserve_margin(user_id, v.initial_margin_atoms)
                    });
                if let Err(reason) = limits {
                    sbe_results[v.index] = (v.coid_slot, 0, OrderStatus::Rejected, Some(reason));
                    continue;
                }
                let order_id = state.next_order_id.fetch_add(1, Ordering::Relaxed);
                v.sbe_req.client_order_id = order_id;
                // Submitted: the engine's answer arrives as ORDER_UPDATE.
                sbe_results[v.index] = (v.coid_slot, order_id, OrderStatus::Pending, None);
                fresh.push(v.index);
                batch_coids.extend(coid);
                state.pending_meta.insert(order_id, v.meta);
                aeron_batch.push(v.sbe_req);
            }

            if !aeron_batch.is_empty() {
                if let Some(ref tx) = state.aeron_cmd_tx {
                    if tx
                        .push(lightning_transport::AeronCmd::BatchNewOrder(aeron_batch))
                        .is_err()
                    {
                        // Nothing reached the engine: roll back every
                        // reservation made while assembling this batch and
                        // record each refusal in the order's row (D7).
                        for &index in &fresh {
                            let order_id = sbe_results[index].1;
                            if let Some((_, meta)) = state.pending_meta.remove(&order_id) {
                                crate::runtime::release_rejected_reservation(
                                    order_id,
                                    &meta,
                                    &state.risk_engine,
                                    &staged,
                                    lightning_model::OrderReason::SystemBusy,
                                );
                            }
                        }
                        // Every admitted order was closed rejected / system_busy.
                        for &index in &fresh {
                            let entry = &mut sbe_results[index];
                            *entry = (
                                entry.0,
                                entry.1,
                                OrderStatus::Rejected,
                                Some(OrderReason::SystemBusy),
                            );
                        }
                    }
                }
            }

            Some(ws_sbe::encode_orders_placed(&batch_id, &sbe_results))
        };
        let reply = if let Some(lock) = user_lock {
            let _output = lock
                .replies
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            lightning_transport::gateway_link::ws_reply::with_reply_backpressure(admit_batch)
        } else {
            admit_batch()
        };
        // Remember the orders that reached the engine queue.
        if let Some(admissions) = admissions.as_deref_mut() {
            for (index, coid, content) in to_admit {
                let (_, order_id, status, _) = sbe_results[index];
                if order_id != 0 && status == OrderStatus::Pending {
                    admissions.admit(user_id, coid, content, order_id);
                }
            }
        }
        crate::runtime::publish_owed(state.persist_pub.as_deref(), staged).await;
        return reply;
    }

    // ── Standalone engine path ─────────────────────────────────────────────────────
    let mut sa_results: Vec<(u64, u64, OrderStatus, Option<OrderReason>)> =
        Vec::with_capacity(orders.len());

    for order_val in orders {
        let input = PlaceOrderInput::from_json(order_val);
        let coid_slot = coid_number(&input);
        macro_rules! sa_rej {
            ($r:expr) => {{
                sa_results.push((coid_slot, 0, OrderStatus::Rejected, Some($r)));
                continue;
            }};
        }
        let order = match crate::entry::order_input::check_order(
            &input,
            lightning_model::OrderSource::ApiWs,
        ) {
            Ok(order) => order,
            Err((reason, _)) => sa_rej!(reason),
        };
        let symbol = input.symbol.clone();
        let side = input.side.clone();
        let engine_side = order.side;
        let tif = order.terms.time_in_force;
        let price = order.price.map(|p| p.to_f64());
        let qty = order.qty.to_f64();

        // ── Standalone engine path ───────────────────────────────────
        let engine_opt: Option<Arc<Mutex<MatchingEngine>>> = state
            .engines
            .as_ref()
            .and_then(|m| m.get(&symbol).map(|e| e.value().clone()));
        if state.engines.is_some() && engine_opt.is_none() {
            sa_rej!(OrderReason::InvalidSymbol);
        }
        let engine = match engine_opt {
            Some(e) => e,
            None => sa_rej!(OrderReason::EngineUnavailable),
        };

        let now_ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);

        let (base_asset, quote_asset) = symbol.split_once('_').unwrap_or(("BTC", "USDT"));
        // Listed: a standalone engine exists for it, and engines are built
        // only for SYMBOLS, which the OMS checks at boot.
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
            "INSERT INTO orders (id, user_id, instrument_id, side, order_type, time_in_force, source,
                                 price_atoms, quantity_atoms, filled_atoms, status)
             VALUES ($1, $2, instrument_id_of($3), $4, $5, $6, $7, $8, $9, 0, 1)
         RETURNING *, (SELECT symbol FROM symbols WHERE instrument_id = orders.instrument_id) AS symbol",
        )
        .bind(db_order_id)
        .bind(user_id)
        .bind(&symbol)
        .bind(i16::from(engine_side.code()))
        .bind(i16::from(order.terms.order_type.code()))
        .bind(i16::from(tif.code()))
        .bind(i16::from(lightning_model::OrderSource::ApiWs.code()))
        .bind(
            price
                .and_then(|x| lightning_domain::money::AmountAtoms::from_f64_round(x).ok())
                .map(|a| a.atoms()),
        )
        .bind(
            lightning_domain::money::AmountAtoms::from_f64_round(qty)
                .map(|a| a.atoms())
                .unwrap_or(0),
        )
        .fetch_one(state.db.as_ref())
        .await;

        if db_result.is_err() {
            sa_rej!(OrderReason::SystemBusy);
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
            Ok(o) => o,
            Err(reason) => {
                sa_results.push((
                    coid_slot,
                    db_order_id as u64,
                    OrderStatus::Rejected,
                    Some(reason),
                ));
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
                let _ = sqlx::query(
                    "UPDATE orders SET status = 6, reason = 39, updated_at = NOW() WHERE id = $1",
                )
                .bind(db_order_id)
                .execute(state.db.as_ref())
                .await;
                sa_results.push((
                    coid_slot,
                    db_order_id as u64,
                    OrderStatus::Rejected,
                    Some(OrderReason::SystemBusy),
                ));
                continue;
            }
            Ok(snapshot) if snapshot.balance_atoms > 0 || snapshot.frozen_atoms >= 0 => {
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
                let _ = sqlx::query(
                    "UPDATE orders SET status = 6, reason = 39, updated_at = NOW() WHERE id = $1",
                )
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
                sa_results.push((
                    coid_slot,
                    db_order_id as u64,
                    OrderStatus::Rejected,
                    Some(OrderReason::SystemBusy),
                ));
                continue;
            }
        };

        let db_status = i16::from(result.status.code());
        let filled_qty = rules.lots_to_quantity(result.filled_lots);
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
            if side == "buy" {
                let p = price.or(best_opposing_price).unwrap_or(0.0);
                if p > 0.0 {
                    let _ = repo.release_frozen(user_id, quote_asset, p * qty).await;
                }
            } else {
                let _ = repo.release_frozen(user_id, base_asset, qty).await;
            }
        }
        // The engine's status and reason (a terminal IOC partial included).
        sa_results.push((coid_slot, db_order_id as u64, result.status, result.reason));
    }

    Some(ws_sbe::encode_orders_placed(&batch_id, &sa_results))
}

/// The client order id slot of an ORDERS_PLACED entry: the id when it is a
/// decimal number that fits (as binary clients use), else 0. Entries are in
/// request order, which identifies them either way.
fn coid_number(input: &PlaceOrderInput) -> u64 {
    input
        .client_order_id
        .as_deref()
        .and_then(|c| c.parse().ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::ws::session::WsSession;
    use lightning_transport::wire::persist_event::PersistFrame;
    use std::sync::Arc;

    fn batch_of(n: usize) -> Vec<serde_json::Value> {
        (0..n)
            .map(|i| {
                serde_json::json!({
                    "client_order_id": format!("{}", 100 + i), "symbol": "BTC_USDT", "side": "buy",
                    "order_type": "limit", "price": "50000", "qty": "0.01",
                })
            })
            .collect()
    }

    /// (coid slot, order id, status, reason) of each ORDERS_PLACED entry.
    fn entries(frame: &[u8]) -> Vec<(u64, u64, u8, u8)> {
        assert_eq!(frame[0], ws_sbe::ORDERS_PLACED);
        let count = u16::from_le_bytes([frame[17], frame[18]]) as usize;
        (0..count)
            .map(|i| {
                let e = &frame[25 + 24 * i..25 + 24 * (i + 1)];
                (
                    u64::from_le_bytes(e[..8].try_into().unwrap()),
                    u64::from_le_bytes(e[8..16].try_into().unwrap()),
                    e[16],
                    e[17],
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn unauthenticated_batch_is_an_auth_error() {
        let state = crate::entry::rest::test_state(7);
        let mut session = WsSession::new();
        let reply = ws_place_orders("b".into(), batch_of(2), &mut session, &state, None, None)
            .await
            .unwrap();
        assert_eq!(reply[0], ws_sbe::AUTH_ERROR);
    }

    /// A refusal of the whole batch (rate limit, D12 busy) answers every
    /// order in ORDERS_PLACED with its reason, before any id.
    #[tokio::test]
    async fn whole_batch_refusals_name_their_reason_per_order() {
        let mut session = WsSession::new();
        session.user_id = Some(7);
        let limited = AppState {
            rate_limiter: Arc::new(crate::entry::rate_limit::SharedRateLimiter::new(
                Some(crate::entry::rate_limit::RateLimitPolicy {
                    requests_per_second: 1,
                    burst_capacity: 1,
                }),
                None,
            )),
            ..crate::entry::rest::test_state(7)
        };
        let reply = ws_place_orders("b".into(), batch_of(2), &mut session, &limited, None, None)
            .await
            .unwrap();
        assert_eq!(entries(&reply), vec![(100, 0, 6, 38), (101, 0, 6, 38)]);

        let busy = crate::entry::rest::test_state(7);
        let persist = busy.persist_pub.clone().unwrap();
        let near_full = persist.capacity() - crate::runtime::admission_headroom(persist.capacity());
        for _ in 0..near_full {
            assert!(persist.push(PersistFrame::zero()).is_ok());
        }
        let next_id = busy.next_order_id.load(Ordering::Relaxed);
        let reply = ws_place_orders("b".into(), batch_of(2), &mut session, &busy, None, None)
            .await
            .unwrap();
        assert_eq!(entries(&reply), vec![(100, 0, 6, 39), (101, 0, 6, 39)]);
        assert_eq!(
            busy.next_order_id.load(Ordering::Relaxed),
            next_id,
            "no id allocated"
        );
    }

    /// D12: a batch whose rows are owed while the persist queue is full
    /// publishes them after releasing the user's lock — another thread
    /// takes the lock meanwhile — and loses none of them.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn owed_batch_rows_wait_for_the_queue_outside_the_user_lock() {
        const USER: i64 = 8;
        const ORDERS: usize = 10;
        let state = AppState {
            // A full engine queue: the batch is refused after its ids.
            aeron_cmd_tx: Some(Arc::new(crossbeam_queue::ArrayQueue::new(1))),
            persist_pub: Some(Arc::new(crossbeam_queue::ArrayQueue::new(16))),
            ..crate::entry::rest::test_state(USER)
        };
        state
            .risk_engine
            .initialize_account(USER, 1_000_000 * 100_000_000);
        let busy = lightning_transport::wire::sbe::CancelOrderRequest {
            order_id: 0,
            participant_id: 0,
            response_stream_id: 0,
            _pad: [0; 4],
        };
        assert!(
            state
                .aeron_cmd_tx
                .as_ref()
                .unwrap()
                .push(lightning_transport::AeronCmd::Cancel(busy))
                .is_ok()
        );
        // Just below the gate: admitted, but the rows overflow the queue.
        let persist = state.persist_pub.clone().unwrap();
        let below_gate =
            persist.capacity() - crate::runtime::admission_headroom(persist.capacity()) - 1;
        for _ in 0..below_gate {
            assert!(persist.push(PersistFrame::zero()).is_ok());
        }
        assert!(below_gate + ORDERS > persist.capacity());

        let locks = crate::gateway_link::new_user_locks();
        let orders: Vec<serde_json::Value> = (0..ORDERS)
            .map(|i| {
                serde_json::json!({
                    "client_order_id": format!("b{i}"), "symbol": "BTC_USDT", "side": "buy",
                    "order_type": "limit", "price": "50000", "qty": "0.01",
                })
            })
            .collect();
        let batch = tokio::spawn({
            let (state, locks) = (state.clone(), locks.clone());
            async move {
                let mut session = WsSession::new();
                session.user_id = Some(USER);
                let lock = crate::gateway_link::user_state_lock(&locks, USER);
                ws_place_orders(
                    "batch".into(),
                    orders,
                    &mut session,
                    &state,
                    Some(lock),
                    None,
                )
                .await
            }
        });

        // The batch is waiting for queue room: the queue is full...
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !persist.is_full() {
            assert!(
                std::time::Instant::now() < deadline,
                "the batch never filled the queue"
            );
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(!batch.is_finished(), "rows are still owed");
        // ...and it holds neither of the user's locks.
        let lock = crate::gateway_link::user_state_lock(&locks, USER);
        assert!(
            lock.state.try_lock().is_ok(),
            "state lock free while waiting"
        );
        assert!(
            lock.replies.try_lock().is_ok(),
            "reply lock free while waiting"
        );

        // Draining lets every owed row through.
        let mut rows = Vec::new();
        while !batch.is_finished() || !persist.is_empty() {
            if let Some(frame) = persist.pop() {
                rows.extend(
                    frame
                        .as_order_upsert_v2()
                        .map(|p| (p.status, p.reason, p.source)),
                );
            } else {
                tokio::task::yield_now().await;
            }
        }
        batch.await.unwrap();
        assert_eq!(
            rows,
            vec![(6, 39, 2); ORDERS],
            "every order closed rejected / system_busy"
        );
        assert_eq!(
            state
                .risk_engine
                .account_snapshot(USER)
                .unwrap()
                .order_margin,
            0
        );
    }
}
