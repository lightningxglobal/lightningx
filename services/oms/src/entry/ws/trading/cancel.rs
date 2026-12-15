use super::*;

/// Cancel a specific list of orders by ID for `user_id`.
/// Sends all cancel requests to Aeron in one BatchCancel command. In Aeron mode,
/// DB/funds/WS updates wait for engine-confirmed CANCELLED events.
/// Returns the number of orders cancelled.
pub(crate) async fn batch_cancel_by_ids(
    user_id: i64,
    order_ids: &[i64],
    state: &AppState,
) -> usize {
    if order_ids.is_empty() {
        return 0;
    }

    // Aeron mode: send cancels directly to the engine without a DB round-trip.
    // The DB query was the dominant latency source (>500ms under load), causing
    // the market-maker's cancel confirmation timeout to fire before the cancel
    // even reached the engine.  Fund release / DB update happen via CancelConfirmed
    // when the engine's CANCELLED event arrives back through the Aeron spin thread.
    let aeron_cmd_tx = &state.aeron_cmd_tx;
    let reqs: smallvec::SmallVec<[lightning_transport::wire::sbe::CancelOrderRequest; 64]> =
        order_ids
            .iter()
            .map(|&id| lightning_transport::wire::sbe::CancelOrderRequest {
                order_id: id as u64,
                participant_id: user_id as u64,
                response_stream_id: state.response_stream_id,
                _pad: [0; 4],
            })
            .collect();
    if aeron_cmd_tx
        .push(lightning_transport::AeronCmd::BatchCancel(reqs))
        .is_ok()
    {
        order_ids.len()
    } else {
        0
    }
}

/// Cancel all open orders for `user_id`, optionally filtered to a single symbol.
/// Cancels each order. In Aeron mode, DB/funds/WS updates wait for
/// engine-confirmed CANCELLED events.
/// Returns the number of orders cancelled.
pub(crate) async fn bulk_cancel(
    user_id: i64,
    symbol: Option<&str>,
    state: &AppState,
) -> usize {
    let rows: Vec<i64> = match symbol {
        Some(sym) => sqlx::query_scalar(
            "SELECT id FROM orders_active_readable
             WHERE user_id=$1 AND symbol=$2 AND status IN (1, 2, 3)",
        )
        .bind(user_id)
        .bind(sym),
        None => sqlx::query_scalar(
            "SELECT id FROM orders_active_readable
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

    let aeron_cmd_tx = &state.aeron_cmd_tx;
    let mut reqs = smallvec::SmallVec::<
        [lightning_transport::wire::sbe::CancelOrderRequest; 64],
    >::new();
    for &id in &rows {
        reqs.push(lightning_transport::wire::sbe::CancelOrderRequest {
            order_id: id as u64,
            participant_id: user_id as u64,
            response_stream_id: state.response_stream_id,
            _pad: [0; 4],
        });
    }
    if aeron_cmd_tx
        .push(lightning_transport::AeronCmd::BatchCancel(reqs))
        .is_ok()
    {
        rows.len()
    } else {
        0
    }
}

pub(super) async fn ws_cancel_symbol(
    symbol: String,
    session: &mut WsSession,
    state: &AppState,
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
    tokio::spawn(async move {
        bulk_cancel(user_id, Some(&sym2), &state2).await;
    });
    Some(ws_sbe::encode_cancel_all_ok(0))
}

pub(super) async fn ws_cancel_all(
    session: &mut WsSession,
    state: &AppState,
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
    let n = bulk_cancel(user_id, None, state).await;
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
    let aeron_cmd_tx = &state.aeron_cmd_tx;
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
            response_stream_id:
                lightning_transport::aeron::aeron_channels::order_update_stream_for_desk(
                    owner_desk_id,
                ),
            _pad: [0; 4],
        };
        let msg =
            CounterForwardMsg::Cancel(CounterForwardCancel::new(state.desk_id, cancel_req));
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
    Some(ws_sbe::encode_cancel_submitted(order_id as u64, unix_now()))
}

pub(super) async fn ws_batch_cancel(
    order_ids: Vec<i64>,
    session: &mut WsSession,
    state: &AppState,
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
    let n = batch_cancel_by_ids(user_id, &order_ids, state).await;
    Some(ws_sbe::encode_batch_cancel_ok(n as u32))
}
