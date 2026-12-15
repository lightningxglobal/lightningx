//! Per-order latency checkpoints for the gateway → OMS → engine → OMS → gateway path.
//!
//! The hot path does three things only: read the clock, write a 24-byte record into
//! the calling thread's own lock-free ring, and return. A separate drain thread
//! empties every ring and publishes beacon checkpoint messages over Aeron IPC.
//! A full ring drops the record and counts it; nothing here blocks or allocates
//! once a thread has made its first record.
//!
//! The trace id is minted by the gateway (`mint_trace_id`), travels in the frames,
//! and is the beacon tracing id (decimal ASCII). 0 means untraced.

use crate::tracer::{
    DESK_INSTANCE_ID, ENGINE_INSTANCE_ID, MSG_TYPE_SCENARIO, PLACE_HOLDER, now_ns, publish_group,
    serialize_checkpoint, wait_for_pub,
};
use aeron_wrapper::{AeronClient, Pub, Publisher};
use rtrb::{Consumer, Producer, RingBuffer};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

pub const GATEWAY_INSTANCE_ID: i32 = 2003;

// site 10 = gateway, 8 = OMS, 9 = engine; milestone id = (site << 16) | action.
pub const MS_GW_WS_RECV: i32 = (10 << 16) | 1;
pub const MS_GW_CMD_POPPED: i32 = (10 << 16) | 2;
pub const MS_GW_OMS_SENT: i32 = (10 << 16) | 3;
pub const MS_OMS_CMD_RECV: i32 = (8 << 16) | 40;
pub const MS_OMS_ENGINE_SENT: i32 = (8 << 16) | 41;
pub const MS_ENG_ORDER_RECV: i32 = (9 << 16) | 29;
pub const MS_ENG_MATCHED: i32 = (9 << 16) | 30;
pub const MS_ENG_UPDATE_SENT: i32 = (9 << 16) | 31;
pub const MS_OMS_UPDATE_RECV: i32 = (8 << 16) | 42;
pub const MS_OMS_REPLY_SENT: i32 = (8 << 16) | 43;
pub const MS_GW_REPLY_RECV: i32 = (10 << 16) | 11;
pub const MS_GW_REPLY_QUEUED: i32 = (10 << 16) | 12;
pub const MS_GW_WS_WRITTEN: i32 = (10 << 16) | 13;

pub const MS_OMS_ACK_SENT: i32 = (8 << 16) | 44;
pub const MS_GW_ACK_RECV: i32 = (10 << 16) | 14;
pub const MS_GW_ACK_WRITTEN: i32 = (10 << 16) | 15;
pub const MS_ENG_FIRST_SENT: i32 = (9 << 16) | 32;

const EXTRA: [(i32, &str, &str); 4] = [
    (MS_OMS_ACK_SENT, "ExchangeOms", "OnAckSent"),
    (MS_GW_ACK_RECV, "ExchangeGateway", "OnAckRecv"),
    (MS_GW_ACK_WRITTEN, "ExchangeGateway", "OnAckWritten"),
    (MS_ENG_FIRST_SENT, "ExchangeEngine", "OnFirstUpdateSent"),
];

// ACK and matching run concurrently. Neither is the other's start time.
const TIMING_GAPS: &[(i32, i32)] = &[
    (MS_GW_WS_RECV, MS_GW_ACK_WRITTEN),
    (MS_GW_WS_RECV, MS_GW_WS_WRITTEN),
    (MS_GW_WS_RECV, MS_GW_OMS_SENT),
    (MS_OMS_CMD_RECV, MS_OMS_ACK_SENT),
    (MS_OMS_CMD_RECV, MS_OMS_ENGINE_SENT),
    (MS_GW_ACK_RECV, MS_GW_ACK_WRITTEN),
    (MS_ENG_ORDER_RECV, MS_ENG_FIRST_SENT),
    (MS_ENG_ORDER_RECV, MS_ENG_UPDATE_SENT),
    (MS_OMS_UPDATE_RECV, MS_OMS_REPLY_SENT),
    (MS_GW_REPLY_RECV, MS_GW_WS_WRITTEN),
    (MS_GW_OMS_SENT, MS_OMS_CMD_RECV),
    (MS_OMS_ENGINE_SENT, MS_ENG_ORDER_RECV),
    (MS_ENG_UPDATE_SENT, MS_OMS_UPDATE_RECV),
    (MS_OMS_REPLY_SENT, MS_GW_REPLY_RECV),
    (MS_OMS_ACK_SENT, MS_GW_ACK_RECV),
    (MS_ENG_ORDER_RECV, MS_ENG_MATCHED),
    (MS_GW_WS_RECV, MS_GW_CMD_POPPED),
    (MS_GW_REPLY_QUEUED, MS_GW_WS_WRITTEN),
];

static ORDER_TIMINGS: AtomicBool = AtomicBool::new(false);

pub fn order_timings() -> bool {
    ORDER_TIMINGS.load(Ordering::Relaxed)
}

/// The 13 checkpoints in path order; every neighbouring pair is a segment and the
/// first-to-last pair is the end-to-end segment.
pub const PATH: [(i32, &str, &str); 13] = [
    (MS_GW_WS_RECV, "ExchangeGateway", "OnWsRecv"),
    (MS_GW_CMD_POPPED, "ExchangeGateway", "OnCmdPopped"),
    (MS_GW_OMS_SENT, "ExchangeGateway", "OnOmsSent"),
    (MS_OMS_CMD_RECV, "ExchangeOms", "OnCmdRecv"),
    (MS_OMS_ENGINE_SENT, "ExchangeOms", "OnEngineSent"),
    (MS_ENG_ORDER_RECV, "ExchangeEngine", "OnOrderRecv"),
    (MS_ENG_MATCHED, "ExchangeEngine", "OnMatched"),
    (MS_ENG_UPDATE_SENT, "ExchangeEngine", "OnUpdateSent"),
    (MS_OMS_UPDATE_RECV, "ExchangeOms", "OnUpdateRecv"),
    (MS_OMS_REPLY_SENT, "ExchangeOms", "OnReplySent"),
    (MS_GW_REPLY_RECV, "ExchangeGateway", "OnReplyRecv"),
    (MS_GW_REPLY_QUEUED, "ExchangeGateway", "OnReplyQueued"),
    (MS_GW_WS_WRITTEN, "ExchangeGateway", "OnWsWritten"),
];

/// Gateway ids live in the low 6 bits of a trace id, so up to 64 gateways.
const GATEWAY_BITS: u32 = 6;

/// Mint a trace id: wall-clock nanoseconds with the low 6 bits replaced by the
/// gateway id, strictly increasing per `last` (one counter per gateway thread
/// group). Positive, so its decimal form is a valid beacon tracing id.
pub fn mint_trace_id(last: &AtomicU64, gateway_id: u16) -> i64 {
    debug_assert!(u32::from(gateway_id) < (1 << GATEWAY_BITS));
    let tag = u64::from(gateway_id) & ((1 << GATEWAY_BITS) - 1);
    let now = (now_ns() as u64 & !((1 << GATEWAY_BITS) - 1)) | tag;
    let mut prev = last.load(Ordering::Relaxed);
    loop {
        let next = if now > prev { now } else { prev + (1 << GATEWAY_BITS) };
        match last.compare_exchange_weak(prev, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next as i64,
            Err(seen) => prev = seen,
        }
    }
}

/// Share of orders that get traced, in percent (`TRACE_SAMPLE_PERCENT`, default 10, capped at 100).
pub fn sample_percent() -> u64 {
    static PERCENT: OnceLock<u64> = OnceLock::new();
    *PERCENT.get_or_init(|| {
        std::env::var("TRACE_SAMPLE_PERCENT").ok().and_then(|v| v.parse().ok()).unwrap_or(10).min(100)
    })
}

/// Whether the order counted by `counter` is traced: the first `percent` of every 100 orders.
pub fn sampled(counter: &AtomicU64, percent: u64) -> bool {
    counter.fetch_add(1, Ordering::Relaxed) % 100 < percent
}

#[derive(Clone, Copy)]
pub(crate) struct Record {
    milestone: i32,
    trace_id: i64,
    ts_ns: i64,
}

/// One command can produce several internal fills before its status.
/// Assign the two endpoints once, even when the publications are retried.
pub struct UpdateTrace {
    id: i64,
    first: bool,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct UpdateStamp {
    id: i64,
    first: bool,
    status: bool,
}

impl UpdateTrace {
    pub fn new(id: i64) -> Self {
        Self { id, first: true }
    }

    pub(crate) fn take(&mut self, msg: &crate::OrderUpdateMsg) -> UpdateStamp {
        if self.id == 0 { return UpdateStamp::default(); }
        let status = msg.kind() != Some(lightning_model::OrderUpdateKind::TakerExecution);
        let stamp = UpdateStamp { id: self.id, first: self.first, status };
        self.first = false;
        if status { self.id = 0; }
        stamp
    }
}

impl UpdateStamp {
    #[inline]
    pub(crate) fn committed(&self) {
        if self.id == 0 || !(self.first || self.status) { return; }
        let at = timestamp();
        if self.first { record_at(MS_ENG_FIRST_SENT, self.id, at); }
        if self.status { record_at(MS_ENG_UPDATE_SENT, self.id, at); }
    }
}

/// Rings of every recording thread plus the drop counter.
pub(crate) struct TraceHub {
    capacity: usize,
    consumers: Mutex<Vec<Consumer<Record>>>,
    dropped: AtomicU64,
}

impl TraceHub {
    pub fn new(capacity: usize) -> Self {
        Self { capacity, consumers: Mutex::new(Vec::new()), dropped: AtomicU64::new(0) }
    }

    /// Cold path: one ring per recording thread.
    pub fn register(&self) -> Producer<Record> {
        let (producer, consumer) = RingBuffer::new(self.capacity);
        self.consumers.lock().unwrap().push(consumer);
        producer
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Empty every ring into `sink`; returns how many records were taken.
    fn drain(&self, mut sink: impl FnMut(Record)) -> usize {
        let mut taken = 0;
        for consumer in self.consumers.lock().unwrap().iter_mut() {
            while let Ok(record) = consumer.pop() {
                sink(record);
                taken += 1;
            }
        }
        taken
    }

    #[inline]
    fn push(&self, producer: &mut Producer<Record>, record: Record) {
        if producer.push(record).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Checkpoints the beacon channel refused (back pressure); they are lost.
static PUBLISH_REFUSED: AtomicU64 = AtomicU64::new(0);

pub fn publish_refused() -> u64 {
    PUBLISH_REFUSED.load(Ordering::Relaxed)
}

static ENABLED: AtomicBool = AtomicBool::new(false);
static HUB: OnceLock<TraceHub> = OnceLock::new();
const RING_RECORDS: usize = 1 << 16;

thread_local! {
    static RING: RefCell<Option<Producer<Record>>> = const { RefCell::new(None) };
}

/// Record a checkpoint for `trace_id` on the calling thread's ring.
#[inline]
pub fn record(milestone: i32, trace_id: i64) {
    if trace_id == 0 || !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    record_at(milestone, trace_id, now_ns());
}

/// Preserve receive/write time when the correlation id is resolved later.
#[inline]
pub fn timestamp() -> i64 {
    if enabled() { now_ns() } else { 0 }
}

#[inline]
pub fn record_at(milestone: i32, trace_id: i64, ts_ns: i64) {
    if trace_id == 0 || ts_ns == 0 { return; }
    let Some(hub) = HUB.get() else { return };
    let _ = RING.try_with(|ring| {
        let mut ring = ring.borrow_mut();
        let producer = ring.get_or_insert_with(|| hub.register());
        hub.push(producer, Record { milestone, trace_id, ts_ns });
    });
}

#[inline]
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub fn dropped_records() -> u64 {
    HUB.get().map_or(0, TraceHub::dropped)
}

/// Start tracing when `TRACER_ENABLED=1`. Returns whether it is on. Never fails the
/// process: when beacon is not reachable the checkpoints are simply not published.
pub fn init(aeron_dir: &str, channel: &str, stream_id: i32, instance_id: i32) -> bool {
    if std::env::var("TRACER_ENABLED").as_deref() != Ok("1") {
        return false;
    }
    let hub = HUB.get_or_init(|| TraceHub::new(RING_RECORDS));
    let (aeron_dir, channel) = (aeron_dir.to_string(), channel.to_string());
    let spawned = std::thread::Builder::new().name("trace-drain".into()).spawn(move || {
        let Ok(client) = AeronClient::new(&aeron_dir) else {
            tracing::warn!("trace: Aeron init failed, checkpoints disabled");
            return;
        };
        let Some(publisher) = wait_for_pub(&client, &channel, stream_id) else {
            tracing::warn!("trace: beacon publication not connected, checkpoints disabled");
            return;
        };
        ORDER_TIMINGS.store(std::env::var("TRACE_ORDER_TIMINGS").as_deref() == Ok("1"), Ordering::Relaxed);
        publish_path(&publisher, instance_id);
        publish_group(&publisher, instance_id);
        ENABLED.store(true, Ordering::Relaxed);
        drain_loop(hub, &client, &publisher, instance_id);
    });
    spawned.is_ok()
}

fn drain_loop(hub: &TraceHub, client: &AeronClient, publisher: &Publisher, instance_id: i32) {
    let mut buf = [0u8; 600];
    let mut idle_us = 0u64;
    loop {
        let taken = hub.drain(|record| {
            let n = serialize_checkpoint(
                &mut buf, instance_id, record.milestone, record.trace_id as u64, record.ts_ns, &[0; 16],
            );
            if let Ok(mut claim) = publisher.try_claim(n) {
                claim.as_mut_slice().copy_from_slice(&buf[..n]);
                let _ = claim.commit();
            } else {
                PUBLISH_REFUSED.fetch_add(1, Ordering::Relaxed);
            }
        });
        client.do_work();
        if taken > 0 {
            idle_us = 0;
        } else {
            idle_us = (idle_us * 2 + 50).min(2_000);
            std::thread::sleep(std::time::Duration::from_micros(idle_us));
        }
    }
}

/// Scenario definition: all 13 checkpoints, the 12 neighbouring segments and the
/// end-to-end segment. Every process publishes the same definition.
pub fn encode_path(instance_id: i32, buf: &mut [u8; 1024]) -> usize {
    encode_scenario(instance_id, buf, false)
}

fn encode_scenario(instance_id: i32, buf: &mut [u8; 1024], timings: bool) -> usize {
    let mut p = 0usize;
    buf[p..p + 4].copy_from_slice(&MSG_TYPE_SCENARIO.to_le_bytes());
    p += 4;
    buf[p] = PLACE_HOLDER;
    p += 1;
    buf[p..p + 4].copy_from_slice(&instance_id.to_le_bytes());
    p += 4 + 8;
    buf[p..p + 8].copy_from_slice(&now_ns().to_le_bytes());
    p += 8;
    buf[p..p + 2].copy_from_slice(&0i16.to_le_bytes());
    p += 2;
    let name: &[u8] = if timings { b"ExchangeOrderTimings" } else { b"ExchangeOrderPath" };
    buf[p] = name.len() as u8;
    p += 1;
    buf[p..p + name.len()].copy_from_slice(name);
    p += name.len();
    let extra = if timings { EXTRA.as_slice() } else { &[] };
    buf[p] = (PATH.len() + extra.len()) as u8;
    p += 1;
    for (id, site, action) in PATH.into_iter().chain(extra.iter().copied()) {
        buf[p..p + 2].copy_from_slice(&((id >> 16) as i16).to_le_bytes());
        p += 2;
        buf[p] = site.len() as u8;
        p += 1;
        buf[p..p + site.len()].copy_from_slice(site.as_bytes());
        p += site.len();
        buf[p..p + 2].copy_from_slice(&((id & 0xffff) as i16).to_le_bytes());
        p += 2;
        buf[p] = action.len() as u8;
        p += 1;
        buf[p..p + action.len()].copy_from_slice(action.as_bytes());
        p += action.len();
    }
    buf[p] = if timings { TIMING_GAPS.len() } else { PATH.len() } as u8;
    p += 1;
    let pairs = PATH.windows(2).map(|w| (w[0].0, w[1].0)).chain([(PATH[0].0, PATH[12].0)]);
    let mut add_gap = |(from, to): (i32, i32)| {
        buf[p..p + 4].copy_from_slice(&from.to_le_bytes());
        p += 4;
        buf[p..p + 4].copy_from_slice(&to.to_le_bytes());
        p += 4;
    };
    if timings { TIMING_GAPS.iter().copied().for_each(&mut add_gap); } else { pairs.for_each(&mut add_gap); }
    p
}

fn publish_path(publisher: &Publisher, instance_id: i32) {
    let mut buf = [0u8; 1024];
    let n = encode_scenario(instance_id, &mut buf, order_timings());
    let _ = publisher.claim_and_write(n, |claim| claim.copy_from_slice(&buf[..n]));
}

/// `init` with the standard beacon channel and the role's instance id
/// (`TRACER_INSTANCE_ID` overrides it, e.g. for a second gateway).
pub fn start(role: Role) -> bool {
    use crate::aeron::aeron_channels::{METRICS_CHANNEL, METRICS_STREAM, aeron_dir};
    let instance = std::env::var("TRACER_INSTANCE_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| default_instance_id(role));
    init(&aeron_dir(), METRICS_CHANNEL, METRICS_STREAM, instance)
}

pub fn default_instance_id(role: Role) -> i32 {
    match role {
        Role::Gateway => GATEWAY_INSTANCE_ID,
        Role::Oms => DESK_INSTANCE_ID,
        Role::Engine => ENGINE_INSTANCE_ID,
    }
}

#[derive(Clone, Copy)]
pub enum Role {
    Gateway,
    Oms,
    Engine,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minted_ids_are_positive_unique_and_tagged_with_the_gateway() {
        let last = AtomicU64::new(0);
        let mut previous = 0i64;
        for _ in 0..10_000 {
            let id = mint_trace_id(&last, 5);
            assert!(id > previous, "{id} must exceed {previous}");
            assert_eq!(id & 63, 5);
            previous = id;
        }
        // Two gateways never mint the same id, even in the same nanosecond.
        let (a, b) = (AtomicU64::new(0), AtomicU64::new(0));
        assert_ne!(mint_trace_id(&a, 6), mint_trace_id(&b, 5));
        // Close to the wall clock: within a second.
        let skew = (mint_trace_id(&AtomicU64::new(0), 1) - now_ns()).abs();
        assert!(skew < 1_000_000_000, "{skew}");
    }

    #[test]
    fn each_thread_records_into_its_own_ring_and_a_full_ring_counts_drops() {
        let hub = std::sync::Arc::new(TraceHub::new(4));
        let spawn = |base: i64, n: i64| {
            let hub = hub.clone();
            std::thread::spawn(move || {
                let mut producer = hub.register();
                for i in 0..n {
                    hub.push(&mut producer, Record { milestone: 1, trace_id: base + i, ts_ns: i });
                }
            })
        };
        for t in [spawn(100, 3), spawn(200, 6)] {
            t.join().unwrap();
        }
        let mut got = Vec::new();
        assert_eq!(hub.drain(|r| got.push(r.trace_id)), 7);
        got.sort();
        assert_eq!(got, vec![100, 101, 102, 200, 201, 202, 203]);
        assert_eq!(hub.dropped(), 2);
        assert_eq!(hub.drain(|_| {}), 0);
    }

    #[test]
    fn recording_is_a_no_op_while_disabled_or_untraced() {
        record(MS_GW_WS_RECV, 123);
        record(MS_GW_WS_RECV, 0);
        assert!(!enabled());
        assert_eq!(dropped_records(), 0);
    }

    #[test]
    fn delayed_first_fill_keeps_its_marker_until_delivery() {
        use crate::OrderUpdateMsg;
        let mut trace = UpdateTrace::new(7);
        let fill = OrderUpdateMsg::taker_execution(10, 20, 4, 100.0, 1.0, 1, 1);
        let ack = OrderUpdateMsg::accepted(10, 10, 4, 1);
        let pending = [trace.take(&fill), trace.take(&fill), trace.take(&ack)];
        assert_eq!(pending.map(|s| (s.id, s.first, s.status)), [
            (7, true, false), (7, false, false), (7, false, true),
        ]);
        assert_eq!(trace.take(&ack).id, 0);
        let only = UpdateTrace::new(8).take(&ack);
        assert!(only.first && only.status);
    }

    #[test]
    fn timings_keep_ack_and_update_independent() {
        let mut buf = [0; 1024];
        let n = encode_scenario(2003, &mut buf, true);
        let start = n - TIMING_GAPS.len() * 8;
        assert_eq!(buf[start - 1] as usize, TIMING_GAPS.len());
        let pairs: Vec<_> = buf[start..n].chunks_exact(8).map(|p| (
            i32::from_le_bytes(p[..4].try_into().unwrap()),
            i32::from_le_bytes(p[4..].try_into().unwrap()),
        )).collect();
        for gap in [
            (MS_GW_WS_RECV, MS_GW_ACK_WRITTEN),
            (MS_GW_WS_RECV, MS_GW_WS_WRITTEN),
            (MS_OMS_CMD_RECV, MS_OMS_ACK_SENT),
            (MS_OMS_CMD_RECV, MS_OMS_ENGINE_SENT),
            (MS_ENG_ORDER_RECV, MS_ENG_FIRST_SENT),
            (MS_OMS_UPDATE_RECV, MS_OMS_REPLY_SENT),
            (MS_GW_REPLY_RECV, MS_GW_WS_WRITTEN),
            (MS_GW_ACK_RECV, MS_GW_ACK_WRITTEN),
            (MS_GW_WS_RECV, MS_GW_OMS_SENT),
        ] {
            assert!(pairs.contains(&gap));
        }
        assert!(!pairs.contains(&(MS_OMS_ACK_SENT, MS_OMS_ENGINE_SENT)));
    }

    #[test]
    fn scenario_lists_thirteen_checkpoints_twelve_segments_and_the_total() {
        let mut buf = [0u8; 1024];
        let n = encode_path(2003, &mut buf);
        assert!(n < buf.len());
        let name_end = 4 + 1 + 4 + 8 + 8 + 2 + 1 + b"ExchangeOrderPath".len();
        assert_eq!(buf[name_end], 13);
        // The last 13 pairs are the segments; the final one is first -> last.
        let total_at = n - 8;
        assert_eq!(i32::from_le_bytes(buf[total_at..total_at + 4].try_into().unwrap()), MS_GW_WS_RECV);
        assert_eq!(i32::from_le_bytes(buf[total_at + 4..n].try_into().unwrap()), MS_GW_WS_WRITTEN);
        assert_eq!(buf[n - 8 * 13 - 1], 13);
        let first = n - 8 * 13;
        assert_eq!(i32::from_le_bytes(buf[first..first + 4].try_into().unwrap()), MS_GW_WS_RECV);
        assert_eq!(i32::from_le_bytes(buf[first + 4..first + 8].try_into().unwrap()), MS_GW_CMD_POPPED);
    }
}

#[cfg(test)]
mod cost {
    use super::*;

    /// Prints the hot-path cost of one checkpoint (clock + ring write). Run with
    /// `cargo test -p lightning-transport --release trace::cost -- --ignored --nocapture`.
    #[test]
    fn sampling_takes_the_first_percent_of_each_hundred() {
        let counter = AtomicU64::new(0);
        let hits = (0..1000).filter(|_| sampled(&counter, 10)).count();
        assert_eq!(hits, 100);
        let counter = AtomicU64::new(0);
        assert_eq!((0..300).filter(|_| sampled(&counter, 100)).count(), 300);
        assert_eq!((0..300).filter(|_| sampled(&counter, 0)).count(), 0);
    }

    #[test]
    #[ignore = "measurement, not a check"]
    fn one_checkpoint_costs() {
        let hub = TraceHub::new(1 << 16);
        let mut producer = hub.register();
        let n = 4_000_000u64;
        let mut sink = 0usize;
        let start = std::time::Instant::now();
        for i in 0..n {
            hub.push(&mut producer, Record { milestone: 1, trace_id: i as i64 + 1, ts_ns: now_ns() });
            if i % 60_000 == 59_999 {
                sink += hub.drain(|_| {});
            }
        }
        sink += hub.drain(|_| {});
        let per = start.elapsed().as_nanos() as f64 / n as f64;
        println!("checkpoint: {per:.1} ns each (drained {sink}, dropped {})", hub.dropped());
    }
}
