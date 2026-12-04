//! Public trading gateway runtime.

mod rest;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use aeron_wrapper::{AeronClient, Error as AeronError};
use anyhow::{Context, Result};
use axum::Router;
use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use crossbeam_queue::ArrayQueue;
use dashmap::DashMap;
use fastwebsockets::{Frame as WsFrame, OpCode, upgrade};
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, oneshot, watch};

use lightning_infra::idle::Idle;
use lightning_transport::gateway_link::oms_aeron::{OmsPublication, subscribe};
use lightning_transport::gateway_link::oms_link::{
    Frame, FrameKind, MAX_PAYLOAD, OmsShardMap, RequestRoute, gateway_reply_stream,
    oms_command_stream,
};
use lightning_domain::user::user_service;
use lightning_transport::aeron::aeron_channels::aeron_dir;
use lightning_transport::wire::ws_sbe;

const LOG_TARGET: &str = "lightning_exchange::gateway";

const COMMAND_CAPACITY: usize = 65_536;
// A burst can queue an ACK and an OPEN for each in-flight order.
const REPLY_CAPACITY: usize = 65_536;
const REPLY_BATCH_BYTES: usize = 64 * 1024;

/// Appends one unmasked server frame to a write batch.
fn push_frame(batch: &mut Vec<u8>, mut frame: WsFrame<'_>) {
    let mut head = [0; 10];
    let head_len = frame.fmt_head(&mut head);
    batch.extend_from_slice(&head[..head_len]);
    batch.extend_from_slice(&frame.payload);
}

struct Command {
    shard: u16,
    kind: FrameKind,
    route: RequestRoute,
    payload: Vec<u8>,
}

struct RestPending {
    route: RequestRoute,
    reply: oneshot::Sender<Vec<u8>>,
}

#[derive(Debug)]
enum WsControl {
    Pong(Vec<u8>),
    ProtocolPong,
    Final(Vec<u8>),
}

struct Connection {
    user_id: i64,
    outgoing: mpsc::Sender<Vec<u8>>,
    _lifetime: watch::Sender<()>,
}

struct Gateway {
    id: u16,
    epoch: u64,
    shards: OmsShardMap,
    next_connection: AtomicU64,
    commands: ArrayQueue<Command>,
    connections: DashMap<u64, Connection>,
    pending_rest: DashMap<u64, RestPending>,
    api_keys: Option<sqlx::PgPool>,
}

impl Gateway {
    fn submit(&self, kind: FrameKind, route: RequestRoute, payload: Vec<u8>) -> bool {
        let Ok(shard) = self.shards.owner(route.user_id()) else {
            return false;
        };
        self.commands
            .push(Command {
                shard,
                kind,
                route,
                payload,
            })
            .is_ok()
    }

    fn reply(&self, route: RequestRoute, payload: Vec<u8>) {
        if route.gateway_id() != self.id || route.gateway_epoch() != self.epoch {
            return;
        }
        let id = route.connection_id();
        let remove = self.connections.get(&id).is_some_and(|connection| {
            if connection.user_id != route.user_id() {
                return false;
            }
            match connection.outgoing.try_send(payload) {
                Ok(()) => false,
                Err(mpsc::error::TrySendError::Closed(_)) => true,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    tracing::warn!(target: LOG_TARGET, connection = id, "Gateway reply queue full");
                    true
                }
            }
        });
        if remove {
            self.connections.remove(&id);
        }
    }

    fn complete_rest(&self, route: RequestRoute, payload: Vec<u8>) {
        let id = route.connection_id();
        if let Some((_, request)) = self
            .pending_rest
            .remove_if(&id, |_, request| request.route.accepts_reply(route))
        {
            let _ = request.reply.send(payload);
        }
    }

    fn send_commands(
        &self,
        pending: &mut Option<Command>,
        mut send: impl FnMut(u16, &Frame<'_>) -> Result<(), AeronError>,
    ) -> Result<bool> {
        let mut did_work = false;
        for _ in 0..64 {
            let Some(command) = pending.take().or_else(|| self.commands.pop()) else {
                break;
            };
            let frame = Frame::new(command.kind, command.route, &command.payload)?;
            match send(command.shard, &frame) {
                Ok(()) => {}
                Err(AeronError::BackPressured) => {
                    *pending = Some(command);
                    break;
                }
                Err(error) => {
                    tracing::debug!(target: LOG_TARGET, %error, shard = command.shard, "OMS command not sent");
                    if command.kind == FrameKind::RestRequest {
                        self.pending_rest.remove(&command.route.connection_id());
                    } else if command.kind != FrameKind::SessionClose {
                        let error = if command.kind == FrameKind::SessionOpen {
                            ws_sbe::encode_auth_error("OMS transport unavailable")
                        } else if ws_sbe::CLIENT_PLACE_ORDER
                            == command.payload.get(1).copied().unwrap_or(0)
                        {
                            ws_sbe::encode_order_rejected(0, "OMS transport unavailable")
                        } else {
                            ws_sbe::encode_error("OMS transport unavailable")
                        };
                        self.reply(command.route, error);
                    }
                }
            }
            did_work = true;
        }
        Ok(did_work)
    }
}

pub async fn run(addr: std::net::SocketAddr, id: u16, shard_count: u16) -> Result<()> {
    let shards = OmsShardMap::new(shard_count)?;
    let api_keys = std::env::var("GATEWAY_AUTH_DATABASE_URL")
        .ok()
        .or_else(lightning_infra::db::database_url_from_env)
        .map(|url| {
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(2)
                .connect_lazy(&url)
        })
        .transpose()?;
    refresh_revocations().await;
    let epoch = uuid::Uuid::new_v4().as_u128() as u64;
    let gateway = Arc::new(Gateway {
        id,
        epoch: epoch.max(1),
        shards,
        next_connection: AtomicU64::new(1),
        commands: ArrayQueue::new(COMMAND_CAPACITY),
        connections: DashMap::new(),
        pending_rest: DashMap::new(),
        api_keys,
    });
    let (sender_ready_tx, sender_ready_rx) = oneshot::channel();
    std::thread::Builder::new()
        .name("gateway-aeron-send".into())
        .spawn({
            let gateway = Arc::clone(&gateway);
            move || {
                if let Err(error) = run_sender(&gateway, shard_count, sender_ready_tx) {
                    tracing::error!(target: LOG_TARGET, %error, "gateway Aeron sender stopped");
                    std::process::exit(1);
                }
            }
        })?;
    let (receiver_ready_tx, receiver_ready_rx) = oneshot::channel();
    std::thread::Builder::new()
        .name("gateway-aeron-recv".into())
        .spawn({
            let gateway = Arc::clone(&gateway);
            move || {
                if let Err(error) = run_receiver(&gateway, receiver_ready_tx) {
                    tracing::error!(target: LOG_TARGET, %error, "gateway Aeron receiver stopped");
                    std::process::exit(1);
                }
            }
        })?;
    sender_ready_rx.await.context("gateway sender startup")?;
    receiver_ready_rx
        .await
        .context("gateway receiver startup")?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let router = Router::new()
        .route("/health", get(|| async { "ok" }))
        .route("/ws", get(websocket))
        .with_state(gateway.clone())
        .merge(
            Router::new()
                .route("/api/*path", axum::routing::any(rest::forward))
                .with_state(rest::RestRouter::new(gateway, shard_count)),
        );
    tracing::info!(target: LOG_TARGET, %addr, gateway_id = id, "gateway listening");
    let router = router.layer(
        tower_http::cors::CorsLayer::new()
            .allow_origin(tower_http::cors::Any)
            .allow_methods(tower_http::cors::Any)
            .allow_headers(tower_http::cors::Any),
    );
    let nodelay = !matches!(
        std::env::var("GATEWAY_TCP_NODELAY")
            .or_else(|_| std::env::var("DESK_TCP_NODELAY"))
            .as_deref(),
        Ok("0" | "false")
    );
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(pair) => pair,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "gateway accept failed");
                continue;
            }
        };
        stream.set_nodelay(nodelay)?;
        let router = router.clone();
        tokio::spawn(async move {
            use hyper_util::rt::{TokioExecutor, TokioIo};
            use hyper_util::server::conn::auto::Builder;
            use tower_service::Service;
            let service = hyper::service::service_fn(move |request| {
                let mut router = router.clone();
                async move { router.call(request).await }
            });
            let result = Builder::new(TokioExecutor::new())
                .serve_connection_with_upgrades(TokioIo::new(stream), service)
                .await;
            if let Err(error) = result {
                tracing::debug!(target: LOG_TARGET, %error, %peer, "gateway connection closed");
            }
        });
    }
}

fn run_sender(gateway: &Gateway, shard_count: u16, ready: oneshot::Sender<()>) -> Result<()> {
    let client = AeronClient::new(&aeron_dir())?;
    let publications = (0..shard_count)
        .map(|shard| OmsPublication::new(&client, oms_command_stream(shard)))
        .collect::<Result<Vec<_>, _>>()?;
    ready.send(()).ok();

    let mut idle = Idle::from_env("GATEWAY_AERON_SPIN");
    let mut pending = None;
    loop {
        client.do_work();
        let did_work = gateway.send_commands(&mut pending, |shard, frame| {
            publications[usize::from(shard)].send(frame)
        })?;
        idle.idle(did_work);
    }
}

fn run_receiver(gateway: &Gateway, ready: oneshot::Sender<()>) -> Result<()> {
    let client = AeronClient::new(&aeron_dir())?;
    let mut replies = subscribe(&client, gateway_reply_stream(gateway.id), |bytes| {
        if let Ok(frame) = Frame::decode(bytes) {
            match frame.kind() {
                FrameKind::RestReply => {
                    gateway.complete_rest(frame.route(), frame.payload().to_vec())
                }
                FrameKind::RequestReply | FrameKind::PrivateEvent => {
                    gateway.reply(frame.route(), frame.payload().to_vec())
                }
                _ => {}
            }
        }
    })?;
    ready.send(()).ok();
    let mut idle = Idle::from_env("GATEWAY_AERON_SPIN");
    loop {
        client.do_work();
        idle.idle(replies.poll() > 0);
    }
}

async fn refresh_revocations() {
    let Ok(url) = std::env::var("REDIS_URL") else {
        return;
    };
    if url.is_empty() {
        return;
    }
    let Ok(redis) = redis::Client::open(url) else {
        tracing::warn!(target: LOG_TARGET, "Gateway revocation cache has an invalid Redis URL");
        return;
    };
    let period = std::env::var("GATEWAY_REVOCATION_REFRESH_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(30)
        .max(1);
    let refresh = move |redis: redis::Client| async move {
        let mut connection = redis.get_multiplexed_async_connection().await?;
        user_service::refresh_revocations(&mut connection).await?;
        Ok::<_, anyhow::Error>(connection)
    };
    let connection =
        tokio::time::timeout(std::time::Duration::from_secs(1), refresh(redis.clone()))
            .await
            .ok()
            .and_then(Result::ok);
    tokio::spawn(async move {
        let mut connection = connection;
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(period)).await;
            if let Some(current) = connection.as_mut() {
                if let Err(error) = user_service::refresh_revocations(current).await {
                    tracing::warn!(target: LOG_TARGET, %error, "Gateway revocation refresh failed");
                    connection = None;
                }
            } else {
                connection = refresh(redis.clone()).await.ok();
            }
        }
    });
}

async fn authenticate_ws(gateway: &Gateway, frame: &[u8]) -> Option<i64> {
    let message: serde_json::Value = serde_json::from_slice(frame).ok()?;
    let user = match message["type"].as_str()? {
        "auth" => {
            user_service::verify_token(message["token"].as_str()?)
                .ok()?
                .sub
        }
        "auth_key" => {
            let db = gateway.api_keys.as_ref()?;
            let key = message["api_key"].as_str()?;
            match (message["timestamp"].as_str(), message["signature"].as_str()) {
                (Some(timestamp), Some(signature)) => {
                    user_service::verify_api_key_signed(db, key, timestamp, signature)
                        .await
                        .ok()?
                }
                (None, None) => user_service::verify_api_key(db, key).await.ok()?,
                _ => return None,
            }
        }
        _ => return None,
    };
    (user > 0 && !user_service::is_revoked(user)).then_some(user)
}

async fn finish_websocket(control: &mpsc::Sender<WsControl>, message: &str) -> Result<()> {
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        control
            .send(WsControl::Final(ws_sbe::encode_auth_error(message)))
            .await?;
        std::future::pending().await
    })
    .await
    .unwrap_or(Ok(()))
}

async fn websocket(State(gateway): State<Arc<Gateway>>, mut req: Request) -> Response {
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
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(REPLY_CAPACITY);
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
                loop {
                    batch.clear();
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
                            let Some(payload) = message else { break };
                            push_frame(&mut batch, WsFrame::binary(payload.into()));
                            while batch.len() < REPLY_BATCH_BYTES {
                                let Ok(payload) = rx.try_recv() else { break };
                                push_frame(&mut batch, WsFrame::binary(payload.into()));
                            }
                        }
                    }
                    writer.write_all(&batch).await?;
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
                                tx.send(ws_sbe::encode_auth_error("invalid credentials")).await?;
                                continue;
                            };
                            let route = RequestRoute::new(gateway.id, gateway.epoch, connection, request, uid)?;
                            gateway.connections.insert(connection, Connection {
                                user_id: uid,
                                outgoing: tx.clone(),
                                _lifetime: lifetime.take().unwrap(),
                            });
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
                                let route = RequestRoute::new(gateway.id, gateway.epoch, connection, request, uid)?;
                                if frame.payload.len() < MAX_PAYLOAD {
                                    let mut payload = Vec::with_capacity(frame.payload.len() + 1);
                                    payload.push(u8::from(frame.opcode == OpCode::Text));
                                    payload.extend_from_slice(&frame.payload);
                                    if gateway.submit(FrameKind::OrderCommand, route, payload) {
                                        continue;
                                    }
                                }
                                tx.send(ws_sbe::encode_error("OMS command queue full or frame too large")).await?;
                            } else {
                                tx.send(ws_sbe::encode_auth_error("authentication required")).await?;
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
        }.await;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backpressured_command_precedes_the_rest_of_the_queue() {
        let gateway = Gateway {
            id: 1,
            epoch: 1,
            shards: OmsShardMap::new(1).unwrap(),
            next_connection: AtomicU64::new(1),
            commands: ArrayQueue::new(2),
            connections: DashMap::new(),
            pending_rest: DashMap::new(),
            api_keys: None,
        };
        let route = RequestRoute::new(1, 1, 1, 1, 1).unwrap();
        assert!(gateway.submit(FrameKind::OrderCommand, route, vec![1]));
        assert!(gateway.submit(FrameKind::OrderCommand, route, vec![2]));

        let mut pending = None;
        let mut attempted = Vec::new();
        gateway
            .send_commands(&mut pending, |_, frame| {
                attempted.push(frame.payload()[0]);
                Err(AeronError::BackPressured)
            })
            .unwrap();
        assert_eq!(attempted, [1]);
        assert_eq!(gateway.commands.len(), 1);

        gateway
            .send_commands(&mut pending, |_, frame| {
                attempted.push(frame.payload()[0]);
                Ok(())
            })
            .unwrap();
        assert_eq!(attempted, [1, 1, 2]);
        assert!(pending.is_none());
        assert!(gateway.commands.is_empty());
    }
}
