pub(crate) mod admission;
use admission::Command;
mod external;
mod recipients;
use recipients::Recipients;
use external::external_funding;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossbeam_queue::ArrayQueue;

use aeron_wrapper::AeronClient;
use anyhow::{Context, Result, ensure};
use axum::http::StatusCode;
use crate::entry::rest::UserTxRegistry;
use lightning_transport::gateway_link::oms_link::{ALL_CHANNELS, channel};
#[cfg(test)]
use lightning_transport::gateway_link::oms_link::{ORDERS, TRADES};
use lightning_transport::gateway_link::oms_rpc::{
    Principal, packet_into_request, response_into_packet, status_packet, with_principal,
};
use tokio::sync::{mpsc, oneshot};
use tower_service::Service;

use crate::entry::rest::AppState;
use lightning_infra::idle::Idle;
use lightning_transport::aeron::aeron_channels::{OMS_FUNDING_STREAM, aeron_dir};
use lightning_transport::gateway_link::oms_aeron::{FRAGMENT_LIMIT, OmsPublication, subscribe};
use lightning_transport::gateway_link::oms_link::{
    Frame, FrameKind, OmsShardMap, RequestRoute, gateway_reply_stream, oms_command_stream,
};
use lightning_transport::trace;
use lightning_transport::gateway_link::ws_reply::{QueuedReply, ReplyTarget, WsReplySender};
use lightning_transport::wire::persist_event::{FundingSettledPayload, PersistFrame};

const LOG_TARGET: &str = "lightning_exchange::oms";

const COMMANDS_PER_WORKER: usize = 4096;
const REPLY_QUEUE: usize = 65_536;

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
        Self {
            shard,
            shard_count,
            gateways: vec![0],
            workers,
            user_locks: new_user_locks(),
        }
    }

    pub fn worker_count(&self) -> usize {
        self.workers
    }

    pub fn worker_index(&self, user_id: i64) -> usize {
        (lightning_domain::counter_shard::account_owner(user_id) as usize / usize::from(self.shard_count)) % self.workers
    }

    pub fn user_locks(&self) -> Arc<[UserLock]> {
        self.user_locks.clone()
    }
}

#[derive(Default)]
pub struct UserLock {
    pub control: tokio::sync::Mutex<std::collections::HashMap<i64, String>>,
    pub state: Mutex<()>,
    pub replies: Mutex<()>,
    bulk: Mutex<std::collections::HashSet<(i64, Option<String>)>>,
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
    /// Latency-trace id from the gateway; 0 = untraced.
    trace_id: i64,
}

type SessionKey = (u16, u64, u64);
fn key(route: RequestRoute) -> SessionKey {
    (
        route.gateway_id(),
        route.gateway_epoch(),
        route.connection_id(),
    )
}

// Only the submitting connection owns the first reply's timing.
fn delivery_trace(target: &ReplyTarget, route: RequestRoute, id: i64) -> i64 {
    match target {
        ReplyTarget::Session(origin) if key(*origin) == key(route) => id,
        _ => 0,
    }
}

fn reply_trace(id: i64, taken: bool, payload: &[u8], timings: bool) -> i64 {
    if timings {
        if taken && payload.first() == Some(&lightning_transport::wire::ws_sbe::ORDER_SUBMITTED) {
            return id;
        }
        return 0;
    }
    if taken { 0 } else { id }
}

struct Session {
    user: i64,
    direct: WsReplySender,
}

pub(crate) async fn start(
    config: Config,
    state: AppState,
    mgmt: crate::mgmt::MgmtQueues,
    multi_partition: bool,
    catalog_workers: Option<Vec<crate::catalog::OrderWorker>>,
) -> Result<admission::Shutdown> {
    let (dispatch, live, books) = admission::Dispatch::init(&config).await?;
    let rest_dispatch = dispatch.clone();
    let mut workers = catalog_workers.map(Vec::into_iter);
    let replies = Arc::new(ArrayQueue::new(REPLY_QUEUE));
    let registry = state.user_tx.clone();
    let mut rest = crate::entry::rest::rest_router(state.clone());
    let (management, mut requests) = mpsc::channel::<Packet>(COMMANDS_PER_WORKER);
    let management_replies = replies.clone();
    let management_task = tokio::spawn(async move {
        while let Some(packet) = requests.recv().await {
            let route = packet.route;
            let payload = match packet_into_request(&packet.payload) {
                Some((_, Principal::User(claims))) if claims.sub != route.user_id() => {
                    status_packet(StatusCode::MISDIRECTED_REQUEST)
                }
                Some((request, principal)) => {
                    match admission::REST.scope(rest_dispatch.clone(), with_principal(principal, rest.call(request))).await {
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
                trace_id: 0,
            };
            while let Err(full) = management_replies.push(reply) {
                reply = full;
                tokio::task::yield_now().await;
            }
        }
    });

    let shard = config.shard;
    let commands = dispatch.queues.clone();
    for (index, book) in books.into_iter().enumerate() {
        let queue = commands[index].clone();
        let live = live.clone();
        let worker_state = state.clone();
        let catalog = workers.as_mut().map(|w| w.next().expect("one directory per worker"));
        let replies = replies.clone();
        let locks = config.user_locks();
        let mgmt_commands = mgmt.commands[index].clone();
        let mgmt_results = mgmt.results.clone();
        let runtime = tokio::runtime::Handle::current();
        std::thread::Builder::new()
            .name(format!("oms-{shard}-order-{index}"))
            .spawn(move || {
                runtime.block_on(admission::worker(live, book, run_worker(
                    worker_state,
                    catalog,
                    queue,
                    replies,
                    locks,
                    mgmt_commands,
                    mgmt_results,
                )))
            })?;
    }

    let funding = if let Some(bus) = risk_feed::settlements::Config::load()? {
        let stream = bus.subscribe(shard)?;
        let locks = config.user_locks();
        let mark_partition = shard == 0 || multi_partition;
        tokio::spawn(async move {
            if let Err(error) = external_funding(state, stream, locks, mark_partition).await {
                tracing::error!(%error, shard, "funding consumer stopped");
                std::process::exit(1);
            }
        });
        None
    } else {
        let (funding, decisions) = mpsc::channel(64);
        tokio::spawn(apply_funding(state, decisions, config.user_locks(), multi_partition && shard != 0));
        Some(funding)
    };
    let (send_ready, send_completion) = oneshot::channel();
    let gateway_ids = config.gateways.clone();
    std::thread::Builder::new()
        .name(format!("oms-{shard}-reply-send"))
        .spawn({
            let replies = replies.clone();
            move || {
                if let Err(error) = run_reply_sender(gateway_ids, replies, registry, send_ready) {
                    tracing::error!(target: LOG_TARGET, %error, "OMS reply publisher stopped");
                    std::process::exit(1);
                }
            }
        })?;
    let (stop, stopped) = oneshot::channel();
    let (recv_ready, recv_completion) = oneshot::channel();
    std::thread::Builder::new()
        .name(format!("oms-{shard}-order-recv"))
        .spawn(move || {
            if let Err(error) =
                run_order_receiver(config, commands, replies, management, funding, recv_ready, stopped)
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
    Ok(admission::Shutdown { dispatch, stop, management_task })
}

fn enqueue_reply(replies: &ArrayQueue<QueuedReply>, packet: Packet) {
    let mut reply = QueuedReply {
        target: ReplyTarget::Session(packet.route),
        kind: packet.kind,
        payload: packet.payload,
        trace_id: packet.trace_id,
    };
    while let Err(full) = replies.push(reply) {
        reply = full;
        std::hint::spin_loop();
    }
}

fn run_order_receiver(
    config: Config,
    commands: Vec<Arc<ArrayQueue<Command>>>,
    replies: Arc<ArrayQueue<QueuedReply>>,
    management: mpsc::Sender<Packet>,
    funding: Option<mpsc::Sender<FundingSettledPayload>>,
    ready: oneshot::Sender<()>,
    mut stopped: oneshot::Receiver<()>,
) -> Result<()> {
    let client = AeronClient::new(&aeron_dir())?;
    let shards = OmsShardMap::new(config.shard_count)?;
    let worker_commands = commands.clone();
    let mut current = HashMap::new();
    let mut retired = std::collections::HashSet::new();
    let mut sub = subscribe(&client, oms_command_stream(config.shard), move |bytes| {
        let Ok(frame) = Frame::decode(bytes) else {
            return;
        };
        trace::record(trace::MS_OMS_CMD_RECV, frame.trace_id());
        let route = frame.route();
        if !config.gateways.contains(&route.gateway_id()) {
            return;
        }
        let id = route.gateway_id();
        let epoch = route.gateway_epoch();
        if current.get(&id) != Some(&epoch) {
            if retired.contains(&(id, epoch)) {
                return;
            }
            if let Some(old) = current.insert(id, epoch) {
                retired.insert((id, old));
            }
            // Fence old worker results in the reply queue before dispatching new commands.
            enqueue_reply(
                &replies,
                Packet {
                    kind: FrameKind::Heartbeat,
                    route,
                    payload: vec![1],
                    trace_id: 0,
                },
            );
        }
        if frame.kind() == FrameKind::Heartbeat && route.user_id() == 0 {
            enqueue_reply(
                &replies,
                Packet {
                    kind: FrameKind::Heartbeat,
                    route,
                    payload: vec![],
                    trace_id: 0,
                },
            );
            return;
        }
        if !matches!(
            frame.kind(),
            FrameKind::SessionOpen
                | FrameKind::SessionClose
                | FrameKind::SubscriptionSet
                | FrameKind::RestRequest
                | FrameKind::OrderCommand
        ) {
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
            trace_id: frame.trace_id(),
        };
        let accepted = if request {
            management.try_send(packet).is_ok()
        } else {
            worker_commands[config.worker_index(route.user_id())]
                .push(Command::Wire(packet))
                .is_ok()
        };
        if !accepted {
            enqueue_reply(
                &replies,
                rejection(route, request, StatusCode::SERVICE_UNAVAILABLE, "OMS busy"),
            );
        }
    })?;
    let funding_channel = lightning_transport::gateway_link::oms_aeron::channel();
    let mut funding_sub = if let Some(funding) = funding {
        Some(client.add_local_subscription(&funding_channel, OMS_FUNDING_STREAM, FRAGMENT_LIMIT, move |bytes| {
            if let Some(decision) =
                PersistFrame::from_bytes(bytes).and_then(|frame| frame.as_funding_settled())
            {
                if let Err(error) = funding.try_send(decision) {
                    tracing::error!(target: LOG_TARGET, %error, "OMS funding worker queue failed");
                    std::process::exit(1);
                }
            }
        })?)
    } else { None };
    let _ = ready.send(());
    let mut idle = Idle::from_env("OMS_AERON_SPIN");
    loop {
        client.do_work();
        if stopped.try_recv().is_ok() { return Ok(()); }
        // REST leaves one fragment batch of headroom. Leave the next batch
        // in Aeron if any worker cannot accept it.
        let received = commands
            .iter()
            .all(|q| q.capacity() - q.len() >= FRAGMENT_LIMIT)
            && sub.poll() > 0;
        idle.idle(funding_sub.as_mut().is_some_and(|s| s.poll() > 0) | received);
    }
}

#[test]
fn subscription_change_only_invalidates_queued_events_for_that_user_and_channel() {
    let mut pending = RevokedEvents::default();
    pending.revoke(7, 1, 4);
    pending.revoke(7, ALL_CHANNELS, 6);
    assert!(pending.skip(7, 2, 3));
    assert!(!pending.skip(7, 1, 3));
    assert!(!pending.skip(8, 2, 3));
    assert!(!pending.skip(7, 2, 4));
}

// Queue sequence is local to one gateway. Revocation covers packets already
// queued, even if a new subscription arrives before the queue drains.
#[derive(Default)]
struct RevokedEvents {
    until: HashMap<i64, [u64; 8]>,
}

impl RevokedEvents {
    fn revoke(&mut self, user: i64, mask: u8, end: u64) {
        if mask == ALL_CHANNELS { return; }
        let limits = self.until.entry(user).or_default();
        for (i, limit) in limits.iter_mut().enumerate() {
            if mask & (1 << i) == 0 { *limit = end; }
        }
    }

    fn skip(&self, user: i64, bit: u8, seq: u64) -> bool {
        self.until.get(&user).is_some_and(|limits|
            bit != 0 && seq < limits[bit.trailing_zeros() as usize])
    }
}

struct GatewayOutput {
    head: u64,
    revoked: RevokedEvents,
    publication: OmsPublication,
    pending: VecDeque<Packet>,
    epoch: Option<u64>,
    last_seen: Instant,
    generation: u64,
    overflow: bool,
}

impl GatewayOutput {
    fn pop(&mut self) {
        let packet = self.pending.pop_front().unwrap();
        // The subscription ACK follows all affected packets. Retire its
        // cutoff even if traffic on this gateway never stops.
        if packet.kind == FrameKind::SubscriptionApplied && !self.revoked.until.is_empty() {
            let user = packet.route.user_id();
            if self.revoked.until.get(&user).is_some_and(|limits| limits.iter().all(|&n| n <= self.head)) {
                self.revoked.until.remove(&user);
            }
        }
        self.head += 1;
    }

    fn enqueue(&mut self, packet: Packet) {
        if self.pending.len() >= REPLY_QUEUE {
            self.overflow = true;
        } else {
            self.pending.push_back(packet);
        }
    }

    fn reset(&mut self) {
        self.publication.discard_partial();
        self.pending.clear();
        self.revoked.until.clear();
        self.epoch = None;
        self.generation = self.generation.wrapping_add(1);
        self.overflow = false;
    }
}

fn run_reply_sender(
    gateway_ids: Vec<u16>,
    replies: Arc<ArrayQueue<QueuedReply>>,
    registry: Arc<UserTxRegistry>,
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
                        head: 0,
                        revoked: RevokedEvents::default(),
                        epoch: None,
                        last_seen: Instant::now(),
                        generation: std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap()
                            .as_nanos() as u64,
                        overflow: false,
                    },
                )
            })
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let _ = ready.send(());
    let mut idle = Idle::from_env("OMS_AERON_SPIN");
    let mut subscriptions = Recipients::default();
    let mut cycles = 0u16;
    let mut health = Instant::now();
    let audit = std::env::var_os("OMS_AUDIT_PRIVATE_DELIVERY").is_some();
    loop {
        client.do_work();
        let mut did_work = false;
        cycles = cycles.wrapping_add(1);
        let check = cycles % 256 == 0 && health.elapsed() >= Duration::from_millis(250);
        if check {
            health = Instant::now();
            while let Some(user) = registry.resync.pop() {
                for route in subscriptions
                    .targets(user, lightning_transport::gateway_link::oms_link::ACCOUNT)
                {
                    outputs.get_mut(&route.gateway_id()).unwrap().overflow = true;
                }
            }
        }
        for (&id, output) in &mut outputs {
            if output.overflow
                || (check
                    && output.epoch.is_some()
                    && output.last_seen.elapsed() > Duration::from_secs(5))
            {
                output.reset();
                subscriptions.remove_gateway(id, &registry, &replies);
                tracing::warn!(gateway = id, "expired gateway subscriptions");
            }
            for _ in 0..64 {
                let Some(packet) = output.pending.front() else {
                    break;
                };
                if !output.revoked.until.is_empty() && packet.kind == FrameKind::UserEvent
                    && output.revoked.skip(packet.route.user_id(), channel(&packet.payload), output.head) {
                    output.publication.discard_partial();
                    output.pop();
                    did_work = true;
                    continue;
                }
                let frame = Frame::new(packet.kind, packet.route, &packet.payload)?
                    .with_trace_id(packet.trace_id);
                match output.publication.publish(&frame) {
                    Ok(()) => {
                        if packet.trace_id != 0 {
                            let ack = trace::order_timings()
                                && packet.payload.first() == Some(&lightning_transport::wire::ws_sbe::ORDER_SUBMITTED);
                            trace::record(if ack { trace::MS_OMS_ACK_SENT } else { trace::MS_OMS_REPLY_SENT }, packet.trace_id);
                        }
                        if audit && packet.kind == FrameKind::UserEvent {
                            tracing::info!(
                                gateway = id,
                                user = packet.route.user_id(),
                                channel = channel(&packet.payload),
                                "private_delivery"
                            );
                        }
                        output.pop();
                        did_work = true;
                    }
                    Err(
                        aeron_wrapper::Error::BackPressured | aeron_wrapper::Error::NotConnected,
                    ) => break,
                    Err(error) => return Err(error.into()),
                }
            }
        }
        for _ in 0..64 {
            let Some(mut reply) = replies.pop() else {
                break;
            };
            did_work = true;
            let bit = if reply.kind == FrameKind::PrivateEvent {
                channel(&reply.payload)
            } else {
                0
            };
            if bit != 0 {
                let user = match reply.target {
                    ReplyTarget::Session(r) => r.user_id(),
                    ReplyTarget::User(user) => user,
                };
                let mut targets = subscriptions.targets(user, bit).peekable();
                while let Some(mut route) = targets.next() {
                    let output = outputs.get_mut(&route.gateway_id()).unwrap();
                    if output.epoch != Some(route.gateway_epoch()) {
                        continue;
                    }
                    if let ReplyTarget::Session(origin) = reply.target {
                        if route.gateway_id() == origin.gateway_id()
                            && route.gateway_epoch() == origin.gateway_epoch()
                        {
                            route = origin;
                        }
                    }
                    let payload = if targets.peek().is_some() {
                        reply.payload.clone()
                    } else {
                        std::mem::take(&mut reply.payload)
                    };
                    output.enqueue(Packet {
                        kind: FrameKind::UserEvent,
                        route,
                        payload,
                        trace_id: delivery_trace(&reply.target, route, reply.trace_id),
                    });
                }
                continue;
            }
            let ReplyTarget::Session(route) = reply.target else {
                continue;
            };
            let id = route.gateway_id();
            let Some(output) = outputs.get_mut(&id) else {
                continue;
            };
            if reply.kind == FrameKind::Heartbeat {
                if output.epoch.is_some_and(|e| e != route.gateway_epoch()) {
                    output.reset();
                    subscriptions.remove_gateway(id, &registry, &replies);
                }
                output.epoch = Some(route.gateway_epoch());
                output.last_seen = Instant::now();
                if !reply.payload.is_empty() {
                    continue;
                }
            }
            if output.epoch != Some(route.gateway_epoch()) {
                continue;
            }
            match reply.kind {
                FrameKind::Heartbeat => reply.payload = output.generation.to_le_bytes().to_vec(),
                FrameKind::SessionOpen | FrameKind::SessionClose | FrameKind::SubscriptionSet => {
                    let mask = reply.payload[0];
                    if !subscriptions.set(route, mask) {
                        continue;
                    }
                    subscriptions.refresh(route.user_id(), &registry, &replies);
                    if !output.pending.is_empty() {
                        output.revoked.revoke(route.user_id(), mask, output.head + output.pending.len() as u64);
                    }
                    reply
                        .payload
                        .extend_from_slice(&output.generation.to_le_bytes());
                    reply.kind = FrameKind::SubscriptionApplied;
                }
                _ => {}
            }
            output.enqueue(Packet {
                kind: reply.kind,
                route,
                payload: reply.payload,
                trace_id: reply.trace_id,
            });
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
            trace_id: 0,
        }
    } else {
        Packet {
            kind: FrameKind::RequestReply,
            route,
            payload: lightning_transport::wire::ws_sbe::encode_error(reason),
            trace_id: 0,
        }
    }
}

async fn apply_funding(
    state: AppState,
    mut decisions: mpsc::Receiver<FundingSettledPayload>,
    locks: Arc<[UserLock]>,
    mark_partition: bool,
) {
    let mut applied = BTreeMap::<[u8; 16], i64>::new();
    while let Some(decision) = decisions.recv().await {
        let Some(symbol) = lightning_transport::wire::instruments::symbol_of(decision.instrument_id) else { continue };
        let boundary = decision.settled_at_ms;
        if applied.get(&symbol).is_some_and(|last| *last >= boundary) {
            continue;
        }
        settle(&state, &locks, decision, symbol, mark_partition).await;
        applied.insert(symbol, boundary);
    }
}

async fn settle(
    state: &AppState,
    locks: &[UserLock],
    decision: FundingSettledPayload,
    symbol: [u8; 16],
    mark_partition: bool,
) {
    use lightning_domain::risk::funding::{apply_delta_in_memory, compute_settlement};
    if mark_partition {
        let queue = state.persist_pub.as_ref().expect("OMS persistence queue");
        let marker = PersistFrame::funding_settled(decision);
        while queue.push(marker).is_err() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
    let positions = state
        .risk_engine
        .positions
        .iter()
        .filter(|position| position.key().1 == lightning_transport::wire::instruments::id_of(&symbol))
        .map(|position| (position.key().0, position.key().2, position.side, position.qty_lots));
    let settlement = compute_settlement(
        positions,
        decision.mark_price_ticks,
        decision.notional_scale,
        decision.rate_e9,
    );
    // The aggregate residual is posted by pg-writer once for the symbol.
    for (user_id, amount) in settlement.account_totals() {
        let lock = &user_state_lock(locks, user_id).state;
        loop {
            let reservation = {
                let _guard = lock.lock().unwrap_or_else(|poison| poison.into_inner());
                let Some(reservation) = state.risk_engine.adl_reservation(user_id) else {
                    apply_delta_in_memory(&state.risk_engine, user_id, amount);
                    crate::risk::account_push::push_stored(&state.user_tx, &state.risk_engine, user_id);
                    break;
                };
                reservation
            };
            if let Ok(true) = crate::risk::adl_reservation::abort(&state.db, user_id, reservation).await {
                let _guard = lock.lock().unwrap_or_else(|poison| poison.into_inner());
                state.risk_engine.release_adl_account(user_id, reservation);
            } else {
                // Keep the current user's settlement and the boundary pending.
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        if let Some(queue) = &state.persist_pub {
            crate::risk::risk_persist::refresh_liquidator(
                &state.risk_engine, queue, lock, user_id, None,
            ).await;
        }
    }
    state.funding_view.insert(
        lightning_transport::wire::persist_event::unpack_str(&symbol).to_owned(),
        (decision.next_settlement_at_ms, decision.rate_e9, 0),
    );
}

async fn run_worker(
    mut state: AppState,
    mut catalog: Option<crate::catalog::OrderWorker>,
    commands: Arc<ArrayQueue<Command>>,
    replies: Arc<ArrayQueue<QueuedReply>>,
    locks: Arc<[UserLock]>,
    mgmt: Arc<ArrayQueue<crate::mgmt::MgmtCommand>>,
    mgmt_results: Arc<ArrayQueue<crate::mgmt::MgmtResult>>,
) {
    let mut epochs = HashMap::new();
    let mut revisions = HashMap::new();
    let mut sessions = HashMap::<SessionKey, Session>::new();
    let mut idle = Idle::from_env("OMS_AERON_SPIN");
    if let Some(worker) = &catalog {
        state.catalog = crate::catalog::View::Local(worker.current().clone());
    }
    loop {
        if let Some(worker) = &mut catalog {
            if let Some(version) = worker.next_version() {
                // Drop this reference before the worker returns the old directory
                // to the SDK for reclamation on its background task.
                state.catalog = crate::catalog::View::Standalone;
                worker.poll_at(version);
                state.catalog = crate::catalog::View::Local(worker.current().clone());
            }
        }
        let packet = match commands.pop() {
            Some(Command::Wire(p)) => Some(p),
            Some(Command::Rest(job)) => { job(&state); continue; }
            Some(Command::Drain(tx)) => { admission::drain(tx); return; }
            None => None,
        };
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
            FrameKind::SessionOpen | FrameKind::SessionClose | FrameKind::SubscriptionSet => {
                let [mask] = packet.payload.as_slice() else {
                    continue;
                };
                if mask & !ALL_CHANNELS != 0 {
                    continue;
                }
                let id = route.gateway_id();
                let epoch = route.gateway_epoch();
                if epochs.insert(id, epoch).is_some_and(|old| old != epoch) {
                    sessions.retain(|k, _| k.0 != id);
                    revisions.retain(|&(gw, _), _| gw != id);
                }
                let last = revisions.entry((id, user)).or_insert(0);
                if route.request_id() < *last {
                    continue;
                }
                if packet.kind == FrameKind::SessionOpen {
                    sessions.entry(session_key).or_insert_with(|| {
                        crate::entry::rest::load_account_if_absent(&state, user);
                        let direct = WsReplySender::Oms {
                            target: ReplyTarget::Session(route),
                            queue: replies.clone(),
                        };
                        Session { user, direct }
                    });
                }
                if sessions.get(&session_key).is_some_and(|s| s.user != user) {
                    continue;
                }
                if packet.kind == FrameKind::SessionClose {
                    sessions.remove(&session_key);
                } else if !sessions.contains_key(&session_key) {
                    continue;
                }
                *last = route.request_id();
                enqueue_reply(&replies, packet);
            }
            FrameKind::OrderCommand => {
                let session = sessions
                    .get(&session_key)
                    .filter(|session| session.user == user);
                let mut trace_taken = false;
                let payload = match session {
                    Some(session) => {
                        crate::entry::ws::handle_oms_order_traced(
                            user,
                            &packet.payload,
                            &state,
                            &session.direct,
                            user_state_lock(&locks, user),
                            packet.trace_id,
                            &mut trace_taken,
                        )
                        .await
                    }
                    None => Some(lightning_transport::wire::ws_sbe::encode_error(
                        "OMS session unavailable",
                    )),
                };
                if let Some(payload) = payload {
                    enqueue_reply(
                        &replies,
                        Packet {
                            kind: FrameKind::RequestReply,
                            route,
                            trace_id: reply_trace(packet.trace_id, trace_taken, &payload, trace::order_timings()),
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
    fn only_admitted_single_orders_link_their_ack_and_origin() {
        use lightning_transport::wire::ws_sbe::{ORDER_SUBMITTED, ORDERS_PLACED};
        assert_eq!(reply_trace(42, true, &[ORDER_SUBMITTED], true), 42);
        assert_eq!(reply_trace(42, false, &[ORDER_SUBMITTED], true), 0);
        assert_eq!(reply_trace(42, false, &[ORDERS_PLACED], true), 0);
        assert_eq!(reply_trace(42, true, &[ORDER_SUBMITTED], false), 0);
        let origin = RequestRoute::new(1, 1, 9, 1, 5).unwrap();
        let second = RequestRoute::new(1, 1, 10, 1, 5).unwrap();
        assert_eq!(delivery_trace(&ReplyTarget::Session(origin), origin, 42), 42);
        assert_eq!(delivery_trace(&ReplyTarget::Session(origin), second, 42), 0);
    }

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

    #[tokio::test]
    async fn dual_margin_funding_posts_once_per_owner_even_on_redelivery() {
        use crate::risk::account_push::tests::{as_pushed, connect, pushed};
        use lightning_model::{MarginKind, Side};
        let instrument = lightning_transport::wire::instruments::ensure(
            &lightning_transport::wire::persist_event::pack_str("BTC_USDT"));
        let decision = FundingSettledPayload {
            instrument_id: instrument, rate_e9: 100_000_000, mark_price_ticks: 100,
            notional_scale: 1_000_000, settled_at_ms: 1, next_settlement_at_ms: 2,
        };
        for (uid, side, cash) in [(7, Side::Buy, 9_980), (8, Side::Sell, 10_000)] {
            let state = crate::entry::rest::test_state(uid);
            let engine = &state.risk_engine;
            engine.initialize_account(uid, 10_000);
            for (mode, direction) in [(MarginKind::Cross, Side::Buy), (MarginKind::Isolated, side)] {
                engine.check_and_reserve_margin(uid, 10).unwrap();
                engine.on_fill_for((uid, instrument, mode), direction, 100, 1, 10, 10, 1_000_000, 10, 50, 0);
            }
            let mut rx = connect(&state.user_tx, uid, 8);
            let (tx, decisions) = mpsc::channel(2);
            tx.send(decision).await.unwrap();
            tx.send(decision).await.unwrap();
            drop(tx);
            apply_funding(state.clone(), decisions, new_user_locks(), uid == 8).await;
            let after = engine.stored_account_view(uid).unwrap();
            assert_eq!(after.equity, cash);
            assert_eq!(pushed(&mut rx), vec![as_pushed(after)]);
        }
    }

    /// Each user a funding settlement touches gets one push of the account
    /// after the settlement.
    #[tokio::test]
    async fn funding_settlement_pushes_the_trading_account() {
        use crate::risk::account_push::tests::{as_pushed, connect, pushed};
        const SCALE: i64 = 1_000_000;
        let (uid, symbol) = (
            7,
            lightning_transport::wire::persist_event::pack_str("BTC_USDT"),
        );
        let state = crate::entry::rest::test_state(uid);
        let engine = &state.risk_engine;
        engine.initialize_account(uid, 1_000_000_000_000);
        engine
            .check_and_reserve_margin(uid, 50_000_000_000)
            .unwrap();
        engine.on_fill(
            uid,
            lightning_transport::wire::instruments::ensure(&symbol),
            lightning_model::Side::Buy,
            5_000_000,
            100_000,
            50_000_000_000,
            SCALE,
            10,
            50,
            0,
        );
        let version = engine.account_snapshot(uid).unwrap().version;
        let before = engine.stored_account_view(uid).unwrap();
        let mut rx = connect(&state.user_tx, uid, 8);

        let (decisions, decisions_rx) = mpsc::channel(1);
        decisions
            .send(FundingSettledPayload {
                instrument_id: lightning_transport::wire::instruments::ensure(&symbol),
                rate_e9: 1_000_000,
                mark_price_ticks: 5_000_000,
                notional_scale: SCALE,
                settled_at_ms: 1,
                next_settlement_at_ms: 2,
            })
            .await
            .unwrap();
        drop(decisions);
        apply_funding(state.clone(), decisions_rx, new_user_locks(), true).await;
        let marker = state.persist_pub.as_ref().unwrap().pop().unwrap();
        assert_eq!({ marker.as_funding_settled().unwrap().settled_at_ms }, 1);

        let after = engine.stored_account_view(uid).unwrap();
        assert!(after.equity < before.equity, "the long paid no funding");
        let refresh = state.persist_pub.as_ref().unwrap().pop().expect("missing funding refresh");
        let account = refresh.refresh_state().unwrap().as_risk_account_set().unwrap();
        assert_eq!((account.user_id, account.cash_atoms, account.version), (uid, after.equity, version));
        assert_eq!(pushed(&mut rx), vec![as_pushed(after)]);
    }

    #[tokio::test]
    #[ignore = "requires a disposable PostgreSQL database"]
    async fn funding_resumes_the_held_account_without_replaying_an_earlier_delta() {
        use lightning_domain::risk::AdlReservation;
        use lightning_transport::wire::persist_event::pack_str;
        use sqlx::postgres::PgPoolOptions;

        let pg = PgPoolOptions::new().after_connect(|conn, _| Box::pin(async move {
            sqlx::query("SET lock_timeout = '40ms'").execute(conn).await?;
            Ok(())
        })).connect(&std::env::var("ADL_OMS_TEST_DATABASE_URL").unwrap()).await.unwrap();
        lightning_infra::db::run_migrations(&pg).await.unwrap();
        let state = AppState { db: Arc::new(pg.clone()), ..crate::entry::rest::test_state(7) };
        let engine = &state.risk_engine;
        let symbol = pack_str("BTC_USDT");
        for user in [701, 703] {
            engine.initialize_account(user, 10_000);
            engine.on_fill(user, lightning_transport::wire::instruments::ensure(&symbol), lightning_model::Side::Buy, 100, 1, 10, 1_000_000, 10, 50, 0);
        }
        let mut users: Vec<_> = engine.positions.iter().map(|position| position.user_id).collect();
        users.sort_unstable();
        let [first, held] = users[..] else { panic!("two funding positions expected") };
        let reservation = AdlReservation { mode: lightning_model::MarginKind::Cross, instrument_id: lightning_transport::wire::instruments::ensure(&symbol), bankrupt_user_id: held, bankrupt_epoch: 1,
            ioc_order_id: 500, bankrupt: true };
        assert!(engine.try_reserve_adl_account(held, reservation));
        sqlx::query(
            "INSERT INTO adl_cases (bankrupt_mode,counterparty_mode,instrument_id,ioc_order_id,bankrupt_user_id,bankrupt_owner,
                bankrupt_epoch,bankrupt_side,bankrupt_version,counterparty_user_id,
                counterparty_owner,counterparty_epoch,counterparty_version,decision_epoch,qty_lots)
             VALUES (1,1,instrument_id_of('BTC_USDT'),500,$1,1,1,0,0,$2,1,1,0,1,1)",
        ).bind(held).bind(first).execute(&pg).await.unwrap();
        let mut locked = pg.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM adl_cases WHERE bankrupt_user_id=$1 AND ioc_order_id=500 FOR UPDATE")
            .bind(held).execute(&mut *locked).await.unwrap();

        let request = FundingSettledPayload { instrument_id: lightning_transport::wire::instruments::ensure(&symbol), rate_e9: 100_000_000, mark_price_ticks: 100,
            notional_scale: 1_000_000, settled_at_ms: 1, next_settlement_at_ms: 2 };
        let (decisions, channel) = mpsc::channel(2);
        decisions.send(request).await.unwrap();
        decisions.send(request).await.unwrap();
        drop(decisions);
        let worker = tokio::spawn(apply_funding(state.clone(), channel, new_user_locks(), false));
        let cash = |user| engine.accounts.get(&user).unwrap().cash();
        tokio::time::timeout(Duration::from_secs(1), async {
            while cash(first) == 10_000 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }).await.unwrap();
        tokio::time::sleep(Duration::from_millis(65)).await;
        assert_eq!((cash(first), cash(held)), (9_990, 10_000));
        assert!(state.funding_view.is_empty());
        assert_eq!(engine.adl_reservation(held), Some(reservation));
        // The DB already canceled by the time the retry runs. The next
        // response must converge on the same cancellation.
        sqlx::query("UPDATE adl_cases SET status='aborted' WHERE bankrupt_user_id=$1 AND ioc_order_id=500")
            .bind(held).execute(&mut *locked).await.unwrap();
        locked.commit().await.unwrap();
        tokio::time::timeout(Duration::from_secs(1), worker).await.unwrap().unwrap();
        assert_eq!((cash(first), cash(held)), (9_990, 9_990));
        assert!(!engine.adl_account_reserved(held));
        assert_eq!(state.funding_view.get("BTC_USDT").unwrap().0, 2);

        sqlx::query("DELETE FROM adl_cases WHERE bankrupt_user_id=$1 AND ioc_order_id=500")
            .bind(held).execute(&pg).await.unwrap();
    }
}

#[cfg(test)]
mod recipient_tests {
    use super::*;
    #[test]
    fn one_copy_per_gateway_rejects_stale_rev_and_supports_sparse_ids() {
        let mut users = Recipients::default();
        let route = |id, rev| RequestRoute::new(id, 42, rev, rev, 10001).unwrap();
        users.set(route(1, 1), ORDERS);
        users.set(route(1, 2), ORDERS | TRADES);
        users.set(route(500, 3), ORDERS);
        assert_eq!(users.targets(10001, ORDERS).count(), 2);
        assert_eq!(users.targets(10001, TRADES).count(), 1);
        users.set(route(1, 4), 0);
        users.set(route(1, 2), ORDERS);
        assert_eq!(
            users.targets(10001, ORDERS).collect::<Vec<_>>(),
            [route(500, 3)]
        );
        assert_eq!(users.targets(10002, ORDERS).count(), 0);
    }
}
