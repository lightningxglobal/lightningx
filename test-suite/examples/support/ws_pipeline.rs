use anyhow::{Context, ensure};
use fastwebsockets::{Frame, OpCode, Payload};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use lightning_model::{OrderStatus, Side, TimeInForce};
use lightning_transport::wire::ws_sbe as wire;
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::io::{AsyncReadExt, Chain};
use tokio::net::{
    TcpStream,
    tcp::{OwnedReadHalf, OwnedWriteHalf},
};
use tokio::sync::mpsc;

type Reader = fastwebsockets::WebSocketRead<Chain<std::io::Cursor<Bytes>, OwnedReadHalf>>;
type Writer = fastwebsockets::WebSocketWrite<OwnedWriteHalf>;

#[derive(Clone, Default)]
struct Reply {
    order_id: Option<u64>,
    ack: Option<u64>,
    open: Option<u64>,
    rejected: Option<u64>,
}

impl Reply {
    fn done(&self) -> bool {
        self.rejected.is_some() || (self.ack.is_some() && self.open.is_some())
    }
}

struct Slot {
    send_ns: AtomicU64,
    due_ns: AtomicU64,
}

struct Received {
    replies: Vec<Reply>,
    orphan_open: usize,
    error: Option<String>,
}

fn now_ns(origin: Instant) -> u64 {
    origin.elapsed().as_nanos() as u64
}

/// `WS_PROBE_CROSS=1`: odd lanes sell and even lanes buy at one price, so
/// orders trade against each other instead of all resting.
fn crossing() -> bool {
    std::env::var_os("WS_PROBE_CROSS").is_some()
}

async fn receive(
    mut reader: Reader,
    lane: usize,
    total: usize,
    origin: Instant,
    deadline: tokio::time::Instant,
) -> Received {
    let crossing = crossing();
    let mut replies = vec![Reply::default(); total];
    let mut by_order_id = HashMap::with_capacity(total);
    let mut before_ack = HashMap::new();
    let result = tokio::time::timeout_at(deadline, async {
        let mut finished = 0;
        let mut next_decision = 0;
        // This probe sends no subscriptions. Control frames never determine
        // whether a new-order deadline can be dispatched.
        let mut ignore_control = |_| async { Ok::<(), std::io::Error>(()) };
        while finished < total {
            let frame = reader.read_frame(&mut ignore_control).await?;
            let received = now_ns(origin);
            if frame.opcode == OpCode::Close {
                anyhow::bail!("lane {lane} closed before all replies");
            }
            if frame.opcode != OpCode::Binary {
                continue;
            }
            let bytes = &frame.payload;
            let (index, order_id, ack, open, reject) = match wire::decode_msg_type(bytes) {
                Some(wire::ORDER_SUBMITTED) => {
                    let (id, _, _) = wire::decode_order_submitted(bytes).context("invalid ACK")?;
                    // Inline ACKs follow request order on this socket. The
                    // current server echoes its own ID in both ACK ID fields.
                    let index = next_decision;
                    next_decision += 1;
                    ensure!(next_decision <= total, "unexpected ACK count");
                    ensure!(
                        by_order_id.insert(id, index).is_none(),
                        "duplicate ACK for order {id}"
                    );
                    (
                        index,
                        Some(id),
                        Some(received),
                        before_ack.remove(&id),
                        None,
                    )
                }
                Some(wire::ORDER_UPDATE) => {
                    let update = wire::decode_order_update(bytes).context("invalid update")?;
                    let id = update.order_id;
                    // A crossing taker fills without ever being OPEN.
                    if update.status != OrderStatus::Open && !crossing {
                        continue;
                    }
                    let Some(&index) = by_order_id.get(&id) else {
                        before_ack.entry(id).or_insert(received);
                        continue;
                    };
                    (index, None, None, Some(received), None)
                }
                Some(wire::ORDER_REJECTED) => {
                    let (reason, _) =
                        wire::decode_order_rejected(bytes).context("invalid rejection")?;
                    if next_decision == 0 || replies.iter().all(|reply| reply.rejected.is_none()) {
                        eprintln!("lane {lane} rejected: {}", reason.name());
                    }
                    let index = next_decision;
                    next_decision += 1;
                    ensure!(next_decision <= total, "unexpected rejection count");
                    (index, None, None, None, Some(received))
                }
                Some(wire::ERROR_MSG) => {
                    let message = bytes
                        .get(1)
                        .and_then(|&length| bytes.get(2..2 + usize::from(length)))
                        .map(String::from_utf8_lossy);
                    anyhow::bail!("lane {lane} received an unpaired WS error: {message:?}");
                }
                _ => continue,
            };
            let reply = &mut replies[index];
            let was_done = reply.done();
            reply.order_id = reply.order_id.or(order_id);
            reply.ack = reply.ack.or(ack);
            reply.open = reply.open.or(open);
            reply.rejected = reply.rejected.or(reject);
            finished += usize::from(!was_done && reply.done());
        }
        Ok::<_, anyhow::Error>(())
    })
    .await;
    let error = match result {
        Ok(Ok(())) => None,
        Ok(Err(error)) => Some(error.to_string()),
        Err(_) => Some("reply deadline exceeded".into()),
    };
    Received {
        replies,
        orphan_open: before_ack.len(),
        error,
    }
}

async fn send(
    mut writer: Writer,
    mut due: mpsc::UnboundedReceiver<u64>,
    slots: Arc<Vec<Slot>>,
    lane: usize,
    origin: Instant,
) -> anyhow::Result<(usize, Writer)> {
    let mut written = 0;
    let side = if crossing() && lane % 2 == 1 {
        Side::Sell
    } else {
        Side::Buy
    }
    .code();
    while let Some(due_ns) = due.recv().await {
        let coid = (lane as u64) << 48 | (written as u64 + 1);
        let order = wire::encode_client_place_order(
            coid,
            "BTC_USDT",
            side,
            TimeInForce::GTC.code(),
            10_000,
            100_000, lightning_model::MarginKind::Cross, false);
        let frame = Frame::binary(Payload::Owned(order.to_vec()));
        slots[written].due_ns.store(due_ns, Ordering::Relaxed);
        slots[written]
            .send_ns
            .store(now_ns(origin), Ordering::Release);
        writer.write_frame(frame).await?;
        written += 1;
    }
    Ok((written, writer))
}

pub async fn run(
    ports: Vec<u16>,
    tokens: Vec<String>,
    workers: usize,
    warmup: usize,
    measured: usize,
    interval_us: u64,
) -> anyhow::Result<()> {
    let connections = tokens.len();
    let interval_ns = interval_us
        .checked_mul(1000)
        .context("send interval too large")?;
    let count =
        |total: usize, lane: usize| total / connections + usize::from(lane < total % connections);
    let mut sockets = Vec::with_capacity(connections);
    for (port, token) in ports.into_iter().zip(tokens) {
        sockets.push(super::connect(port, token).await?);
    }
    let origin = Instant::now();
    let lead_ns = 100_000_000;
    let offset = move |events: usize| interval_ns * events as u64 / connections as u64;
    let deadline = tokio::time::Instant::from_std(
        origin + Duration::from_nanos(lead_ns + offset(warmup + measured)) + Duration::from_secs(8),
    );
    let mut triggers = Vec::with_capacity(connections);
    let mut lanes = Vec::with_capacity(connections);
    for (lane, socket) in sockets.into_iter().enumerate() {
        let warm = count(warmup, lane);
        let total = warm + count(measured, lane);
        let slots: Arc<Vec<Slot>> = Arc::new(
            (0..total)
                .map(|_| Slot {
                    send_ns: AtomicU64::new(0),
                    due_ns: AtomicU64::new(0),
                })
                .collect(),
        );
        let (reader, writer) = socket.split(|stream| {
            let parts = stream
                .into_inner()
                .downcast::<TokioIo<TcpStream>>()
                .expect("pressure test always upgrades a plain TCP socket");
            let (read, write) = parts.io.into_inner().into_split();
            (std::io::Cursor::new(parts.read_buf).chain(read), write)
        });
        let (trigger, due) = mpsc::unbounded_channel();
        triggers.push(trigger);
        lanes.push((
            warm,
            slots.clone(),
            tokio::spawn(send(writer, due, slots, lane, origin)),
            tokio::spawn(receive(reader, lane, total, origin, deadline)),
        ));
    }
    let schedules: Vec<_> = lanes.iter().map(|(_, slots, _, _)| slots.clone()).collect();
    let pacer = std::thread::Builder::new()
        .name("ws-w0-pacer".into())
        .spawn(move || {
            // Stagger socket starts and pace each lane from its actual write start.
            // There is at most one dispatched, not-yet-started write per lane.
            let mut events: BinaryHeap<_> = (0..connections)
                .map(|lane| Reverse((lead_ns + offset(lane), lane, 0)))
                .collect();
            while let Some(Reverse((check_at, lane, index))) = events.pop() {
                while now_ns(origin) < check_at {
                    std::hint::spin_loop();
                }
                let ready_at = if index == 0 {
                    check_at
                } else {
                    let prev = schedules[lane][index - 1].send_ns.load(Ordering::Acquire);
                    if prev == 0 {
                        if triggers[lane].is_closed() {
                            continue;
                        }
                        events.push(Reverse((now_ns(origin) + 1_000, lane, index)));
                        continue;
                    }
                    prev + interval_ns
                };
                if now_ns(origin) < ready_at {
                    events.push(Reverse((ready_at, lane, index)));
                    continue;
                }
                if triggers[lane].send(ready_at).is_ok() && index + 1 < schedules[lane].len() {
                    events.push(Reverse((ready_at + interval_ns, lane, index + 1)));
                }
            }
        })?;

    let mut ack_ns = Vec::with_capacity(measured);
    let mut open_ns = Vec::with_capacity(measured);
    let mut lag_ns = Vec::with_capacity(measured);
    let mut actual_interval_ns = Vec::with_capacity(measured);
    let mut timeline = Vec::with_capacity(measured * 2);
    let (
        mut sent,
        mut warm_sent,
        mut warm_complete,
        mut paired,
        mut rejected,
        mut orphan,
        mut lane_errors,
    ) = (0, 0, 0, 0, 0, 0, 0);
    let mut pairs = Vec::with_capacity(warmup + measured);
    let mut bad_timestamps = 0;
    let (mut first_send, mut last_send) = (u64::MAX, 0);
    let mut last_open = 0;
    for (lane, (warm, slots, writer, reader)) in lanes.into_iter().enumerate() {
        // Keep the TCP write half alive while the peer drains the last replies.
        let (written, _write_half) = match writer.await? {
            Ok((written, write_half)) => (written, Some(write_half)),
            Err(error) => {
                lane_errors += 1;
                eprintln!("lane {lane} writer: {error}");
                // An attempted write is timestamped before await. Exclude the
                // failed frame from the accepted send count.
                let written = slots
                    .iter()
                    .take_while(|slot| slot.send_ns.load(Ordering::Relaxed) != 0)
                    .count()
                    .saturating_sub(1);
                (written, None)
            }
        };
        let received = reader.await?;
        if let Some(error) = received.error {
            lane_errors += 1;
            eprintln!("lane {lane} reader: {error}");
        }
        orphan += received.orphan_open;
        for (index, reply) in received.replies.iter().enumerate() {
            if let Some(id) = reply.order_id {
                let coid = (lane as u64) << 48 | (index as u64 + 1);
                pairs.push((coid, id));
            }
        }
        warm_sent += written.min(warm);
        warm_complete += received
            .replies
            .iter()
            .take(warm)
            .filter(|reply| reply.ack.is_some() && reply.open.is_some())
            .count();
        let mut previous = None;
        for (slot, reply) in slots.iter().zip(received.replies).take(written).skip(warm) {
            let send = slot.send_ns.load(Ordering::Relaxed);
            let due = slot.due_ns.load(Ordering::Relaxed);
            sent += 1;
            first_send = first_send.min(send);
            last_send = last_send.max(send);
            if let Some(previous) = previous {
                actual_interval_ns.push(send - previous);
            }
            previous = Some(send);
            lag_ns.push(send - due);
            if let Some(elapsed) = reply.ack.and_then(|ack| ack.checked_sub(send)) {
                ack_ns.push(elapsed);
            }
            if let Some(elapsed) = reply.open.and_then(|open| open.checked_sub(send)) {
                open_ns.push(elapsed);
                last_open = last_open.max(send + elapsed);
            }
            if [reply.ack, reply.open, reply.rejected]
                .into_iter()
                .flatten()
                .any(|at| at < send)
            {
                bad_timestamps += 1;
                continue;
            }
            timeline.push((send, 1i32));
            if let (Some(ack), Some(open)) = (reply.ack, reply.open) {
                paired += 1;
                timeline.push((ack.max(open), -1));
            } else if let Some(rejected_at) = reply.rejected {
                rejected += 1;
                timeline.push((rejected_at, -1));
            }
        }
    }
    pacer
        .join()
        .map_err(|_| anyhow::anyhow!("pacing thread panicked"))?;
    if let Ok(path) = std::env::var("WS_PROBE_PAIR_FILE") {
        use std::io::Write;
        let mut file = std::io::BufWriter::new(std::fs::File::create(path)?);
        for (coid, id) in pairs {
            writeln!(file, "{coid}|{id}")?;
        }
        file.flush()?;
    }
    let min_interval = actual_interval_ns.iter().min().copied().unwrap_or(0);
    ensure!(
        actual_interval_ns
            .iter()
            .all(|&actual| actual >= interval_ns),
        "requested send interval {interval_ns} ns violated: shortest {min_interval} ns"
    );
    timeline.sort_unstable();
    let mut pending = 0;
    let mut peak = 0;
    for (_, delta) in timeline {
        pending += delta;
        peak = peak.max(pending);
    }
    let elapsed = if sent == 0 {
        0.0
    } else {
        Duration::from_nanos(last_send - first_send + interval_ns / connections as u64)
            .as_secs_f64()
    };
    let rate = if elapsed == 0.0 {
        0.0
    } else {
        sent as f64 / elapsed
    };
    println!(
        "connections={connections} client_workers={workers} interval_us={interval_us} warmup_sent={warm_sent} warmup_complete={warm_complete}"
    );
    println!(
        "planned={measured} sent={sent} ack={} open={} paired={paired} rejected={rejected} orphan_open={orphan} lane_errors={lane_errors} bad_timestamps={bad_timestamps} elapsed_s={elapsed:.6} place_per_s={rate:.2} peak_in_flight={peak} min_send_interval_ns={min_interval}",
        ack_ns.len(),
        open_ns.len()
    );
    if last_open > first_send {
        let window = Duration::from_nanos(last_open - first_send).as_secs_f64();
        let drain = Duration::from_nanos(last_open.saturating_sub(last_send)).as_secs_f64();
        let rate = open_ns.len() as f64 / window;
        println!(
            "open_completion_window_s={window:.6} open_completed_per_s={rate:.2} open_drain_after_send_s={drain:.6}"
        );
    }
    for (label, mut samples) in [
        ("send_to_ack", ack_ns),
        ("send_to_first_order_update", open_ns),
        ("send_lateness", lag_ns),
        ("actual_send_interval", actual_interval_ns),
    ] {
        if !samples.is_empty() {
            super::print_quantiles(label, &mut samples);
        }
    }
    Ok(())
}
