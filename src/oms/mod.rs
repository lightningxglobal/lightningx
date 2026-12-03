use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use aeron_wrapper::AeronClient;
use anyhow::{Context, Result, ensure};
use dashmap::DashMap;
use tokio::sync::{mpsc, oneshot};

use crate::aeron_channels::aeron_dir;
use crate::api::AppState;
use crate::transport::oms_aeron::{OmsPublication, subscribe};
use crate::transport::oms_link::{
    Frame, FrameKind, OmsShardMap, RequestRoute, gateway_reply_stream, oms_command_stream,
};

const COMMANDS_PER_WORKER: usize = 4096;
const REPLY_QUEUE: usize = 65_536;
const PERSONAL_QUEUE: usize = 4096;

pub struct Config {
    pub shard: u16,
    pub shard_count: u16,
    gateways: Vec<u16>,
    workers: usize,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let shard_count = std::env::var("OMS_SHARD_COUNT")
            .unwrap_or_else(|_| "1".into())
            .parse()?;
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

pub async fn start(config: Config, state: AppState) -> Result<()> {
    let (out, replies) = mpsc::channel(REPLY_QUEUE);
    let mut commands = Vec::with_capacity(config.workers);
    for _ in 0..config.workers {
        let (tx, rx) = mpsc::channel(COMMANDS_PER_WORKER);
        commands.push(tx);
        tokio::spawn(run_worker(state.clone(), rx, out.clone()));
    }
    let (ready, completion) = oneshot::channel();
    std::thread::Builder::new()
        .name(format!("oms-{}-aeron", config.shard))
        .spawn(move || {
            if let Err(error) = run_aeron(config, commands, replies, ready) {
                tracing::error!(%error, "OMS Aeron worker stopped");
                std::process::exit(1);
            }
        })?;
    completion.await.context("OMS transport startup")
}

fn run_aeron(
    config: Config,
    commands: Vec<mpsc::Sender<Packet>>,
    mut replies: mpsc::Receiver<Packet>,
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
        if shards.owner(route.user_id()) != Ok(config.shard) {
            let _ = send_reply(
                &publications,
                Packet {
                    kind: FrameKind::RequestReply,
                    route,
                    payload: crate::ws_sbe::encode_error("wrong OMS shard"),
                },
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
                Packet {
                    kind: FrameKind::RequestReply,
                    route,
                    payload: crate::ws_sbe::encode_error("OMS busy"),
                },
            );
        }
    })?;
    ready.send(()).ok();
    loop {
        client.do_work();
        let mut did_work = sub.poll() > 0;
        for _ in 0..64 {
            let Ok(packet) = replies.try_recv() else {
                break;
            };
            did_work = true;
            if let Err(error) = send_reply(&publications, packet) {
                tracing::warn!(%error, shard=config.shard, "OMS reply not sent");
            }
        }
        if !did_work {
            std::hint::spin_loop();
        }
    }
}

fn send_reply(publications: &BTreeMap<u16, OmsPublication>, packet: Packet) -> Result<()> {
    let Some(publication) = publications.get(&packet.route.gateway_id()) else {
        anyhow::bail!("unknown gateway {}", packet.route.gateway_id());
    };
    publication.send(&Frame::new(packet.kind, packet.route, &packet.payload)?)?;
    Ok(())
}

async fn run_worker(
    state: AppState,
    mut commands: mpsc::Receiver<Packet>,
    replies: mpsc::Sender<Packet>,
) {
    let mut sessions = HashMap::<SessionKey, Session>::new();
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
                tokio::spawn(async move {
                    while let Some((payload, _)) = feed.recv().await {
                        if outgoing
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
                let payload = if let Some(session) = sessions
                    .get(&session_key)
                    .filter(|session| session.user == user)
                {
                    crate::ws_handler::handle_oms_order(
                        user,
                        &packet.payload,
                        &state,
                        &session.direct,
                    )
                    .await
                } else {
                    Some(crate::ws_sbe::encode_error("OMS session unavailable"))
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
            FrameKind::RequestReply | FrameKind::PrivateEvent => {}
        }
    }
}

async fn relay_user_events(
    mut feed: mpsc::Receiver<(Vec<u8>, u64)>,
    subscribers: Subscriptions,
    replies: mpsc::Sender<Packet>,
) {
    while let Some((payload, _)) = feed.recv().await {
        let routes = subscribers
            .iter()
            .map(|entry| *entry.value())
            .collect::<Vec<_>>();
        for route in routes {
            if replies
                .send(Packet {
                    kind: FrameKind::PrivateEvent,
                    route,
                    payload: payload.clone(),
                })
                .await
                .is_err()
            {
                return;
            }
        }
    }
}
