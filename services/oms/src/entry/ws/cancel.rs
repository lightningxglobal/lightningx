use super::*;

/// Cancel a specific list of orders by ID for `user_id`.
/// Sends all cancel requests to Aeron in one BatchCancel command. In Aeron mode,
/// DB/funds/WS updates wait for engine-confirmed CANCELLED events.
/// Returns the number of orders cancelled.
pub(super) async fn batch_cancel_by_ids(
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
        "SELECT id, symbol, side,
                COALESCE(freeze_price, COALESCE(price, 0.0)) as freeze_price,
                quantity, filled FROM orders
         WHERE id = ANY($1) AND user_id = $2 AND status IN ('PENDING','TRADING')",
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
    let _ =
        sqlx::query("DELETE FROM orders WHERE id = ANY($1) AND status IN ('PENDING','TRADING')")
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
pub(super) async fn bulk_cancel(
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
            "SELECT id, symbol, side,
                    COALESCE(freeze_price, COALESCE(price, 0.0)) as freeze_price,
                    quantity, filled FROM orders
             WHERE user_id=$1 AND symbol=$2 AND status IN ('PENDING','TRADING')",
        )
        .bind(user_id)
        .bind(sym),
        None => sqlx::query_as(
            "SELECT id, symbol, side,
                    COALESCE(freeze_price, COALESCE(price, 0.0)) as freeze_price,
                    quantity, filled FROM orders
             WHERE user_id=$1 AND status IN ('PENDING','TRADING')",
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
    let _ =
        sqlx::query("DELETE FROM orders WHERE id = ANY($1) AND status IN ('PENDING','TRADING')")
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
