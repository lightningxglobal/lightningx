use super::*;

/// Appends one unmasked server frame to a write batch.
impl From<Vec<u8>> for Reply {
    fn from(payload: Vec<u8>) -> Self {
        Self {
            payload: payload.into(),
            request_id: 0,
            trace_id: 0,
        }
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
        note_trace(
            &mut ids,
            &Reply {
                payload: vec![ty].into(),
                request_id: 0,
                trace_id: 42,
            },
            true,
        );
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

pub(super) async fn authenticate_ws(gateway: &Gateway, ip:Option<std::net::IpAddr>, frame: &[u8]) -> Option<(i64, u64, Option<String>,Credential,bool)> {
    let message: serde_json::Value = serde_json::from_slice(frame).ok()?;
    let has = |fields:&[&str]| fields.iter().any(|key|message.get(*key).is_some());
    if message["op"]=="login" {
        if has(&["type","token","signature"]){return None}
        let key=message["api_key"].as_str()?;
        let grant=signed::verify(gateway,signed::Proof{key,stamp:message["timestamp"].as_str()?,sign:message["sign"].as_str()?,ip},"GET","/api/pri/v1/ws",b"","read").await.ok()?;
        let id=lightning_limits::key_id(key);
        return Some((grant.uid,grant.expires,Some(id.clone()),Credential::Signed(id,grant.scope,grant.ips),!grant.trade))
    }
    if message["type"] != "auth" || has(&["op","signature","sign","api_key","timestamp"]) {
        return None;
    }
    let session = user_service::verify_session(message["token"].as_str()?).ok()?;
    let credential=session.sid.map_or(Credential::Legacy,Credential::Session);
    let user=session.claims.sub;
    (user > 0 && !user_service::is_revoked(user)).then_some(
        (user,session.claims.exp as u64,None,credential,session.read_only))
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

// One deadline includes time spent waiting for credentials and the account service.
async fn login_expired(timeout: Option<std::time::Duration>, done: &tokio::sync::Notify) {
    if let Some(duration) = timeout
        && tokio::time::timeout(duration, done.notified()).await.is_err() {
        return;
    }
    std::future::pending().await
}

#[tokio::test]
async fn login_deadline_includes_slow_verification() {
    let done = tokio::sync::Notify::new();
    let expired = tokio::select! {
        _ = login_expired(Some(std::time::Duration::from_millis(1)), &done) => true,
        _ = async {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            done.notify_one();
        } => false,
    };
    assert!(expired);
}

pub(super) async fn websocket(State(gateway): State<Arc<Gateway>>, mut req: Request) -> Response {
    if ["authorization","x-api-key","x-api-timestamp","x-api-signature","x-access-key",
        "x-access-sign","x-access-timestamp"].iter().any(|name| req.headers().contains_key(*name)) {
        return axum::http::StatusCode::UNAUTHORIZED.into_response();
    }
    let peer_ip=signed::ip(&req);
    let mut access = req.extensions_mut().remove::<lightning_limits::Access>();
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
        let batch_clock = batch_metrics::clock();
        let mut user = None;
        let mut proof = Credential::Legacy;
        let mut restriction=None;
        let mut channels = 0;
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
                let mut acks = batch_metrics::WriteBatch::default();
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
                            if batch_clock.is_some() { acks.note(reply.request_id, &reply.payload); }
                            note_trace(&mut traced, &reply, trace::order_timings());
                            push_frame(&mut batch, WsFrame::binary(reply.payload.as_ref().into()));
                            while batch.len() < REPLY_BATCH_BYTES {
                                let Ok(reply) = rx.try_recv() else { break };
                                if batch_clock.is_some() { acks.note(reply.request_id, &reply.payload); }
                                note_trace(&mut traced, &reply, trace::order_timings());
                                push_frame(&mut batch, WsFrame::binary(reply.payload.as_ref().into()));
                            }
                        }
                    }
                    writer.write_all(&batch).await?;
                    let written = (!traced.is_empty()).then(trace::timestamp);
                    acks.written(batch_clock);
                    if let Some(written) = written {
                        for &(point, id) in &traced {
                            trace::record_at(point, id, written);
                        }
                    }
                }
                Ok::<(), anyhow::Error>(())
            });
            let identity = lightning_limits::Identity::new();
            let revoked = lightning_limits::Access::revoked(access.clone(), &identity);
            let login_timeout = access.as_ref().and_then(|a| a.connections())
                .map(|c| std::time::Duration::from_secs(c.login_timeout_secs.into()));
            let login_done = tokio::sync::Notify::new();
            let mut budget = lightning_limits::ConnectionBudget::default();
            let read_orders = async {
                let mut noop_send = |_| async { Ok::<_, std::io::Error>(()) };
                loop {
                    let frame = reader.read_frame(&mut noop_send).await?;
                    if connection_lifetime.has_changed().is_err()
                        || access.as_mut().is_some_and(|guard| !guard.valid(&identity))
                    {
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
                            if access.as_ref().is_some_and(|a| !budget.login(a)) {
                                return finish_websocket(&control, "login rate limited").await;
                            }
                            let Some((uid, expires, fingerprint,credential,read_only)) = authenticate_ws(&gateway,peer_ip, &frame.payload).await else {
                                tx.send(ws_sbe::encode_auth_error("invalid credentials").into())
                                    .await?;
                                continue;
                            };
                            if access.as_ref().is_some_and(|g| !g.permits(lightning_domain::counter_shard::account_owner(uid), fingerprint.as_deref())) {
                                return finish_websocket(&control, "forbidden").await;
                            }
                            let Ok(authorization)=session_policy::subscribe(uid,&credential).await else {
                                return finish_websocket(&control,"authorization unavailable").await;
                            };
                            if !session_policy::allowed(uid,&credential) {
                                tx.send(ws_sbe::encode_auth_error("invalid credentials").into()).await?;
                                continue;
                            }
                            identity.set((lightning_domain::counter_shard::account_owner(uid), fingerprint)).expect("authenticate once");
                            let route = RequestRoute::new(
                                gateway.id,
                                gateway.epoch,
                                connection,
                                request,
                                uid,
                            )?;
                            let Some(initial) = subscriptions::initial(&frame.payload) else {
                                return finish_websocket(&control, "invalid channels").await;
                            };
                            channels = initial;
                            proof=credential.clone();
                            restriction=read_only.then_some(if matches!(credential,Credential::Signed(..)) {"trade scope required"} else {"email verification required"});
                            gateway.connections.insert(
                                connection,
                                Connection {
                                    expires, credential, user_id: uid, _authorization:authorization,
                                    outgoing: tx.clone(),
                                    _lifetime: lifetime.take().unwrap(),
                                },
                            );

                            login_done.notify_one();
                            user = Some(uid);
                            if !gateway.configure(FrameKind::SessionOpen, route, channels).await {
                                return finish_websocket(&control, "OMS session unavailable").await;
                            }
                        }
                        OpCode::Binary | OpCode::Text => {
                            if let Some(uid) = user {
                                if user_service::is_revoked(uid) || (session_policy::LIVE.get().is_some() && !session_policy::allowed(uid,&proof)) {
                                    return finish_websocket(&control, "token revoked").await;
                                }
                                if frame.opcode == OpCode::Text && frame.payload.len() < MAX_PAYLOAD
                                    && subscriptions::is_control(&frame.payload) {
                                    if access.as_ref().is_some_and(|a| !budget.change(a, false)) {
                                        tx.send(ws_sbe::encode_error("subscription rate limited").into()).await?;
                                        continue;
                                    }
                                    let Some((next, ack)) = subscriptions::change(&frame.payload, channels) else {
                                        tx.send(ws_sbe::encode_error("invalid subscription").into()).await?;
                                        continue;
                                    };
                                    let route = RequestRoute::new(gateway.id, gateway.epoch, connection, request, uid)?;
                                    if !gateway.configure(FrameKind::SubscriptionSet, route, next).await {
                                        return finish_websocket(&control, "subscription unavailable").await;
                                    }
                                    channels = next;
                                    tx.send(ack.into()).await?;
                                    continue;
                                }
                                if let Some(reason)=restriction {
                                    tx.send(ws_sbe::encode_error(reason).into()).await?;
                                    continue;
                                }
                                request = batch_metrics::next_id(request, batch_clock);
                                let trace_id = new_trace_id(gateway.id);
                                trace::record(trace::MS_GW_WS_RECV, trace_id);
                                if frame.payload.len() < MAX_PAYLOAD && gateway.admission.load().as_ref().is_some_and(|gate| {
                                    if frame.opcode == OpCode::Text {
                                        gate.json(&frame.payload, true)
                                    } else {
                                        gate.binary(&frame.payload)
                                    }
                                }) {
                                    tx.send(crate::catalog::rejection(
                                        &frame.payload, frame.opcode == OpCode::Text,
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
                _ = revoked => Ok(()),
                _ = login_expired(login_timeout, &login_done) => Ok(()),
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
                gateway.configure(FrameKind::SessionClose, route, 0).await;
            }
        }
        if let Err(error) = run {
            tracing::debug!(target: LOG_TARGET, %error, connection, "gateway session ended");
        }
    });
    response.into_response()
}
