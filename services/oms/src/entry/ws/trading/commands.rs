use super::*;

/// Run an authenticated command received on the OMS's internal route.
#[cfg(test)]
pub(crate) async fn handle_oms_order(
    user_id: i64,
    packet: &[u8],
    state: &AppState,
    personal_tx: &WsReplySender,
    owns_order: impl Fn(u64) -> bool,
    user_lock: &crate::gateway_link::UserLock,
    admissions: Option<&mut crate::entry::admissions::Admissions>,
) -> Option<Vec<u8>> {
    handle_oms_order_traced(user_id, packet, state, personal_tx, owns_order, user_lock, admissions, 0, &mut false).await
}

/// `handle_oms_order` for a command that carries a latency-trace id. `trace_taken`
/// is set when the order reached the engine: its reply then carries the trace id,
/// and the immediate reply must not.
pub(crate) async fn handle_oms_order_traced(
    user_id: i64,
    packet: &[u8],
    state: &AppState,
    personal_tx: &WsReplySender,
    owns_order: impl Fn(u64) -> bool,
    user_lock: &crate::gateway_link::UserLock,
    admissions: Option<&mut crate::entry::admissions::Admissions>,
    trace_id: i64,
    trace_taken: &mut bool,
) -> Option<Vec<u8>> {
    if !is_user_owned_by_this_desk(state, user_id) {
        return Some(ws_sbe::encode_error("wrong OMS shard"));
    }
    let message = match packet.split_first() {
        Some((0, binary)) => ClientMsg::parse_binary(binary),
        Some((1, text)) => std::str::from_utf8(text).ok().and_then(ClientMsg::parse),
        _ => None,
    };
    let owned = |id: i64| u64::try_from(id).is_ok_and(&owns_order);
    match message {
        Some(ClientMsg::CancelOrder { order_id }) if !owned(order_id) => {
            Some(ws_sbe::encode_error("order not found"))
        }
        Some(ClientMsg::BatchCancel { mut order_ids }) => {
            // A fill can race a cancel. Keep the other orders in their original order.
            // Each JSON integer plus separator takes at least two bytes in a 64 KiB packet.
            let mut rejected = Vec::new();
            let mut index = 0u16;
            order_ids.retain(|&id| {
                let valid = owned(id);
                if !valid {
                    rejected.push(index);
                }
                index += 1;
                valid
            });
            let submitted = batch_cancel_by_ids(user_id, &order_ids, state, personal_tx).await;
            Some(ws_sbe::encode_batch_cancel_result(
                submitted as u32,
                &rejected,
            ))
        }
        Some(
            message @ (ClientMsg::PlaceOrder { .. }
            | ClientMsg::CancelOrder { .. }
            | ClientMsg::PlaceOrders { .. }
            | ClientMsg::CancelAll
            | ClientMsg::CancelSymbol { .. }
            | ClientMsg::Ping),
        ) => {
            let mut session = WsSession::new();
            session.user_id = Some(user_id);
            session.trace_id = trace_id;
            let reply = handle_client_message(
                message,
                &mut session,
                state,
                personal_tx,
                Some(user_lock),
                admissions,
            )
            .await;
            *trace_taken = trace_id != 0 && session.trace_id == 0;
            reply
        }
        _ => Some(ws_sbe::encode_error("unsupported OMS command")),
    }
}

pub(crate) async fn handle_client_message(
    msg: ClientMsg,
    session: &mut WsSession,
    state: &AppState,
    personal_tx: &WsReplySender,
    user_lock: Option<&crate::gateway_link::UserLock>,
    // Client order id dedupe: the split worker's; None = no dedupe
    // (single-desk WS).
    admissions: Option<&mut crate::entry::admissions::Admissions>,
) -> Option<Vec<u8>> {
    match msg {
        ClientMsg::Auth { token } => match user_service::verify_token(&token) {
            Ok(claims) => {
                if user_service::is_revoked(claims.sub) {
                    return Some(ws_sbe::encode_auth_error("token revoked"));
                }
                // Login may have happened on the account service, so this
                // process may never have seen the user.
                if lightning_domain::counter_shard::is_user_owned_by_desk(claims.sub, state.desk_id)
                {
                    crate::entry::rest::load_account_if_absent(state, claims.sub);
                }
                session.user_id = Some(claims.sub);
                state
                    .user_tx
                    .register_sender(claims.sub, personal_tx.clone());
                Some(ws_sbe::encode_auth_ok(claims.sub))
            }
            Err(e) => Some(ws_sbe::encode_auth_error(&e.to_string())),
        },

        ClientMsg::ApiKeyAuth {
            api_key,
            timestamp,
            signature,
        } => {
            // Signed flow when both fields are present; bare flow only
            // works for legacy keys without a signing secret.
            let verified = match (&timestamp, &signature) {
                (Some(ts), Some(sig)) => {
                    user_service::verify_api_key_signed(&state.db, &api_key, ts, sig).await
                }
                _ => user_service::verify_api_key(&state.db, &api_key).await,
            };
            match verified {
                Ok(user_id) => {
                    if lightning_domain::counter_shard::is_user_owned_by_desk(
                        user_id,
                        state.desk_id,
                    ) {
                        crate::entry::rest::load_account_if_absent(state, user_id);
                    }
                    session.user_id = Some(user_id);
                    state.user_tx.register_sender(user_id, personal_tx.clone());
                    Some(ws_sbe::encode_auth_ok(user_id))
                }
                Err(e) => Some(ws_sbe::encode_auth_error(&e.to_string())),
            }
        }

        ClientMsg::Subscribe { channels } => {
            if !state.public_market_data_enabled {
                return Some(ws_sbe::encode_error(
                    "Public market data is served by market-data-gateway",
                ));
            }
            // Collect depth + ticker symbols before moving `channels` into the
            // subscribed set, so we can push an immediate snapshot for each.
            let depth_symbols: Vec<String> = channels
                .iter()
                .filter_map(|c| c.strip_prefix("depth.").map(str::to_string))
                .collect();
            let ticker_symbols: Vec<String> = channels
                .iter()
                .filter_map(|c| c.strip_prefix("ticker.").map(str::to_string))
                .collect();
            for ch in channels {
                session.subscribed.insert(ch);
            }
            for sym in depth_symbols {
                // In standalone mode: push from engine. In Aeron mode: push from last_depth cache.
                if let Some(engines) = &state.engines {
                    if let Some(engine) = engines.get(&sym) {
                        let _ = personal_tx.try_send((build_depth_sbe(engine.value(), &sym), 0));
                    }
                } else if let Some(depth_bytes) = state.last_depth.get(&sym) {
                    // last_depth now stores SBE bytes — clone and send directly.
                    let _ = personal_tx.try_send((depth_bytes.to_vec(), 0));
                }
            }
            for sym in ticker_symbols {
                if let Some(ticker_bytes) = state.last_ticker.get(&sym) {
                    // last_ticker now stores SBE bytes — clone and send directly.
                    let _ = personal_tx.try_send((ticker_bytes.to_vec(), 0));
                }
            }
            None
        }

        ClientMsg::Unsubscribe { channels } => {
            for ch in channels {
                session.subscribed.remove(&ch);
            }
            None
        }

        ClientMsg::Ping => Some(ws_sbe::encode_pong()),

        ClientMsg::PlaceOrder(input) => {
            ws_place_order(input, session, state, personal_tx, user_lock, admissions).await
        }

        ClientMsg::CancelSymbol { symbol } => {
            ws_cancel_symbol(symbol, session, state, personal_tx).await
        }

        ClientMsg::CancelAll => ws_cancel_all(session, state, personal_tx).await,

        ClientMsg::CancelOrder { order_id } => ws_cancel_order(order_id, session, state).await,

        ClientMsg::PlaceOrders { batch_id, orders } => {
            ws_place_orders(batch_id, orders, session, state, user_lock, admissions).await
        }

        ClientMsg::BatchCancel { order_ids } => {
            ws_batch_cancel(order_ids, session, state, personal_tx).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_transport::AeronCmd;

    async fn command(state: &AppState, json: &str) -> Vec<u8> {
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        let locks = crate::gateway_link::new_user_locks();
        let mut packet = vec![1];
        packet.extend_from_slice(json.as_bytes());
        handle_oms_order(
            7,
            &packet,
            state,
            &WsReplySender::Tokio(tx),
            |id| matches!(id, 10 | 20),
            crate::gateway_link::user_state_lock(&locks, 7),
            None,
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn batch_cancel_forwards_only_active_owned_orders_in_input_order() {
        let state = crate::entry::rest::test_state(7);
        let queue = state.aeron_cmd_tx.as_ref().unwrap();
        let reply = command(
            &state,
            r#"{"type":"batch_cancel","order_ids":[20,11,10,11,-1]}"#,
        )
        .await;
        assert_eq!(
            reply,
            [ws_sbe::BATCH_CANCEL_OK, 2, 0, 0, 0, 1, 0, 3, 0, 4, 0]
        );
        let Some(AeronCmd::BatchCancel(batch)) = queue.pop() else {
            panic!("missing valid cancellations");
        };
        assert_eq!(batch.len(), 2);
        assert_eq!([batch[0].order_id, batch[1].order_id], [20, 10]);
        assert!(batch.iter().all(|r| r.participant_id == 7));
        assert!(queue.is_empty());
    }

    #[tokio::test]
    async fn batch_cancel_rejections_fit_the_gateway_packet() {
        let state = crate::entry::rest::test_state(7);
        let json =
            serde_json::json!({"type":"batch_cancel", "order_ids":vec![1; 32_740]}).to_string();
        let reply = command(&state, &json).await;
        assert_eq!(reply.len(), 5 + 2 * 32_740);
        assert!(reply.len() < json.len());
        assert_eq!(&reply[reply.len() - 2..], &32_739u16.to_le_bytes());
    }

    #[tokio::test]
    async fn batch_cancel_preserves_valid_ack_and_never_queues_invalid_input() {
        let state = crate::entry::rest::test_state(7);
        let queue = state.aeron_cmd_tx.as_ref().unwrap();
        let reply = command(&state, r#"{"type":"batch_cancel","order_ids":[11,12]}"#).await;
        assert_eq!(reply, [ws_sbe::BATCH_CANCEL_OK, 0, 0, 0, 0, 0, 0, 1, 0]);
        for json in [
            r#"{"type":"cancel_order","order_id":11}"#,
            r#"{"type":"batch_cancel","order_ids":[10,"bad",20]}"#,
        ] {
            assert_eq!(command(&state, json).await[0], ws_sbe::ERROR_MSG);
        }
        assert!(queue.is_empty());
        let valid = r#"{"type":"batch_cancel","order_ids":[10,20]}"#;
        for _ in 0..queue.capacity() {
            assert_eq!(
                command(&state, valid).await,
                ws_sbe::encode_batch_cancel_ok(2)
            );
        }
        let reply = command(&state, r#"{"type":"batch_cancel","order_ids":[11,10]}"#).await;
        assert_eq!(reply, [ws_sbe::BATCH_CANCEL_OK, 0, 0, 0, 0, 0, 0]);
    }
}
