use super::*;

pub(super) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

pub(super) fn wrong_counter_shard_message(user_id: i64, desk_id: u16) -> String {
    let owner = lightning_domain::counter_shard::owner_shard_for_user_id(user_id);
    format!(
        "wrong counter shard: user_id={} owner_shard_id={} desk_id={}",
        user_id, owner, desk_id
    )
}

#[inline]
pub(super) fn is_user_owned_by_this_desk(state: &AppState, user_id: i64) -> bool {
    lightning_domain::counter_shard::is_user_owned_by_desk(user_id, state.desk_id)
}

/// An order refused before it got an id: ORDER_REJECTED with its reason.
pub(super) fn order_rejected(
    reason: OrderReason,
    client_order_id: Option<ClientOrderId>,
) -> Option<Vec<u8>> {
    Some(ws_sbe::encode_order_rejected(
        reason,
        client_order_id.as_ref(),
    ))
}

/// The ORDER_UPDATE timestamp: Unix milliseconds now.
pub(super) fn now_ms() -> u64 {
    crate::runtime::now_ms() as u64
}

// ─── Per-connection session state ─────────────────────────────────────────────

pub(crate) struct WsSession {
    pub(super) user_id: Option<i64>,
    pub(super) subscribed: HashSet<String>,
    /// Latency-trace id of the command being handled (0 = untraced).
    pub(super) trace_id: i64,
}

impl WsSession {
    pub(super) fn new() -> Self {
        Self {
            user_id: None,
            subscribed: HashSet::new(),
            trace_id: 0,
        }
    }
}

// ─── Upgrade handler ──────────────────────────────────────────────────────────

pub async fn ws_handler(State(state): State<AppState>, mut req: Request) -> Response {
    // A non-WS GET (e.g. curl, health probe) hits the same /ws route — never
    // panic on bad-shape requests. Return 400 instead so a stray client can't
    // take down the entire desk-server (we measured one curl request crashing
    // the whole process via this expect()).
    let (response, fut) = match upgrade::upgrade(&mut req) {
        Ok(v) => v,
        Err(e) => {
            tracing::debug!("WS upgrade rejected: {e}");
            return Response::builder()
                .status(400)
                .body(axum::body::Body::from(format!("WS upgrade rejected: {e}")))
                .unwrap();
        }
    };
    tokio::spawn(async move {
        match fut.await {
            Ok(mut socket) => {
                use std::sync::atomic::{AtomicU64, Ordering};
                static CONN_ID_GEN: AtomicU64 = AtomicU64::new(1);
                let conn_id = CONN_ID_GEN.fetch_add(1, Ordering::Relaxed);

                let batch_limit = crate::conn::write_actor::ws_write_batch_limit();
                let queue_cap = ws_personal_queue_cap();
                let (ws_read, registration) = if batch_limit == 1 {
                    socket.set_writev(true);
                    socket.set_auto_close(false);
                    socket.set_auto_pong(false);
                    let (read, write) = socket.split(tio::split);
                    let registration =
                        state
                            .write_pool
                            .register(write, queue_cap, state.tracer.clone());
                    (read, registration)
                } else {
                    let (read, write) = tio::split(socket.into_inner());
                    let (mut read, _) = fastwebsockets::after_handshake_split(
                        read,
                        tio::sink(),
                        fastwebsockets::Role::Server,
                    );
                    read.set_auto_close(false);
                    read.set_auto_pong(false);
                    let registration = state.write_pool.register_batched(
                        write,
                        batch_limit,
                        queue_cap,
                        state.tracer.clone(),
                    );
                    (read, registration)
                };
                let Some((personal_tx, ctrl_tx)) = registration else {
                    return;
                };
                let subscriptions = Arc::new(RwLock::new(HashSet::new()));
                state.read_pool.register(ReadConn {
                    conn_id,
                    ws_read,
                    state: state.clone(),
                    personal_tx,
                    ctrl_tx,
                    subscriptions,
                });
            }
            Err(e) => tracing::error!("WS upgrade error: {e}"),
        }
    });
    response.map(|_| axum::body::Body::empty())
}

// ─── Socket loop ──────────────────────────────────────────────────────────────

pub async fn read_conn_loop(
    conn: ReadConn,
    actor_conns: Arc<ActorConnMap<u64, ConnMarketInfo>>,
    actor_sub_count: Arc<std::sync::atomic::AtomicUsize>,
) {
    let ReadConn {
        conn_id,
        mut ws_read,
        state,
        personal_tx,
        ctrl_tx,
        subscriptions,
    } = conn;

    // send_fn: required by WebSocketRead::read_frame API but never called
    // because auto_close=false and auto_pong=false suppress all auto-sends.
    let mut noop_send =
        |_frame: Frame<'static>| std::future::ready(Ok::<(), fastwebsockets::WebSocketError>(()));

    let mut session = WsSession::new();
    let reply_sender = WsReplySender::Tokio(personal_tx.clone());

    let mut market_registered = false;

    // ── Heartbeat ────────────────────────────────────────────────────────────
    // Send a WS-level Ping every 30s; kick if no Pong received by the next
    // interval. Jitter based on conn_id spreads 20K timers evenly across
    // the full 30s window, preventing thundering-herd wakeups.
    const PING_INTERVAL: Duration = Duration::from_secs(30);
    let jitter = Duration::from_millis(conn_id % 30_000);
    let mut ping_interval = {
        let start = tokio::time::Instant::now() + jitter;
        tokio::time::interval_at(start, PING_INTERVAL)
    };
    let mut waiting_pong = false;

    'conn: loop {
        tokio::select! {
            biased;

            // Incoming message from client — reads drive all control flow.
            frame = ws_read.read_frame(&mut noop_send) => {
                match frame {
                    Ok(frame) => match frame.opcode {
                        OpCode::Text => {
                            let text = match std::str::from_utf8(&frame.payload) {
                                Ok(t) => t,
                                Err(_) => continue 'conn,
                            };
                            let msg = match ClientMsg::parse(text) {
                                Some(m) => m,
                                None => {
                                    let _ = personal_tx.try_send((ws_sbe::encode_error("Invalid message format"), 0));
                                    continue 'conn;
                                }
                            };
                            let was_subscribed = !session.subscribed.is_empty();
                            if let Some(reply) = handle_client_message(
                                msg, &mut session, &state, &reply_sender, None, None,
                            ).await {
                                if !enqueue_inline_reply(&personal_tx, reply).await {
                                    break 'conn;
                                }
                            }
                            if let Ok(mut subs) = subscriptions.write() {
                                *subs = session.subscribed.clone();
                            }
                            let now_subscribed = !session.subscribed.is_empty();
                            if !was_subscribed && now_subscribed {
                                actor_sub_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                state.market_fanout.increment_subscriber();
                                market_registered = true;
                            } else if was_subscribed && !now_subscribed {
                                actor_sub_count.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                                state.market_fanout.decrement_subscriber();
                                market_registered = false;
                            }
                        }
                        OpCode::Binary => {
                            let msg = match ClientMsg::parse_binary(&frame.payload) {
                                Some(m) => m,
                                None => continue 'conn,
                            };
                            if let Some(reply) = handle_client_message(
                                msg, &mut session, &state, &reply_sender, None, None,
                            ).await {
                                if !enqueue_inline_reply(&personal_tx, reply).await {
                                    break 'conn;
                                }
                            }
                        }
                        OpCode::Ping => {
                            // Forward Pong via write actor channel.
                            let _ = ctrl_tx.try_send(crate::conn::write_actor::WsCtrl::Pong(
                                frame.payload.to_vec(),
                            ));
                        }
                        // Client's Pong in response to our heartbeat Ping.
                        OpCode::Pong => {
                            waiting_pong = false;
                        }
                        OpCode::Close => break 'conn,
                        _ => {}
                    }
                    Err(_) => break 'conn,
                }
            }

            // Heartbeat tick: send Ping; kick if previous Ping was not answered.
            _ = ping_interval.tick() => {
                if waiting_pong {
                    // Client missed the previous ping — consider it dead.
                    tracing::debug!(conn_id, "heartbeat timeout, closing connection");
                    break 'conn;
                }
                let _ = ctrl_tx.try_send(crate::conn::write_actor::WsCtrl::Ping);
                waiting_pong = true;
            }

        }
    }

    // Dropping personal_tx + ctrl_tx signals write_conn_loop to exit cleanly.

    // Remove from actor's market registry so the actor stops sending to this conn.
    actor_conns.remove(&conn_id);
    if market_registered {
        actor_sub_count.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        state.market_fanout.decrement_subscriber();
    }
    if let Some(uid) = session.user_id {
        state.user_tx.unregister(uid);
    }
}

// ─── Per-message handler ──────────────────────────────────────────────────────

// Wait only on this connection's writer when its reply queue is full.
pub(super) async fn enqueue_inline_reply(
    tx: &mpsc::Sender<(Vec<u8>, u64)>,
    reply: Vec<u8>,
) -> bool {
    tx.send((reply, 0)).await.is_ok()
}
