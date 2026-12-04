use super::*;

pub(crate) fn try_freeze_cache(
    cache: &crate::entry::rest::AccountCache,
    user_id: i64,
    asset: &str,
    amount: f64,
) -> bool {
    if amount <= 0.0 {
        return true;
    }
    let Some(mut entry) = cache.get_mut(&user_id) else {
        return false;
    };
    let Some(kv) = entry.get_mut(asset) else {
        return false;
    };
    let Ok(amount_atoms) = AmountAtoms::from_f64_round(amount) else {
        return false;
    };
    kv.try_freeze_atoms(amount_atoms.atoms())
}

pub(crate) fn release_cache_frozen(cache: &crate::entry::rest::AccountCache, user_id: i64, asset: &str, amount: f64) {
    if amount <= 0.0 {
        return;
    }
    if let Some(mut entry) = cache.get_mut(&user_id) {
        if let Some(kv) = entry.get_mut(asset) {
            if let Ok(amount_atoms) = AmountAtoms::from_f64_round(amount) {
                kv.release_atoms(amount_atoms.atoms());
            }
        }
    }
}

/// Run an authenticated command received on the OMS's internal route.
pub async fn handle_oms_order(
    user_id: i64,
    packet: &[u8],
    state: &AppState,
    personal_tx: &WsReplySender,
    owns_order: impl Fn(u64) -> bool,
    user_lock: &crate::gateway_link::UserLock,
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
    let invalid_cancel = match &message {
        Some(ClientMsg::CancelOrder { order_id }) => !owned(*order_id),
        Some(ClientMsg::BatchCancel { order_ids }) => !order_ids.iter().copied().all(owned),
        _ => false,
    };
    if invalid_cancel {
        return Some(ws_sbe::encode_error("order not found"));
    }
    match message {
        Some(message @ (ClientMsg::PlaceOrder { .. } | ClientMsg::CancelOrder { .. }
            | ClientMsg::PlaceOrders { .. } | ClientMsg::BatchCancel { .. }
            | ClientMsg::CancelAll | ClientMsg::CancelSymbol { .. } | ClientMsg::Ping)) => {
            let mut session = WsSession::new();
            session.user_id = Some(user_id);
            handle_client_message(message, &mut session, state, personal_tx, Some(user_lock)).await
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
                    crate::entry::rest::load_account_if_absent(state, claims.sub).await;
                }
                session.user_id = Some(claims.sub);
                state.user_tx.register_sender(claims.sub, personal_tx.clone());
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
                    if lightning_domain::counter_shard::is_user_owned_by_desk(user_id, state.desk_id)
                    {
                        crate::entry::rest::load_account_if_absent(state, user_id).await;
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

        ClientMsg::PlaceOrder {
            client_order_id,
            symbol,
            side,
            order_type,
            time_in_force,
            price,
            qty,
        } => {
            ws_place_order(
                client_order_id,
                symbol,
                side,
                order_type,
                time_in_force,
                price,
                qty,
                session,
                state,
                personal_tx,
                user_lock,
            ).await
        }

        ClientMsg::CancelSymbol { symbol } => {
            ws_cancel_symbol(symbol, session, state, personal_tx).await
        }

        ClientMsg::CancelAll => {
            ws_cancel_all(session, state, personal_tx).await
        }

        ClientMsg::CancelOrder { order_id } => {
            ws_cancel_order(order_id, session, state).await
        }

        ClientMsg::PlaceOrders { batch_id, orders } => {
            ws_place_orders(batch_id, orders, session, state, user_lock).await
        }

        ClientMsg::BatchCancel { order_ids } => {
            ws_batch_cancel(order_ids, session, state, personal_tx).await
        }
    }
}
