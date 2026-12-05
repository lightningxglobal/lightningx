use super::*;

/// Cancel a specific list of orders by ID for `user_id`.
/// Sends all cancel requests to Aeron in one BatchCancel command. In Aeron mode,
/// DB/funds/WS updates wait for engine-confirmed CANCELLED events.
/// Returns the number of orders cancelled.
pub(crate) async fn batch_cancel_by_ids(
    user_id: i64,
    order_ids: &[i64],
    state: &AppState,
    personal_tx: &WsReplySender,
) -> usize {
    if order_ids.is_empty() {
        return 0;
    }

    // Aeron mode: send cancels directly to the engine without a DB round-trip.
    // The DB query was the dominant latency source (>500ms under load), causing
    // the market-maker's cancel confirmation timeout to fire before the cancel
    // even reached the engine.  Fund release / DB update happen via CancelConfirmed
    // when the engine's CANCELLED event arrives back through the Aeron spin thread.
    if state.engines.is_none() {
        if let Some(aeron_cmd_tx) = &state.aeron_cmd_tx {
            let reqs: smallvec::SmallVec<[lightning_transport::wire::sbe::CancelOrderRequest; 64]> = order_ids
                .iter()
                .map(|&id| lightning_transport::wire::sbe::CancelOrderRequest {
                    order_id: id as u64,
                    participant_id: user_id as u64,
                    response_stream_id: state.response_stream_id,
                    _pad: [0; 4],
                })
                .collect();
            return if aeron_cmd_tx
                .push(lightning_transport::AeronCmd::BatchCancel(reqs))
                .is_ok()
            {
                order_ids.len()
            } else {
                0
            };
        }
    }

    // Standalone mode: query DB to get order details for synchronous fund release.
    #[derive(sqlx::FromRow)]
    struct OpenOrder {
        id: i64,
        symbol: String,
        side: String,
        freeze_price: f64,
        quantity: f64,
        filled: f64,
    }

    let rows: Vec<OpenOrder> = sqlx::query_as(
        "SELECT id, symbol, CASE side WHEN 1 THEN 'buy' ELSE 'sell' END AS side,
                COALESCE(price_atoms, 0)::float8 / 1e8::float8 AS freeze_price,
                quantity_atoms::float8 / 1e8::float8 AS quantity, filled_atoms::float8 / 1e8::float8 AS filled FROM orders
         WHERE id = ANY($1) AND user_id = $2 AND status IN (1, 2, 3)",
    )
    .bind(order_ids)
    .bind(user_id)
    .fetch_all(state.db.as_ref())
    .await
    .unwrap_or_default();

    if rows.is_empty() {
        return 0;
    }

    if let Some(engines) = &state.engines {
        for order in &rows {
            if let Some(engine) = engines.get(&order.symbol) {
                let _ = {
                    let mut eng = engine.lock().unwrap();
                    eng.cancel_order(order.id as u64)
                };
            }
        }
    }

    // Batch UPDATE all matching orders in one query.
    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let _ = sqlx::query(
        "UPDATE orders SET status = 5, reason = 1, updated_at = NOW()
         WHERE id = ANY($1) AND status IN (1, 2, 3)",
    )
    .bind(&ids[..])
    .execute(state.db.as_ref())
    .await;

    let repo = lightning_storage::pg::account_repository::AccountRepository::new(state.db.as_ref());
    let ts = unix_now();
    let count = rows.len();

    for order in rows {
        let remaining = (order.quantity - order.filled).max(0.0);
        let (base_asset, quote_asset) = order.symbol.split_once('_').unwrap_or(("BTC", "USDT"));

        if order.side == "buy" {
            if order.freeze_price > 0.0 && remaining > 0.0 {
                let _ = repo
                    .release_frozen(user_id, quote_asset, order.freeze_price * remaining)
                    .await;
            }
        } else if remaining > 0.0 {
            let _ = repo.release_frozen(user_id, base_asset, remaining).await;
        }

        let _ = personal_tx.try_send((
            ws_sbe::encode_order_update(
                order.id as u64,
                0,
                ws_sbe::WS_STATUS_CANCELED,
                order.filled,
                0.0,
                ts,
            ),
            0,
        ));
    }

    count
}

/// Cancel all open orders for `user_id`, optionally filtered to a single symbol.
/// Cancels each order. In Aeron mode, DB/funds/WS updates wait for
/// engine-confirmed CANCELLED events.
/// Returns the number of orders cancelled.
pub(crate) async fn bulk_cancel(
    user_id: i64,
    symbol: Option<&str>,
    state: &AppState,
    personal_tx: &WsReplySender,
) -> usize {
    #[derive(sqlx::FromRow)]
    struct OpenOrder {
        id: i64,
        symbol: String,
        side: String,
        freeze_price: f64,
        quantity: f64,
        filled: f64,
    }

    let rows: Vec<OpenOrder> = match symbol {
        Some(sym) => sqlx::query_as(
            "SELECT id, symbol, CASE side WHEN 1 THEN 'buy' ELSE 'sell' END AS side,
                    COALESCE(price_atoms, 0)::float8 / 1e8::float8 AS freeze_price,
                    quantity_atoms::float8 / 1e8::float8 AS quantity, filled_atoms::float8 / 1e8::float8 AS filled FROM orders
             WHERE user_id=$1 AND symbol=$2 AND status IN (1, 2, 3)",
        )
        .bind(user_id)
        .bind(sym),
        None => sqlx::query_as(
            "SELECT id, symbol, CASE side WHEN 1 THEN 'buy' ELSE 'sell' END AS side,
                    COALESCE(price_atoms, 0)::float8 / 1e8::float8 AS freeze_price,
                    quantity_atoms::float8 / 1e8::float8 AS quantity, filled_atoms::float8 / 1e8::float8 AS filled FROM orders
             WHERE user_id=$1 AND status IN (1, 2, 3)",
        )
        .bind(user_id),
    }
    .fetch_all(state.db.as_ref())
    .await
    .unwrap_or_default();

    if rows.is_empty() {
        return 0;
    }

    if state.engines.is_none() {
        if let Some(aeron_cmd_tx) = &state.aeron_cmd_tx {
            let mut reqs = smallvec::SmallVec::<[lightning_transport::wire::sbe::CancelOrderRequest; 64]>::new();
            for order in &rows {
                reqs.push(lightning_transport::wire::sbe::CancelOrderRequest {
                    order_id: order.id as u64,
                    participant_id: user_id as u64,
                    response_stream_id: state.response_stream_id,
                    _pad: [0; 4],
                });
            }
            return if aeron_cmd_tx
                .push(lightning_transport::AeronCmd::BatchCancel(reqs))
                .is_ok()
            {
                rows.len()
            } else {
                0
            };
        }
    }

    if let Some(engines) = &state.engines {
        for order in &rows {
            if let Some(engine) = engines.get(&order.symbol) {
                let _ = {
                    let mut eng = engine.lock().unwrap();
                    eng.cancel_order(order.id as u64)
                };
            }
        }
    }

    // Batch UPDATE all matching orders in one query.
    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let _ = sqlx::query(
        "UPDATE orders SET status = 5, reason = 1, updated_at = NOW()
         WHERE id = ANY($1) AND status IN (1, 2, 3)",
    )
    .bind(&ids[..])
    .execute(state.db.as_ref())
    .await;

    let repo = lightning_storage::pg::account_repository::AccountRepository::new(state.db.as_ref());
    let ts = unix_now();
    let count = rows.len();

    for order in rows {
        let remaining = (order.quantity - order.filled).max(0.0);

        // Release frozen funds for the unfilled portion.
        let (base_asset, quote_asset) = order.symbol.split_once('_').unwrap_or(("BTC", "USDT"));

        if order.side == "buy" {
            if order.freeze_price > 0.0 && remaining > 0.0 {
                let _ = repo
                    .release_frozen(user_id, quote_asset, order.freeze_price * remaining)
                    .await;
            }
        } else if remaining > 0.0 {
            let _ = repo.release_frozen(user_id, base_asset, remaining).await;
        }

        // Push order_update to the caller's personal channel.
        let _ = personal_tx.try_send((
            ws_sbe::encode_order_update(
                order.id as u64,
                0,
                ws_sbe::WS_STATUS_CANCELED,
                order.filled,
                0.0,
                ts,
            ),
            0,
        ));
    }

    count
}

pub(super) async fn ws_cancel_symbol(
    symbol: String,
    session: &mut WsSession,
    state: &AppState,
    personal_tx: &WsReplySender,
) -> Option<Vec<u8>> {
    let user_id = match session.user_id {
        Some(id) => id,
        None => return Some(ws_sbe::encode_error("Not authenticated")),
    };
    if !is_user_owned_by_this_desk(state, user_id) {
        return Some(ws_sbe::encode_error(&wrong_counter_shard_message(
            user_id,
            state.desk_id,
        )));
    }
    // Run in background so the WS handler is not blocked on DB operations.
    // This lets queued place_order messages be processed immediately.
    let state2 = state.clone();
    let sym2 = symbol.clone();
    let ptx2 = personal_tx.clone();
    tokio::spawn(async move {
        bulk_cancel(user_id, Some(&sym2), &state2, &ptx2).await;
    });
    Some(ws_sbe::encode_cancel_all_ok(0))
}

pub(super) async fn ws_cancel_all(
    session: &mut WsSession,
    state: &AppState,
    personal_tx: &WsReplySender,
) -> Option<Vec<u8>> {
    let user_id = match session.user_id {
        Some(id) => id,
        None => return Some(ws_sbe::encode_error("Not authenticated")),
    };
    if !is_user_owned_by_this_desk(state, user_id) {
        return Some(ws_sbe::encode_error(&wrong_counter_shard_message(
            user_id,
            state.desk_id,
        )));
    }
    let n = bulk_cancel(user_id, None, state, &personal_tx).await;
    Some(ws_sbe::encode_cancel_all_ok(n as u32))
}

pub(super) async fn ws_cancel_order(
    order_id: i64,
    session: &mut WsSession,
    state: &AppState,
) -> Option<Vec<u8>> {
    let user_id = match session.user_id {
        Some(id) => id,
        None => return Some(ws_sbe::encode_error("Not authenticated")),
    };
    if let Err(reason) = state
        .rate_limiter
        .try_consume(user_id, crate::entry::rate_limit::OpClass::Cancel)
    {
        return Some(ws_sbe::encode_error(reason));
    }
    let is_local_owner = is_user_owned_by_this_desk(state, user_id);

    // ── Aeron fast path: forward cancel immediately, no DB on the hot
    // path. Fund release + PG DELETE happen when engine's CANCELED
    // event lands in the spin thread → BatchCancelConfirmed (already
    // covered there). The old "SELECT then send" sequence added a
    // ~1ms PG round-trip per single-order cancel for nothing — the
    // engine doesn't need the metadata to cancel.
    if state.engines.is_none() {
        if let Some(aeron_cmd_tx) = &state.aeron_cmd_tx {
            if !is_local_owner {
                let Some(counter_forward_tx) = &state.counter_forward_tx else {
                    return Some(ws_sbe::encode_error(&wrong_counter_shard_message(
                        user_id,
                        state.desk_id,
                    )));
                };
                let owner_desk_id = owner_shard_for_user_id(user_id);
                let cancel_req = lightning_transport::wire::sbe::CancelOrderRequest {
                    order_id: order_id as u64,
                    participant_id: user_id as u64,
                    response_stream_id: lightning_transport::aeron::aeron_channels::order_update_stream_for_desk(
                        owner_desk_id,
                    ),
                    _pad: [0; 4],
                };
                let msg = CounterForwardMsg::Cancel(CounterForwardCancel::new(
                    state.desk_id,
                    cancel_req,
                ));
                if counter_forward_tx.push(msg).is_err() {
                    return Some(ws_sbe::encode_error("system busy"));
                }
                return Some(ws_sbe::encode_cancel_submitted(order_id as u64, unix_now()));
            }
            let cancel_req = lightning_transport::wire::sbe::CancelOrderRequest {
                order_id: order_id as u64,
                participant_id: user_id as u64,
                response_stream_id: state.response_stream_id,
                _pad: [0; 4],
            };
            if aeron_cmd_tx
                .push(lightning_transport::AeronCmd::Cancel(cancel_req))
                .is_err()
            {
                return Some(ws_sbe::encode_error("system busy"));
            }
            return Some(ws_sbe::encode_cancel_submitted(order_id as u64, unix_now()));
        }
    }

    // ── Standalone path: still needs the SELECT + freeze release
    // because there's no spin thread to do it. Kept inline below.
    if !is_local_owner {
        return Some(ws_sbe::encode_error(&wrong_counter_shard_message(
            user_id,
            state.desk_id,
        )));
    }
    let order_row = sqlx::query(
        "SELECT symbol, CASE side WHEN 1 THEN 'buy' ELSE 'sell' END AS side,
                price_atoms::float8 / 1e8::float8 AS price, quantity_atoms::float8 / 1e8::float8 AS quantity,
                filled_atoms::float8 / 1e8::float8 AS filled FROM orders
         WHERE id = $1 AND user_id = $2 AND status IN (1, 2, 3)",
    )
    .bind(order_id)
    .bind(user_id)
    .fetch_optional(state.db.as_ref())
    .await;

    let order_row = match order_row {
        Ok(Some(r)) => r,
        Ok(None) => return Some(ws_sbe::encode_error("Order not found or already closed")),
        Err(e) => return Some(ws_sbe::encode_error(&e.to_string())),
    };

    use sqlx::Row;
    let symbol: String = order_row.get("symbol");
    let side: String = order_row.get("side");
    let price: Option<f64> = order_row.get("price");
    let quantity: f64 = order_row.get("quantity");
    let filled: f64 = order_row.get("filled");
    let remaining = quantity - filled;

    // Update DB status.
    let db_result = sqlx::query(
        "UPDATE orders SET status = 5, reason = 1, updated_at = NOW()
         WHERE id = $1 AND status IN (1, 2, 3)",
    )
    .bind(order_id)
    .execute(state.db.as_ref())
    .await;

    if let Err(e) = db_result {
        return Some(ws_sbe::encode_error(&e.to_string()));
    }

    // Best-effort cancel in engine (standalone) or via Aeron (desk mode).
    if let Some(engines) = &state.engines {
        if let Some(engine) = engines.get(&symbol) {
            let _ = {
                let mut eng = engine.lock().unwrap();
                eng.cancel_order(order_id as u64)
            };
        }
    } else if let Some(aeron_cmd_tx) = &state.aeron_cmd_tx {
        let cancel_req = lightning_transport::wire::sbe::CancelOrderRequest {
            order_id: order_id as u64,
            participant_id: user_id as u64,
            response_stream_id: state.response_stream_id,
            _pad: [0; 4],
        };
        let _ = aeron_cmd_tx.push(lightning_transport::AeronCmd::Cancel(cancel_req));
    }

    // Release frozen funds for the unfilled portion.
    let (base_asset, quote_asset) = symbol.split_once('_').unwrap_or(("BTC", "USDT"));
    let repo = AccountRepository::new(state.db.as_ref());
    let released_asset = if side == "buy" {
        let freeze_price = price.unwrap_or(0.0);
        if freeze_price > 0.0 && remaining > 0.0 {
            let _ = repo
                .release_frozen(user_id, quote_asset, freeze_price * remaining)
                .await;
        }
        quote_asset
    } else {
        if remaining > 0.0 {
            let _ = repo.release_frozen(user_id, base_asset, remaining).await;
        }
        base_asset
    };

    // Push balance_update so the frontend OrderForm reflects freed-up funds.
    for asset in [
        released_asset,
        if released_asset == base_asset {
            quote_asset
        } else {
            base_asset
        },
    ] {
        if let Ok(acc) = repo.get_account(user_id, asset).await {
            if let Some(tx) = state.user_tx.get(user_id) {
                let _ = tx.try_send((
                    ws_sbe::encode_balance_update(
                        &acc.asset,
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

    Some(ws_sbe::encode_order_update(
        order_id as u64,
        0,
        ws_sbe::WS_STATUS_CANCELED,
        0.0,
        0.0,
        unix_now(),
    ))
}

pub(super) async fn ws_batch_cancel(
    order_ids: Vec<i64>,
    session: &mut WsSession,
    state: &AppState,
    personal_tx: &WsReplySender,
) -> Option<Vec<u8>> {
    let user_id = match session.user_id {
        Some(id) => id,
        None => return Some(ws_sbe::encode_error("Not authenticated")),
    };
    if !is_user_owned_by_this_desk(state, user_id) {
        return Some(ws_sbe::encode_error(&wrong_counter_shard_message(
            user_id,
            state.desk_id,
        )));
    }
    if order_ids.is_empty() {
        return Some(ws_sbe::encode_batch_cancel_ok(0));
    }
    let n = batch_cancel_by_ids(user_id, &order_ids, state, &personal_tx).await;
    Some(ws_sbe::encode_batch_cancel_ok(n as u32))
}
