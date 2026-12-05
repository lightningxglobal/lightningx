use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossbeam_queue::ArrayQueue;

use lightning_transport::gateway_link::oms_rpc::{
    Principal, packet_into_request, response_into_packet, status_packet, with_principal,
};
use aeron_wrapper::AeronClient;
use anyhow::{Context, Result, ensure};
use axum::http::StatusCode;
use dashmap::DashMap;
use tokio::sync::{mpsc, oneshot};
use tower_service::Service;

use lightning_transport::aeron::aeron_channels::{OMS_FUNDING_STREAM, aeron_dir};
use crate::entry::rest::AppState;
use lightning_infra::idle::Idle;
use lightning_transport::gateway_link::oms_aeron::{FRAGMENT_LIMIT, OmsPublication, subscribe};
use lightning_transport::gateway_link::oms_link::{
    Frame, FrameKind, OmsShardMap, RequestRoute, gateway_reply_stream, oms_command_stream,
};
use lightning_transport::wire::persist_event::{FundingSettledPayload, PersistFrame};
use lightning_transport::gateway_link::ws_reply::{QueuedReply, ReplyTarget, WsReplySender};

const LOG_TARGET: &str = "lightning_exchange::oms";

const COMMANDS_PER_WORKER: usize = 4096;
const REPLY_QUEUE: usize = 65_536;
const ADMISSION_CACHE_CAPACITY: usize = 1 << 20;

#[derive(Clone)]
pub struct Config {
    pub shard: u16,
    pub shard_count: u16,
    gateways: Vec<u16>,
    workers: usize,
    user_locks: Arc<[UserLock]>,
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
            user_locks: new_user_locks(),
        })
    }

    #[cfg(test)]
    pub(crate) fn for_tests(shard: u16, shard_count: u16, workers: usize) -> Self {
        Self { shard, shard_count, gateways: vec![0], workers, user_locks: new_user_locks() }
    }

    pub fn worker_count(&self) -> usize {
        self.workers
    }

    pub fn worker_index(&self, user_id: i64) -> usize {
        (user_id as usize / usize::from(self.shard_count)) % self.workers
    }

    pub fn user_locks(&self) -> Arc<[UserLock]> {
        self.user_locks.clone()
    }
}

#[derive(Default)]
pub struct UserLock {
    pub state: Mutex<()>,
    pub replies: Mutex<()>,
}

/// The per-user lock table. Split mode shares one with its workers; a
/// single desk builds its own so fill settlement and transfers serialize.
pub fn new_user_locks() -> Arc<[UserLock]> {
    (0..4096).map(|_| UserLock::default()).collect()
}

pub fn user_state_lock(locks: &[UserLock], user_id: i64) -> &UserLock {
    &locks[(user_id as usize) % locks.len()]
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

type AdmissionKey = (i64, lightning_model::ClientOrderId);

/// The orders this worker admitted, by (user, client order id), up to
/// `capacity`; the oldest are evicted first.
pub(crate) struct Admissions {
    by_key: HashMap<AdmissionKey, Admission>,
    history: VecDeque<AdmissionKey>,
    capacity: usize,
    /// Set once anything was evicted: from then on a miss is checked in PG.
    pub(crate) evicted: bool,
}

impl Admissions {
    pub(crate) fn new(capacity: usize) -> Self {
        Self { by_key: HashMap::new(), history: VecDeque::new(), capacity, evicted: false }
    }

    /// The reply to a known client order id: the original acknowledgement
    /// for an identical request, a `duplicate_client_order_id` rejection
    /// for other content. None for an id not admitted here.
    pub(crate) fn answer(&self, key: &AdmissionKey, request: &[u8]) -> Option<Vec<u8>> {
        let admission = self.by_key.get(key)?;
        Some(if admission.request == request {
            admission.ack.clone()
        } else {
            lightning_transport::wire::ws_sbe::encode_order_rejected(
                lightning_model::OrderReason::DuplicateClientOrderId,
                Some(&key.1),
            )
        })
    }

    pub(crate) fn admit(&mut self, key: AdmissionKey, request: Vec<u8>, ack: Vec<u8>) {
        if self.history.len() == self.capacity {
            if let Some(oldest) = self.history.pop_front() {
                self.by_key.remove(&oldest);
            }
            self.evicted = true;
        }
        self.history.push_back(key);
        self.by_key.insert(key, Admission { request, ack });
    }
}

/// The client order id of a place-order command, when it has a valid one:
/// the admission key. An invalid id gets no key; the order handler rejects
/// it (`invalid_client_order_id`).
pub(crate) fn order_key(packet: &[u8]) -> Option<lightning_model::ClientOrderId> {
    use lightning_transport::wire::ws_sbe;
    let (&format, body) = packet.split_first()?;
    let key = match format {
        0 => {
            let (id, ..) = ws_sbe::decode_client_place_order(body)?;
            (id != 0).then(|| id.to_string())?
        }
        1 => {
            let json: serde_json::Value = serde_json::from_slice(body).ok()?;
            if json["type"] != "place_order" {
                return None;
            }
            json["client_order_id"].as_str()?.to_owned()
        }
        _ => return None,
    };
    lightning_model::ClientOrderId::parse(&key).ok()
}

type SessionKey = (u16, u64, u64);
type Subscriptions = Arc<DashMap<SessionKey, RequestRoute>>;
type UserSubscriptions = Arc<DashMap<i64, Subscriptions>>;

fn key(route: RequestRoute) -> SessionKey {
    (
        route.gateway_id(),
        route.gateway_epoch(),
        route.connection_id(),
    )
}

struct Session {
    user: i64,
    direct: WsReplySender,
}

type OrderOwner = Arc<dyn Fn(i64, u64) -> bool + Send + Sync>;

pub async fn start(
    config: Config,
    state: AppState,
    is_owner: OrderOwner,
    mgmt: crate::mgmt::MgmtQueues,
) -> Result<()> {
    let replies = Arc::new(ArrayQueue::new(REPLY_QUEUE));
    let subscriptions = Arc::new(DashMap::new());
    let mut rest = crate::entry::rest::rest_router(state.clone());
    let (management, mut requests) = mpsc::channel::<Packet>(COMMANDS_PER_WORKER);
    let management_replies = replies.clone();
    tokio::spawn(async move {
        while let Some(packet) = requests.recv().await {
            let route = packet.route;
            let payload = match packet_into_request(&packet.payload) {
                Some((_, Principal::User(claims))) if claims.sub != route.user_id() => {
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
            let mut reply = QueuedReply {
                kind: FrameKind::RestReply,
                target: ReplyTarget::Session(route),
                payload,
            };
            while let Err(full) = management_replies.push(reply) {
                reply = full;
                tokio::task::yield_now().await;
            }
        }
    });

    let shard = config.shard;
    let mut commands = Vec::with_capacity(config.workers);
    for index in 0..config.workers {
        let queue = Arc::new(ArrayQueue::new(COMMANDS_PER_WORKER));
        commands.push(queue.clone());
        let worker_state = state.clone();
        let replies = replies.clone();
        let is_owner = is_owner.clone();
        let subscriptions = subscriptions.clone();
        let locks = config.user_locks();
        let mgmt_commands = mgmt.commands[index].clone();
        let mgmt_results = mgmt.results.clone();
        let runtime = tokio::runtime::Handle::current();
        std::thread::Builder::new()
            .name(format!("oms-{shard}-order-{index}"))
            .spawn(move || {
                runtime.block_on(run_worker(
                    worker_state,
                    queue,
                    replies,
                    is_owner,
                    subscriptions,
                    locks,
                    mgmt_commands,
                    mgmt_results,
                ))
            })?;
    }

    let (funding, decisions) = mpsc::channel(64);
    tokio::spawn(apply_funding(state, decisions, config.user_locks()));
    let (send_ready, send_completion) = oneshot::channel();
    let gateway_ids = config.gateways.clone();
    std::thread::Builder::new()
        .name(format!("oms-{shard}-reply-send"))
        .spawn({
            let replies = replies.clone();
            move || {
                if let Err(error) =
                    run_reply_sender(gateway_ids, replies, subscriptions, send_ready)
                {
                    tracing::error!(target: LOG_TARGET, %error, "OMS reply publisher stopped");
                    std::process::exit(1);
                }
            }
        })?;
    let (recv_ready, recv_completion) = oneshot::channel();
    std::thread::Builder::new()
        .name(format!("oms-{shard}-order-recv"))
        .spawn(move || {
            if let Err(error) =
                run_order_receiver(config, commands, replies, management, funding, recv_ready)
            {
                tracing::error!(target: LOG_TARGET, %error, "OMS command receiver stopped");
                std::process::exit(1);
            }
        })?;
    send_completion
        .await
        .context("OMS reply publisher startup")?;
    recv_completion
        .await
        .context("OMS command receiver startup")?;
    tracing::info!(target: LOG_TARGET, shard, "OMS ready on Aeron");
    Ok(())
}

fn enqueue_reply(replies: &ArrayQueue<QueuedReply>, packet: Packet) {
    let mut reply = QueuedReply {
        target: ReplyTarget::Session(packet.route),
        kind: packet.kind,
        payload: packet.payload,
    };
    while let Err(full) = replies.push(reply) {
        reply = full;
        std::hint::spin_loop();
    }
}

fn run_order_receiver(
    config: Config,
    commands: Vec<Arc<ArrayQueue<Packet>>>,
    replies: Arc<ArrayQueue<QueuedReply>>,
    management: mpsc::Sender<Packet>,
    funding: mpsc::Sender<FundingSettledPayload>,
    ready: oneshot::Sender<()>,
) -> Result<()> {
    let client = AeronClient::new(&aeron_dir())?;
    let shards = OmsShardMap::new(config.shard_count)?;
    let mut sub = subscribe(&client, oms_command_stream(config.shard), |bytes| {
        let Ok(frame) = Frame::decode(bytes) else {
            return;
        };
        let route = frame.route();
        if !config.gateways.contains(&route.gateway_id()) {
            return;
        }
        let request = frame.kind() == FrameKind::RestRequest;
        if !(request && route.user_id() == 0) && shards.owner(route.user_id()) != Ok(config.shard) {
            enqueue_reply(
                &replies,
                rejection(
                    route,
                    request,
                    StatusCode::MISDIRECTED_REQUEST,
                    "wrong OMS shard",
                ),
            );
            return;
        }
        let packet = Packet {
            kind: frame.kind(),
            route,
            payload: frame.payload().to_vec(),
        };
        let accepted = if request {
            management.try_send(packet).is_ok()
        } else {
            commands[config.worker_index(route.user_id())]
                .push(packet)
                .is_ok()
        };
        if !accepted {
            enqueue_reply(
                &replies,
                rejection(route, request, StatusCode::SERVICE_UNAVAILABLE, "OMS busy"),
            );
        }
    })?;
    let mut funding_sub = subscribe(&client, OMS_FUNDING_STREAM, |bytes| {
        if let Some(decision) =
            PersistFrame::from_bytes(bytes).and_then(|frame| frame.as_funding_settled())
        {
            if let Err(error) = funding.try_send(decision) {
                tracing::error!(target: LOG_TARGET, %error, "OMS funding worker queue failed");
                std::process::exit(1);
            }
        }
    })?;
    let _ = ready.send(());
    let mut idle = Idle::from_env("OMS_AERON_SPIN");
    loop {
        client.do_work();
        // Only this thread produces commands. Leave the next fragment batch
        // in Aeron if any worker cannot accept it.
        let received = commands
            .iter()
            .all(|q| q.capacity() - q.len() >= FRAGMENT_LIMIT)
            && sub.poll() > 0;
        idle.idle((funding_sub.poll() > 0) | received);
    }
}

struct GatewayOutput {
    publication: OmsPublication,
    pending: VecDeque<Packet>,
    disconnected_since: Option<Instant>,
    expired_epoch: Option<u64>,
}

fn run_reply_sender(
    gateway_ids: Vec<u16>,
    replies: Arc<ArrayQueue<QueuedReply>>,
    subscriptions: UserSubscriptions,
    ready: oneshot::Sender<()>,
) -> Result<()> {
    let client = AeronClient::new(&aeron_dir())?;
    let mut outputs = gateway_ids
        .into_iter()
        .map(|id| {
            OmsPublication::new(&client, gateway_reply_stream(id)).map(|publication| {
                (
                    id,
                    GatewayOutput {
                        publication,
                        pending: VecDeque::new(),
                        disconnected_since: None,
                        expired_epoch: None,
                    },
                )
            })
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let _ = ready.send(());
    let mut idle = Idle::from_env("OMS_AERON_SPIN");
    let mut delivery: Option<(QueuedReply, VecDeque<RequestRoute>)> = None;
    loop {
        client.do_work();
        let mut did_work = false;
        for (&id, output) in &mut outputs {
            for _ in 0..64 {
                let Some(packet) = output.pending.front() else {
                    break;
                };
                let frame = Frame::new(packet.kind, packet.route, &packet.payload)?;
                match output.publication.send(&frame) {
                    Ok(()) => {
                        output.disconnected_since = None;
                        output.pending.pop_front();
                        did_work = true;
                    }
                    Err(aeron_wrapper::Error::BackPressured) => {
                        output.disconnected_since = None;
                        break;
                    }
                    Err(aeron_wrapper::Error::NotConnected) => {
                        if output
                            .disconnected_since
                            .get_or_insert_with(Instant::now)
                            .elapsed()
                            < Duration::from_secs(2)
                        {
                            break;
                        }
                        let epoch = packet.route.gateway_epoch();
                        output.expired_epoch = Some(epoch);
                        output
                            .pending
                            .retain(|packet| packet.route.gateway_epoch() != epoch);
                        for routes in subscriptions.iter() {
                            routes.value().retain(|_, route| {
                                route.gateway_id() != id || route.gateway_epoch() != epoch
                            });
                        }
                        tracing::warn!(
                            target: LOG_TARGET,
                            gateway = id,
                            epoch,
                            "OMS closed disconnected Gateway reply routes"
                        );
                        did_work = true;
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        }
        for _ in 0..64 {
            if delivery.is_none() {
                let Some(reply) = replies.pop() else { break };
                let user = match reply.target {
                    ReplyTarget::User(user) => Some(user),
                    ReplyTarget::Session(route)
                        if reply.kind == FrameKind::PrivateEvent
                            && reply.payload.first() == Some(&lightning_transport::wire::ws_sbe::ORDER_UPDATE) =>
                    {
                        Some(route.user_id())
                    }
                    ReplyTarget::Session(_) => None,
                };
                let routes = match user {
                    Some(user) => subscriptions
                        .get(&user)
                        .map(|routes| routes.iter().map(|entry| *entry.value()).collect())
                        .unwrap_or_default(),
                    None => match reply.target {
                        ReplyTarget::Session(route) => VecDeque::from([route]),
                        ReplyTarget::User(_) => unreachable!(),
                    },
                };
                delivery = Some((reply, routes));
            }
            let (reply, routes) = delivery.as_mut().unwrap();
            while let Some(route) = routes.front().copied() {
                let Some(output) = outputs.get_mut(&route.gateway_id()) else {
                    routes.pop_front();
                    continue;
                };
                if output.expired_epoch == Some(route.gateway_epoch()) {
                    routes.pop_front();
                    continue;
                }
                if output.pending.len() == REPLY_QUEUE {
                    break;
                }
                routes.pop_front();
                output.pending.push_back(Packet {
                    kind: reply.kind,
                    route,
                    payload: if routes.is_empty() {
                        std::mem::take(&mut reply.payload)
                    } else {
                        reply.payload.clone()
                    },
                });
                did_work = true;
            }
            if !routes.is_empty() {
                break;
            }
            delivery = None;
        }
        idle.idle(did_work);
    }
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
            payload: lightning_transport::wire::ws_sbe::encode_error(reason),
        }
    }
}

async fn apply_funding(
    state: AppState,
    mut decisions: mpsc::Receiver<FundingSettledPayload>,
    locks: Arc<[UserLock]>,
) {
    use lightning_domain::risk::funding::{apply_delta_in_memory, compute_settlement};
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
        let settlement = compute_settlement(
            positions,
            decision.mark_price_ticks,
            decision.notional_scale,
            decision.rate_e9,
        );
        // The aggregate residual is posted by pg-writer once for the symbol.
        for delta in &settlement.deltas {
            let _guard = user_state_lock(&locks, delta.user_id)
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            apply_delta_in_memory(&state.risk_engine, delta);
            crate::risk::account_push::push_stored(&state.user_tx, &state.risk_engine, delta.user_id);
        }
        applied.insert(symbol, boundary);
        state.funding_view.insert(
            lightning_transport::wire::persist_event::unpack_str(&symbol).to_owned(),
            (decision.next_settlement_at_ms, decision.rate_e9, 0),
        );
    }
}

async fn run_worker(
    state: AppState,
    commands: Arc<ArrayQueue<Packet>>,
    replies: Arc<ArrayQueue<QueuedReply>>,
    is_owner: OrderOwner,
    users: UserSubscriptions,
    locks: Arc<[UserLock]>,
    mgmt: Arc<ArrayQueue<crate::mgmt::MgmtCommand>>,
    mgmt_results: Arc<ArrayQueue<crate::mgmt::MgmtResult>>,
) {
    let mut sessions = HashMap::<SessionKey, Session>::new();
    let mut admissions = Admissions::new(ADMISSION_CACHE_CAPACITY);
    // PG is checked for a client order id only once the admission cache
    // has evicted something: this is a dedicated order worker and does no
    // database work on the normal path. A reused id after an OMS restart is
    // not caught here; pg-writer then stores the second order without its
    // client id (it never stops a writer lane), which is the safety net.
    let mut idle = Idle::from_env("OMS_AERON_SPIN");
    loop {
        let packet = commands.pop();
        let did_mgmt = state.persist_pub.as_deref().is_some_and(|persist| {
            crate::mgmt::drain_one_mgmt(
                &mgmt,
                &mgmt_results,
                &state.transfers,
                &state.risk_engine,
                &crate::runtime::SpinningQueue(persist),
            )
        });
        let Some(packet) = packet else {
            idle.idle(did_mgmt);
            continue;
        };
        idle.idle(true);
        let route = packet.route;
        let session_key = key(route);
        let user = route.user_id();
        match packet.kind {
            FrameKind::SessionOpen => {
                if sessions.contains_key(&session_key) {
                    continue;
                }
                crate::entry::rest::load_account_if_absent(&state, user);
                let subscriptions = users
                    .entry(user)
                    .or_insert_with(|| {
                        state.user_tx.register_sender(
                            user,
                            WsReplySender::Oms {
                                target: ReplyTarget::User(user),
                                queue: replies.clone(),
                            },
                        );
                        Arc::new(DashMap::new())
                    })
                    .clone();
                subscriptions.insert(session_key, route);
                let direct = WsReplySender::Oms {
                    target: ReplyTarget::Session(route),
                    queue: replies.clone(),
                };
                sessions.insert(session_key, Session { user, direct });
                enqueue_reply(
                    &replies,
                    Packet {
                        kind: FrameKind::RequestReply,
                        route,
                        payload: lightning_transport::wire::ws_sbe::encode_auth_ok(user),
                    },
                );
            }
            FrameKind::SessionClose => {
                if sessions
                    .get(&session_key)
                    .is_some_and(|session| session.user == user)
                {
                    sessions.remove(&session_key);
                    if let Some(subscribers) = users.get(&user).map(|entry| entry.value().clone()) {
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
                        if let Some(answer) =
                            order_key.as_ref().and_then(|key| admissions.answer(key, &packet.payload))
                        {
                            Some(answer)
                        } else {
                            let existing =
                                if let Some((uid, key)) = order_key.as_ref().filter(|_| admissions.evicted) {
                                    sqlx::query_scalar::<_, i64>(
                                    "SELECT id FROM orders WHERE user_id=$1 AND client_order_id=$2",
                                )
                                .bind(uid)
                                .bind(key.as_str())
                                .fetch_optional(state.db.as_ref())
                                .await
                                } else {
                                    Ok(None)
                                };
                            let coid = order_key.as_ref().map(|(_, coid)| coid);
                            match existing {
                                // Its content is not compared here: the
                                // customer queries the existing order.
                                Ok(Some(_)) => Some(lightning_transport::wire::ws_sbe::encode_order_rejected(
                                    lightning_model::OrderReason::DuplicateClientOrderId,
                                    coid,
                                )),
                                Err(error) => {
                                    tracing::warn!(target: LOG_TARGET, %error, user, "failed to verify existing client order key");
                                    Some(lightning_transport::wire::ws_sbe::encode_order_rejected(
                                        lightning_model::OrderReason::SystemBusy,
                                        coid,
                                    ))
                                }
                                Ok(None) => {
                                    let response = crate::entry::ws::handle_oms_order(
                                        user,
                                        &packet.payload,
                                        &state,
                                        &session.direct,
                                        |order| is_owner(user, order),
                                        user_state_lock(&locks, user),
                                    )
                                    .await;
                                    if let Some((key, ack)) =
                                        order_key.zip(response.as_ref().filter(|ack| {
                                            ack.first() == Some(&lightning_transport::wire::ws_sbe::ORDER_SUBMITTED)
                                        }))
                                    {
                                        admissions.admit(key, packet.payload, ack.clone());
                                    }
                                    response
                                }
                            }
                        }
                    }
                    None => Some(lightning_transport::wire::ws_sbe::encode_error("OMS session unavailable")),
                };
                if let Some(payload) = payload {
                    enqueue_reply(
                        &replies,
                        Packet {
                            kind: FrameKind::RequestReply,
                            route,
                            payload,
                        },
                    );
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shard_lanes_cover_all_workers() {
        let config = Config {
            shard: 1,
            shard_count: 4,
            gateways: vec![0],
            workers: 4,
            user_locks: Arc::from([UserLock::default()]),
        };
        let lanes: Vec<_> = [1, 5, 9, 13, 17]
            .into_iter()
            .map(|uid| config.worker_index(uid))
            .collect();
        assert_eq!(lanes, [0, 1, 2, 3, 0]);
    }

    /// Each user a funding settlement touches gets one push of the account
    /// after the settlement.
    #[tokio::test]
    async fn funding_settlement_pushes_the_trading_account() {
        use crate::risk::account_push::tests::{as_pushed, connect, pushed};
        const SCALE: i64 = 1_000_000;
        let (uid, symbol) = (7, lightning_transport::wire::persist_event::pack_str("BTC_USDT"));
        let state = crate::entry::rest::test_state(uid);
        let engine = &state.risk_engine;
        engine.initialize_account(uid, 1_000_000_000_000);
        engine.check_and_reserve_margin(uid, 50_000_000_000).unwrap();
        engine.on_fill(uid, symbol, lightning_model::Side::Buy, 5_000_000, 100_000, 50_000_000_000, SCALE, 10, 50, 0);
        let before = engine.stored_account_view(uid).unwrap();
        let mut rx = connect(&state.user_tx, uid, 8);

        let (decisions, decisions_rx) = mpsc::channel(1);
        decisions.send(FundingSettledPayload {
            symbol,
            rate_e9: 1_000_000,
            mark_price_ticks: 5_000_000,
            notional_scale: SCALE,
            settled_at_ms: 1,
            next_settlement_at_ms: 2,
        }).await.unwrap();
        drop(decisions);
        apply_funding(state.clone(), decisions_rx, new_user_locks()).await;

        let after = engine.stored_account_view(uid).unwrap();
        assert!(after.equity < before.equity, "the long paid no funding");
        assert_eq!(pushed(&mut rx), vec![as_pushed(after)]);
    }
}
