use super::*;

/// Appends one unmasked server frame to a write batch.
impl From<Vec<u8>> for Reply {
    fn from(payload: Vec<u8>) -> Self {
        Self { payload, trace_id: 0 }
    }
}

fn note_trace(ids: &mut Vec<(i32, i64)>, reply: &Reply, timings: bool) {
    if reply.trace_id != 0 {
        let ack = timings && reply.payload.first() == Some(&ws_sbe::ORDER_SUBMITTED);
        ids.push((if ack { trace::MS_GW_ACK_WRITTEN } else { trace::MS_GW_WS_WRITTEN }, reply.trace_id));
    }
}

#[test]
fn replies_in_one_write_keep_distinct_endpoints_in_either_order() {
    let mut ids = Vec::new();
    for ty in [ws_sbe::ORDER_UPDATE, ws_sbe::ORDER_SUBMITTED] {
        note_trace(&mut ids, &Reply { payload: vec![ty], trace_id: 42 }, true);
    }
    assert_eq!(ids, [(trace::MS_GW_WS_WRITTEN, 42), (trace::MS_GW_ACK_WRITTEN, 42)]);
}

static TRACE_SAMPLE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 0 (untraced) unless tracing is on and this order is in the sample (`TRACE_SAMPLE_PERCENT`, default 10).
fn new_trace_id(gateway_id: u16) -> i64 {
    if trace::enabled() && trace::sampled(&TRACE_SAMPLE_COUNTER, trace::sample_percent()) {
        trace::mint_trace_id(&TRACE_SEQ, gateway_id)
    } else {
        0
    }
}

pub(super) fn push_frame(batch: &mut Vec<u8>, mut frame: WsFrame<'_>) {
    let mut head = [0; 10];
    let head_len = frame.fmt_head(&mut head);
    batch.extend_from_slice(&head[..head_len]);
    batch.extend_from_slice(&frame.payload);
}

pub(super) async fn authenticate_ws(gateway: &Gateway, frame: &[u8]) -> Option<i64> {
    let message: serde_json::Value = serde_json::from_slice(frame).ok()?;
    let user = match message["type"].as_str()? {
        "auth" => {
            user_service::verify_token(message["token"].as_str()?)
                .ok()?
                .sub
        }
        "auth_key" => {
            api_key_user(
                gateway,
                message["api_key"].as_str()?,
                message["timestamp"].as_str(),
                message["signature"].as_str(),
            )
            .await?
        }
        _ => return None,
    };
    (user > 0 && !user_service::is_revoked(user)).then_some(user)
}

/// The user an API key belongs to: signed when both timestamp and signature
/// are given, bare (legacy keys only) when neither is.
pub(super) async fn api_key_user(
    gateway: &Gateway,
    key: &str,
    timestamp: Option<&str>,
    signature: Option<&str>,
) -> Option<i64> {
    let db = gateway.api_keys.as_ref()?;
    match (timestamp, signature) {
        (Some(timestamp), Some(signature)) => {
            user_service::verify_api_key_signed(db, key, timestamp, signature)
                .await
                .ok()
        }
        (None, None) => user_service::verify_api_key(db, key).await.ok(),
        _ => None,
    }
}

pub(super) async fn finish_websocket(
    control: &mpsc::Sender<WsControl>,
    message: &str,
) -> Result<()> {
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        control
            .send(WsControl::Final(ws_sbe::encode_auth_error(message)))
            .await?;
        std::future::pending().await
    })
    .await
    .unwrap_or(Ok(()))
}

pub(super) async fn websocket(State(gateway): State<Arc<Gateway>>, mut req: Request) -> Response {
    let (response, upgrade) = match upgrade::upgrade(&mut req) {
        Ok(upgrade) => upgrade,
        Err(_) => return axum::http::StatusCode::BAD_REQUEST.into_response(),
    };
    tokio::spawn(async move {
        let Ok(socket) = upgrade.await else {
            return;
        };
        let connection = gateway.next_connection.fetch_add(1, Ordering::Relaxed);
        let mut request = 1;
        let mut user = None;
        let (tx, mut rx) = mpsc::channel::<Reply>(REPLY_CAPACITY);
        let (control, mut controls) = mpsc::channel(4);
        let (lifetime, mut disconnected) = watch::channel(());
        let connection_lifetime = disconnected.clone();
        let mut lifetime = Some(lifetime);
        let run = async {
            // Replies are written through the raw stream so every reply that is
            // already queued goes out in one write instead of one per frame.
            let (read, mut writer) = tokio::io::split(socket.into_inner());
            let (mut reader, _) = fastwebsockets::after_handshake_split(
                read,
                tokio::io::sink(),
                fastwebsockets::Role::Server,
            );
            reader.set_auto_pong(false);
            reader.set_auto_close(false);
            let mut write_replies = tokio::spawn(async move {
                let mut batch = Vec::with_capacity(REPLY_BATCH_BYTES);
                let mut traced = Vec::new();
                loop {
                    batch.clear();
                    traced.clear();
                    tokio::select! {
                        biased;
                        message = controls.recv() => match message {
                            Some(WsControl::Pong(payload)) => {
                                push_frame(&mut batch, WsFrame::pong(payload.into()));
                            }
                            Some(WsControl::ProtocolPong) => {
                                let pong = ws_sbe::encode_pong();
                                push_frame(&mut batch, WsFrame::binary(pong.into()));
                            }
                            Some(WsControl::Final(payload)) => {
                                push_frame(&mut batch, WsFrame::binary(payload.into()));
                                writer.write_all(&batch).await?;
                                break;
                            }
                            None => break,
                        },
                        message = rx.recv() => {
                            let Some(reply) = message else { break };
                            note_trace(&mut traced, &reply, trace::order_timings());
                            push_frame(&mut batch, WsFrame::binary(reply.payload.into()));
                            while batch.len() < REPLY_BATCH_BYTES {
                                let Ok(reply) = rx.try_recv() else { break };
                                note_trace(&mut traced, &reply, trace::order_timings());
                                push_frame(&mut batch, WsFrame::binary(reply.payload.into()));
                            }
                        }
                    }
                    writer.write_all(&batch).await?;
                    if !traced.is_empty() {
                        let written = trace::timestamp();
                        for &(point, id) in &traced {
                            trace::record_at(point, id, written);
                        }
                    }
                }
                Ok::<(), anyhow::Error>(())
            });
            let read_orders = async {
                let mut noop_send = |_| async { Ok::<_, std::io::Error>(()) };
                loop {
                    let frame = reader.read_frame(&mut noop_send).await?;
                    if connection_lifetime.has_changed().is_err() {
                        break;
                    }
                    match frame.opcode {
                        OpCode::Close => break,
                        OpCode::Ping => {
                            control.try_send(WsControl::Pong(frame.payload.to_vec()))?;
                        }
                        OpCode::Binary if frame.payload.first() == Some(&ws_sbe::CLIENT_PING) => {
                            control.try_send(WsControl::ProtocolPong)?;
                        }
                        OpCode::Text if user.is_none() => {
                            let Some(uid) = authenticate_ws(&gateway, &frame.payload).await else {
                                tx.send(ws_sbe::encode_auth_error("invalid credentials").into())
                                    .await?;
                                continue;
                            };
                            let route = RequestRoute::new(
                                gateway.id,
                                gateway.epoch,
                                connection,
                                request,
                                uid,
                            )?;
                            gateway.connections.insert(
                                connection,
                                Connection {
                                    user_id: uid,
                                    outgoing: tx.clone(),
                                    _lifetime: lifetime.take().unwrap(),
                                },
                            );
                            user = Some(uid);
                            if !gateway.submit(FrameKind::SessionOpen, route, Vec::new()) {
                                return finish_websocket(&control, "OMS queue full").await;
                            }
                        }
                        OpCode::Binary | OpCode::Text => {
                            if let Some(uid) = user {
                                if user_service::is_revoked(uid) {
                                    return finish_websocket(&control, "token revoked").await;
                                }
                                request += 1;
                                let trace_id = new_trace_id(gateway.id);
                                trace::record(trace::MS_GW_WS_RECV, trace_id);
                                if frame.payload.len() < MAX_PAYLOAD && gateway.admission.load().as_ref().is_some_and(|gate| {
                                    if frame.opcode == OpCode::Text {
                                        gate.json(&frame.payload, true)
                                    } else {
                                        gate.binary(&frame.payload)
                                    }
                                }) {
                                    tx.send(ws_sbe::encode_order_rejected(
                                        lightning_model::OrderReason::InstrumentNotTrading, None,
                                    ).into()).await?;
                                    continue;
                                }
                                let route = RequestRoute::new(
                                    gateway.id,
                                    gateway.epoch,
                                    connection,
                                    request,
                                    uid,
                                )?;
                                if frame.payload.len() < MAX_PAYLOAD {
                                    let mut payload = Vec::with_capacity(frame.payload.len() + 1);
                                    payload.push(u8::from(frame.opcode == OpCode::Text));
                                    payload.extend_from_slice(&frame.payload);
                                    if gateway.submit_traced(FrameKind::OrderCommand, route, payload, trace_id) {
                                        continue;
                                    }
                                }
                                tx.send(ws_sbe::encode_error(
                                    "OMS command queue full or frame too large",
                                ).into())
                                .await?;
                            } else {
                                tx.send(ws_sbe::encode_auth_error("authentication required").into())
                                    .await?;
                            }
                        }
                        _ => {}
                    }
                }
                Ok::<(), anyhow::Error>(())
            };
            let result = tokio::select! {
                biased;
                _ = disconnected.changed() => Ok(()),
                result = read_orders => result,
                result = &mut write_replies => result?,
            };
            write_replies.abort();
            result
        }
        .await;
        if let Some(uid) = user {
            gateway.connections.remove(&connection);
            if let Ok(route) =
                RequestRoute::new(gateway.id, gateway.epoch, connection, request, uid)
            {
                gateway.submit(FrameKind::SessionClose, route, Vec::new());
            }
        }
        if let Err(error) = run {
            tracing::debug!(target: LOG_TARGET, %error, connection, "gateway session ended");
        }
    });
    response.into_response()
}
