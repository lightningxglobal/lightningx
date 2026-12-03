use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

use crate::transport::oms_rpc::{
    Principal, packet_into_request, response_into_packet, status_packet, with_principal,
};
use aeron_wrapper::AeronClient;
use anyhow::{Context, Result, ensure};
use axum::http::StatusCode;
use dashmap::DashMap;
use tokio::sync::{mpsc, oneshot};
use tower_service::Service;

use crate::aeron_channels::{OMS_FUNDING_STREAM, aeron_dir};
use crate::api::AppState;
use crate::transport::oms_aeron::{FRAGMENT_LIMIT, IpcIdle, OmsPublication, subscribe};
use crate::transport::oms_link::{
    Frame, FrameKind, OmsShardMap, RequestRoute, gateway_reply_stream, oms_command_stream,
};
use crate::transport::persist_event::{FundingSettledPayload, PersistFrame};

const COMMANDS_PER_WORKER: usize = 4096;
const REPLY_QUEUE: usize = 65_536;
const PERSONAL_QUEUE: usize = 4096;
const ADMISSION_CACHE_CAPACITY: usize = 1 << 20;

pub struct Config {
    pub shard: u16,
    pub shard_count: u16,
    gateways: Vec<u16>,
    workers: usize,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let shard_count = std::env::var("OMS_SHARD_COUNT")?.parse()?;
        let shard = std::env::var("OMS_SHARD_ID")?.parse()?;
        let gateways = std::env::var("OMS_GATEWAY_IDS")?
            .split(',')
            .map(|id| id.trim().parse())
            .collect::<Result<Vec<_>, _>>()?;
        let workers = std::env::var("OMS_WORKER_COUNT")
            .unwrap_or_else(|_| "1".into())
            .parse()?;
        OmsShardMap::new(shard_count)?;
        ensure!(
            shard < shard_count,
            "OMS_SHARD_ID must be below OMS_SHARD_COUNT"
        );
        ensure!(workers > 0, "OMS_WORKER_COUNT must be positive");
        let mut unique: Vec<u16> = gateways.clone();
        unique.sort_unstable();
        unique.dedup();
        ensure!(unique.len() == gateways.len(), "duplicate gateway ID");
        Ok(Self {
            shard,
            shard_count,
            gateways,
            workers,
        })
    }
}

struct Packet {
    kind: FrameKind,
    route: RequestRoute,
    payload: Vec<u8>,
}

struct Admission {
    request: Vec<u8>,
    ack: Vec<u8>,
}

fn order_key(packet: &[u8]) -> Option<String> {
    use crate::ws_sbe;
    let (&format, body) = packet.split_first()?;
    match format {
        0 => {
            let (id, ..) = ws_sbe::decode_client_place_order(body)?;
            (id != 0).then(|| id.to_string())
        }
        1 => {
            let json: serde_json::Value = serde_json::from_slice(body).ok()?;
            if json["type"] == "place_order" {
                json["client_order_id"]
                    .as_str()
                    .filter(|key| !key.is_empty())
                    .map(str::to_owned)
            } else {
                None
            }
        }
        _ => None,
    }
}

type SessionKey = (u16, u64, u64);
type Subscriptions = Arc<DashMap<SessionKey, RequestRoute>>;

fn key(route: RequestRoute) -> SessionKey {
    (
        route.gateway_id(),
        route.gateway_epoch(),
        route.connection_id(),
    )
}

struct Session {
    user: i64,
    direct: mpsc::Sender<(Vec<u8>, u64)>,
}

type OrderOwner = Arc<dyn Fn(i64, u64) -> bool + Send + Sync>;

pub async fn start(config: Config, state: AppState, is_owner: OrderOwner) -> Result<()> {
    let (out, replies) = mpsc::channel(REPLY_QUEUE);
    let rest = crate::api::rest_router(state.clone());
    let mut commands = Vec::with_capacity(config.workers);
    for _ in 0..config.workers {
        let (tx, rx) = mpsc::channel(COMMANDS_PER_WORKER);
        commands.push(tx);
        tokio::spawn(run_worker(
            state.clone(),
            rx,
            out.clone(),
            is_owner.clone(),
            rest.clone(),
        ));
    }
    let (funding, decisions) = mpsc::channel(64);
    tokio::spawn(apply_funding(state, decisions));
    let shard = config.shard;
    let (ready, completion) = oneshot::channel();
    std::thread::Builder::new()
        .name(format!("oms-{}-aeron", config.shard))
        .spawn(move || {
            if let Err(error) = run_aeron(config, commands, replies, funding, ready) {
                tracing::error!(%error, "OMS Aeron worker stopped");
                std::process::exit(1);
            }
        })?;
    completion.await.context("OMS transport startup")?;
    tracing::info!(shard, "OMS ready on Aeron");
    Ok(())
}

fn run_aeron(
    config: Config,
    commands: Vec<mpsc::Sender<Packet>>,
    mut replies: mpsc::Receiver<Packet>,
    funding: mpsc::Sender<FundingSettledPayload>,
    ready: oneshot::Sender<()>,
) -> Result<()> {
    let client = AeronClient::new(&aeron_dir())?;
    let shards = OmsShardMap::new(config.shard_count)?;
    let publications = config
        .gateways
        .iter()
        .copied()
        .map(|id| {
            OmsPublication::new(&client, gateway_reply_stream(id))
                .map(|publication| (id, publication))
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let mut sub = subscribe(&client, oms_command_stream(config.shard), |bytes| {
        let Ok(frame) = Frame::decode(bytes) else {
            return;
        };
        let route = frame.route();
        if !publications.contains_key(&route.gateway_id()) {
            return;
        }
        let request = frame.kind() == FrameKind::RestRequest;
        if !(request && route.user_id() == 0) && shards.owner(route.user_id()) != Ok(config.shard) {
            let _ = send_reply(
                &publications,
                rejection(
                    route,
                    request,
                    StatusCode::MISDIRECTED_REQUEST,
                    "wrong OMS shard",
                ),
            );
            return;
        }
        let worker = route.user_id() as usize % commands.len();
        let packet = Packet {
            kind: frame.kind(),
            route,
            payload: frame.payload().to_vec(),
        };
        if commands[worker].try_send(packet).is_err() {
            let _ = send_reply(
                &publications,
                rejection(route, request, StatusCode::SERVICE_UNAVAILABLE, "OMS busy"),
            );
        }
    })?;
    let mut funding_sub = subscribe(&client, OMS_FUNDING_STREAM, |bytes| {
        if let Some(decision) =
            PersistFrame::from_bytes(bytes).and_then(|frame| frame.as_funding_settled())
        {
            if let Err(error) = funding.try_send(decision) {
                tracing::error!(%error, "OMS funding worker queue failed");
                std::process::exit(1);
            }
        }
    })?;
    ready.send(()).ok();
    let mut idle = IpcIdle::new("OMS_AERON_SPIN");
    loop {
        client.do_work();
        // This thread is the sole producer. Leave commands in Aeron until
        // every worker can accept a full poll; keep draining replies meanwhile.
        let read_commands = if commands
            .iter()
            .all(|worker| worker.capacity() >= FRAGMENT_LIMIT)
        {
            sub.poll() > 0
        } else {
            false
        };
        let mut did_work = funding_sub.poll() > 0 || read_commands;
        for _ in 0..64 {
            let Ok(packet) = replies.try_recv() else {
                break;
            };
            did_work = true;
            if let Err(error) = send_reply(&publications, packet) {
                tracing::warn!(%error, shard=config.shard, "OMS reply not sent");
            }
        }
        idle.idle(did_work);
    }
}

fn send_reply(publications: &BTreeMap<u16, OmsPublication>, packet: Packet) -> Result<()> {
    let Some(publication) = publications.get(&packet.route.gateway_id()) else {
        anyhow::bail!("unknown gateway {}", packet.route.gateway_id());
    };
    publication.send(&Frame::new(packet.kind, packet.route, &packet.payload)?)?;
    Ok(())
}

fn rejection(route: RequestRoute, rest: bool, status: StatusCode, reason: &str) -> Packet {
    if rest {
        Packet {
            kind: FrameKind::RestReply,
            route,
            payload: status_packet(status),
        }
    } else {
        Packet {
            kind: FrameKind::RequestReply,
            route,
            payload: crate::ws_sbe::encode_error(reason),
        }
    }
}

async fn apply_funding(state: AppState, mut decisions: mpsc::Receiver<FundingSettledPayload>) {
    use crate::desk::funding::{apply_in_memory, compute_settlement};
    let mut applied = BTreeMap::<[u8; 16], i64>::new();
    while let Some(decision) = decisions.recv().await {
        let symbol = decision.symbol;
        let boundary = decision.settled_at_ms;
        if applied.get(&symbol).is_some_and(|last| *last >= boundary) {
            continue;
        }
        let positions = state
            .risk_engine
            .positions
            .iter()
            .filter(|position| position.key().1 == symbol)
            .map(|position| (position.key().0, position.side, position.qty_lots));
        let mut settlement = compute_settlement(
            positions,
            decision.mark_price_ticks,
            decision.notional_scale,
            decision.rate_e9,
        );
        // The aggregate residual is posted by pg-writer once for the symbol.
        settlement.residue_atoms = 0;
        apply_in_memory(&state.risk_engine, &settlement);
        applied.insert(symbol, boundary);
        state.funding_view.insert(
            crate::transport::persist_event::unpack_str(&symbol).to_owned(),
            (decision.next_settlement_at_ms, decision.rate_e9, 0),
        );
    }
}

async fn run_worker(
    state: AppState,
    mut commands: mpsc::Receiver<Packet>,
    replies: mpsc::Sender<Packet>,
    is_owner: OrderOwner,
    mut rest: axum::Router,
) {
    let mut sessions = HashMap::<SessionKey, Session>::new();
    let mut admissions = HashMap::<(i64, String), Admission>::new();
    let mut history = VecDeque::<(i64, String)>::new();
    let mut evicted = false;
    let mut users = HashMap::<i64, Subscriptions>::new();
    while let Some(packet) = commands.recv().await {
        let route = packet.route;
        let session_key = key(route);
        let user = route.user_id();
        match packet.kind {
            FrameKind::SessionOpen => {
                if sessions.contains_key(&session_key) {
                    continue;
                }
                if !state.account_cache.contains_key(&user) {
                    crate::api::warm_account_cache_for(&state, user).await;
                }
                let subscriptions = users.entry(user).or_insert_with(|| {
                    let (events, feed) = mpsc::channel(PERSONAL_QUEUE);
                    let subscribers = Arc::new(DashMap::new());
                    state.user_tx.register(user, events);
                    tokio::spawn(relay_user_events(
                        feed,
                        subscribers.clone(),
                        replies.clone(),
                    ));
                    subscribers
                });
                subscriptions.insert(session_key, route);
                let (direct, mut feed) = mpsc::channel::<(Vec<u8>, u64)>(PERSONAL_QUEUE);
                let outgoing = replies.clone();
                let subscribers = subscriptions.clone();
                tokio::spawn(async move {
                    while let Some((payload, _)) = feed.recv().await {
                        if payload.first() == Some(&crate::ws_sbe::ORDER_UPDATE) {
                            if broadcast(payload, &subscribers, &outgoing).await.is_err() {
                                break;
                            }
                        } else if outgoing
                            .send(Packet {
                                kind: FrameKind::PrivateEvent,
                                route,
                                payload,
                            })
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                });
                sessions.insert(session_key, Session { user, direct });
                let _ = replies
                    .send(Packet {
                        kind: FrameKind::RequestReply,
                        route,
                        payload: crate::ws_sbe::encode_auth_ok(user),
                    })
                    .await;
            }
            FrameKind::SessionClose => {
                if sessions
                    .get(&session_key)
                    .is_some_and(|session| session.user == user)
                {
                    sessions.remove(&session_key);
                    if let Some(subscribers) = users.get(&user) {
                        subscribers.remove(&session_key);
                        if subscribers.is_empty() {
                            users.remove(&user);
                            state.user_tx.unregister(user);
                        }
                    }
                }
            }
            FrameKind::OrderCommand => {
                let session = sessions
                    .get(&session_key)
                    .filter(|session| session.user == user);
                let order_key = session
                    .and_then(|_| order_key(&packet.payload))
                    .map(|key| (user, key));
                let payload = match session {
                    Some(session) => {
                        if let Some(receipt) =
                            order_key.as_ref().and_then(|key| admissions.get(key))
                        {
                            if receipt.request == packet.payload {
                                Some(receipt.ack.clone())
                            } else {
                                Some(crate::ws_sbe::encode_order_rejected(
                                    0,
                                    "client order key has different content",
                                ))
                            }
                        } else {
                            let existing = if let Some((uid, key)) =
                                order_key.as_ref().filter(|_| evicted)
                            {
                                sqlx::query_scalar::<_, i64>(
                                    "SELECT id FROM orders WHERE user_id=$1 AND client_order_id=$2",
                                )
                                .bind(uid)
                                .bind(key)
                                .fetch_optional(state.db.as_ref())
                                .await
                            } else {
                                Ok(None)
                            };
                            match existing {
                                Ok(Some(_)) => Some(crate::ws_sbe::encode_order_rejected(
                                    0,
                                    "client order key already exists; query order status",
                                )),
                                Err(error) => {
                                    tracing::warn!(%error, user, "failed to verify existing client order key");
                                    Some(crate::ws_sbe::encode_order_rejected(
                                        0,
                                        "client order key check unavailable",
                                    ))
                                }
                                Ok(None) => {
                                    let response = crate::ws_handler::handle_oms_order(
                                        user,
                                        &packet.payload,
                                        &state,
                                        &session.direct,
                                        |order| is_owner(user, order),
                                    )
                                    .await;
                                    if let Some((key, ack)) =
                                        order_key.zip(response.as_ref().filter(|ack| {
                                            ack.first() == Some(&crate::ws_sbe::ORDER_SUBMITTED)
                                        }))
                                    {
                                        if history.len() == ADMISSION_CACHE_CAPACITY {
                                            let oldest = history.pop_front().unwrap();
                                            admissions.remove(&oldest);
                                            evicted = true;
                                        }
                                        history.push_back(key.clone());
                                        admissions.insert(
                                            key,
                                            Admission {
                                                request: packet.payload,
                                                ack: ack.clone(),
                                            },
                                        );
                                    }
                                    response
                                }
                            }
                        }
                    }
                    None => Some(crate::ws_sbe::encode_error("OMS session unavailable")),
                };
                if let Some(payload) = payload {
                    let _ = replies
                        .send(Packet {
                            kind: FrameKind::RequestReply,
                            route,
                            payload,
                        })
                        .await;
                }
            }
            FrameKind::RestRequest => {
                let response = match packet_into_request(&packet.payload) {
                    Some((request, Principal::User(claims))) if claims.sub != route.user_id() => {
                        let _ = request;
                        status_packet(StatusCode::MISDIRECTED_REQUEST)
                    }
                    Some((request, principal)) => {
                        match with_principal(principal, rest.call(request)).await {
                            Ok(response) => response_into_packet(response)
                                .await
                                .unwrap_or_else(|| status_packet(StatusCode::BAD_GATEWAY)),
                            Err(never) => match never {},
                        }
                    }
                    None => status_packet(StatusCode::BAD_REQUEST),
                };
                let _ = replies
                    .send(Packet {
                        kind: FrameKind::RestReply,
                        route,
                        payload: response,
                    })
                    .await;
            }
            FrameKind::RequestReply | FrameKind::PrivateEvent | FrameKind::RestReply => {}
        }
    }
}

async fn relay_user_events(
    mut feed: mpsc::Receiver<(Vec<u8>, u64)>,
    subscribers: Subscriptions,
    replies: mpsc::Sender<Packet>,
) {
    while let Some((payload, _)) = feed.recv().await {
        if broadcast(payload, &subscribers, &replies).await.is_err() {
            break;
        }
    }
}

async fn broadcast(
    payload: Vec<u8>,
    subscribers: &Subscriptions,
    replies: &mpsc::Sender<Packet>,
) -> Result<(), mpsc::error::SendError<Packet>> {
    let routes = subscribers
        .iter()
        .map(|entry| *entry.value())
        .collect::<Vec<_>>();
    for route in routes {
        replies
            .send(Packet {
                kind: FrameKind::PrivateEvent,
                route,
                payload: payload.clone(),
            })
            .await?;
    }
    Ok(())
}
