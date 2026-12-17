use super::*;

use crate::gateway_link::admission;

async fn bulk_reply(state: &AppState, user: i64, symbol: Option<String>) -> Option<Vec<u8>> {
    Some(match admission::cancel_all(state, user, symbol).await {
        Ok(n) => ws_sbe::encode_cancel_all_ok(n as u32),
        Err(reason) => ws_sbe::encode_error(reason.name()),
    })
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
    bulk_reply(state, user_id, Some(symbol)).await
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
    bulk_reply(state, user_id, None).await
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
    if let Err(reason) = admission::cancel(state, user_id, 1, false) {
        return Some(ws_sbe::encode_cancel_rejected(order_id as u64, reason));
    }
    let is_local_owner = is_user_owned_by_this_desk(state, user_id);

    // Only the owning desk resolves the order's route. Release funds on confirmation.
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
    let Some(cancel_req) = state.cancel_route(user_id, order_id) else {
        return Some(ws_sbe::encode_error("order not found or already closed"));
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
    if let Err(reason) = admission::cancel(state, user_id, order_ids.len() as u32, false) {
        return Some(ws_sbe::encode_error(reason.name()));
    }
    let mut rejected = Vec::new();
    let mut reqs = smallvec::SmallVec::new();
    for (index, id) in order_ids.into_iter().enumerate() {
        if let Some(req) = state.cancel_route(user_id, id) {
            reqs.push(req);
        } else {
            rejected.push(index as u16);
        }
    }
    let mut submitted = reqs.len() as u32;
    if submitted != 0 && state.aeron_cmd_tx.push(lightning_transport::AeronCmd::BatchCancel(reqs)).is_err() {
        submitted = 0;
    }
    Some(ws_sbe::encode_batch_cancel_result(submitted, &rejected))
}
