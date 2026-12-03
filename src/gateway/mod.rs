mod rest;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use aeron_wrapper::AeronClient;
use anyhow::{Context, Result};
use axum::Router;
use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use crossbeam_queue::ArrayQueue;
use dashmap::DashMap;
use fastwebsockets::{Frame as WsFrame, OpCode, upgrade};
use tokio::sync::{mpsc, oneshot};

use crate::transport::oms_aeron::{OmsPublication, subscribe};
use crate::transport::oms_link::{
    Frame, FrameKind, MAX_PAYLOAD, OmsShardMap, RequestRoute, gateway_reply_stream,
    oms_command_stream,
};
use crate::{aeron_channels::aeron_dir, user_service, ws_sbe};

const COMMAND_CAPACITY: usize = 65_536;
const REPLY_CAPACITY: usize = 4096;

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

struct Connection {
    user_id: i64,
    outgoing: mpsc::Sender<Vec<u8>>,
    _lifetime: oneshot::Sender<()>,
}

struct Gateway {
    id: u16,
    epoch: u64,
    shards: OmsShardMap,
    next_connection: AtomicU64,
    commands: ArrayQueue<Command>,
    connections: DashMap<u64, Connection>,
    pending_rest: DashMap<u64, RestPending>,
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
            connection.user_id == route.user_id() && connection.outgoing.try_send(payload).is_err()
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
}

pub async fn run(addr: std::net::SocketAddr, id: u16, shard_count: u16) -> Result<()> {
    let shards = OmsShardMap::new(shard_count)?;
    let epoch = uuid::Uuid::new_v4().as_u128() as u64;
    let gateway = Arc::new(Gateway {
        id,
        epoch: epoch.max(1),
        shards,
        next_connection: AtomicU64::new(1),
        commands: ArrayQueue::new(COMMAND_CAPACITY),
        connections: DashMap::new(),
        pending_rest: DashMap::new(),
    });
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("gateway-aeron".into())
        .spawn({
            let gateway = Arc::clone(&gateway);
            move || {
                if let Err(error) = run_transport(&gateway, shard_count, ready_tx) {
                    tracing::error!(%error, "gateway Aeron worker stopped");
                    std::process::exit(1);
                }
            }
        })?;
    ready_rx.await.context("gateway transport startup")?;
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
    tracing::info!(%addr, gateway_id = id, "gateway listening");
    axum::serve(listener, router).await?;
    Ok(())
}

fn run_transport(
    gateway: &Gateway,
    shard_count: u16,
    ready: tokio::sync::oneshot::Sender<()>,
) -> Result<()> {
    let client = AeronClient::new(&aeron_dir())?;
    let publications = (0..shard_count)
        .map(|shard| OmsPublication::new(&client, oms_command_stream(shard)))
        .collect::<Result<Vec<_>, _>>()?;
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
    loop {
        client.do_work();
        let mut did_work = replies.poll() > 0;
        for _ in 0..64 {
            let Some(command) = gateway.commands.pop() else {
                break;
            };
            did_work = true;
            let frame = Frame::new(command.kind, command.route, &command.payload)?;
            if let Err(error) = publications[usize::from(command.shard)].send(&frame) {
                tracing::debug!(%error, shard=command.shard, "OMS command not sent");
                if command.kind == FrameKind::RestRequest {
                    gateway.pending_rest.remove(&command.route.connection_id());
                    continue;
                }
                if command.kind != FrameKind::SessionClose {
                    let error = if command.kind == FrameKind::SessionOpen {
                        ws_sbe::encode_auth_error("OMS transport unavailable")
                    } else if ws_sbe::CLIENT_PLACE_ORDER
                        == command.payload.get(1).copied().unwrap_or(0)
                    {
                        ws_sbe::encode_order_rejected(0, "OMS transport unavailable")
                    } else {
                        ws_sbe::encode_error("OMS transport unavailable")
                    };
                    gateway.reply(command.route, error);
                }
            }
        }
        if !did_work {
            std::hint::spin_loop();
        }
    }
}

async fn websocket(State(gateway): State<Arc<Gateway>>, mut req: Request) -> Response {
    let (response, upgrade) = match upgrade::upgrade(&mut req) {
        Ok(upgrade) => upgrade,
        Err(_) => return axum::http::StatusCode::BAD_REQUEST.into_response(),
    };
    tokio::spawn(async move {
        let Ok(mut socket) = upgrade.await else {
            return;
        };
        let connection = gateway.next_connection.fetch_add(1, Ordering::Relaxed);
        let mut request = 1;
        let mut user = None;
        let (tx, mut rx) = mpsc::channel(REPLY_CAPACITY);
        let (lifetime, mut disconnected) = oneshot::channel::<()>();
        let mut lifetime = Some(lifetime);
        let run = async {
            socket.set_auto_pong(false);
            socket.set_auto_close(false);
            let (mut reader, mut writer) = socket.split(tokio::io::split);
            let mut noop_send = |_| async { Ok::<_, std::io::Error>(()) };
            loop {
                tokio::select! {
                    _ = &mut disconnected => break,
                    frame = reader.read_frame(&mut noop_send) => {
                        let frame = frame?;
                        match frame.opcode {
                            OpCode::Close => break,
                            OpCode::Ping => {
                                writer.write_frame(WsFrame::pong(frame.payload)).await?;
                            }
                            OpCode::Binary if frame.payload.first() == Some(&ws_sbe::CLIENT_PING) => {
                                writer.write_frame(WsFrame::binary(ws_sbe::encode_pong().into())).await?;
                            }
                            OpCode::Text if user.is_none() => {
                                let claims = serde_json::from_slice::<serde_json::Value>(&frame.payload)
                                    .ok()
                                    .filter(|message| message["type"] == "auth")
                                    .and_then(|message| user_service::verify_token(message["token"].as_str()?).ok())
                                    .filter(|claims| !user_service::is_revoked(claims.sub));
                                let Some(claims) = claims.filter(|claims| claims.sub > 0) else {
                                    writer.write_frame(WsFrame::binary(ws_sbe::encode_auth_error("invalid credentials").into())).await?;
                                    continue;
                                };
                                let route = RequestRoute::new(gateway.id, gateway.epoch, connection, request, claims.sub)?;
                                gateway.connections.insert(connection, Connection {
                                    user_id: claims.sub,
                                    outgoing: tx.clone(),
                                    _lifetime: lifetime.take().unwrap(),
                                });
                                if !gateway.submit(FrameKind::SessionOpen, route, Vec::new()) {
                                    writer.write_frame(WsFrame::binary(ws_sbe::encode_auth_error("OMS queue full").into())).await?;
                                    gateway.connections.remove(&connection);
                                    break;
                                }
                                user = Some(claims.sub);
                            }
                            OpCode::Binary | OpCode::Text => {
                                if let Some(uid) = user {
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
                                    writer.write_frame(WsFrame::binary(ws_sbe::encode_error("OMS command queue full or frame too large").into())).await?;
                                } else {
                                    writer.write_frame(WsFrame::binary(ws_sbe::encode_auth_error("authentication required").into())).await?;
                                }
                            }
                            _ => {}
                        }
                    }
                    response = rx.recv() => {
                        let Some(response) = response else { break };
                        writer.write_frame(WsFrame::binary(response.into())).await?;
                    }
                }
            }
            Ok::<(), anyhow::Error>(())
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
            tracing::debug!(%error, connection, "gateway session ended");
        }
    });
    response.into_response()
}
