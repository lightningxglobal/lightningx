use anyhow::{Context, ensure};
use fastwebsockets::{Frame, OpCode, Payload, handshake};
use http_body_util::Empty;
use hyper::{Request, body::Bytes};
use lightning_model::{OrderStatus, Side, TimeInForce};
use lightning_transport::wire::ws_sbe as wire;
use std::time::{Duration, Instant};
use tokio::net::TcpStream;

#[path = "support/ws_pipeline.rs"]
mod ws_pipeline;
#[path = "support/ws_trades.rs"]
mod ws_trades;

type Socket = fastwebsockets::WebSocket<hyper_util::rt::TokioIo<hyper::upgrade::Upgraded>>;

struct Executor;

impl<F: Future<Output = ()> + Send + 'static> hyper::rt::Executor<F> for Executor {
    fn execute(&self, future: F) {
        tokio::spawn(future);
    }
}

fn print_quantiles(label: &str, samples: &mut [u64]) {
    samples.sort_unstable();
    let q = |p: f64| samples[((p * samples.len() as f64).ceil() as usize).saturating_sub(1)];
    let mean = samples.iter().map(|&value| value as f64).sum::<f64>() / samples.len() as f64;
    println!(
        "{label} n={} mean={:.3} p50={:.3} p90={:.3} p99={:.3} p99.9={:.3} max={:.3} us",
        samples.len(),
        mean / 1000.0,
        q(0.5) as f64 / 1000.0,
        q(0.9) as f64 / 1000.0,
        q(0.99) as f64 / 1000.0,
        q(0.999) as f64 / 1000.0,
        q(1.0) as f64 / 1000.0,
    );
}

struct Samples {
    ack_ns: Vec<u64>,
    update_ns: Vec<u64>,
    gap_ns: Vec<u64>,
    cancel_ns: Vec<u64>,
    cycle_ns: Vec<u64>,
    update_first: usize,
    started: Instant,
    finished: Instant,
}

async fn connect(port: u16, token: String) -> anyhow::Result<Socket> {
    let host = format!("127.0.0.1:{port}");
    let tcp = TcpStream::connect(&host).await?;
    let tcp_nodelay = !matches!(
        std::env::var("WS_PROBE_TCP_NODELAY").as_deref(),
        Ok("0" | "false")
    );
    tcp.set_nodelay(tcp_nodelay)?;
    let req = Request::builder()
        .uri(std::env::var("WS_PROBE_PATH").unwrap_or_else(|_| "/api/pri/v1/ws".into()))
        .header("Host", &host)
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Key", handshake::generate_key())
        .header("Sec-WebSocket-Version", "13")
        .body(Empty::<Bytes>::new())?;
    let (mut ws, _) = handshake::client(&Executor, req, tcp).await?;
    ws.set_writev(true);
    ws.set_auto_close(true);
    ws.set_auto_pong(true);
    let auth = serde_json::json!({"type":"auth","token":token}).to_string();
    ws.write_frame(Frame::text(Payload::Owned(auth.into_bytes())))
        .await?;
    let auth = tokio::time::timeout(Duration::from_secs(5), ws.read_frame()).await??;
    ensure!(
        auth.opcode == OpCode::Binary && auth.payload.first() == Some(&wire::AUTH_OK),
        "WS authentication failed"
    );
    Ok(ws)
}

async fn run_connection(
    port: u16,
    lane: usize,
    nonce_offset: u64,
    token: String,
    warmup: usize,
    measured: usize,
    barrier: std::sync::Arc<tokio::sync::Barrier>,
) -> anyhow::Result<Samples> {
    let mut ws = connect(port, token).await?;

    let mut ack_ns = Vec::with_capacity(measured);
    let mut first_update_ns = Vec::with_capacity(measured);
    let mut gap_ns = Vec::with_capacity(measured);
    let mut cancel_ns = Vec::with_capacity(measured);
    let mut cycle_ns = Vec::with_capacity(measured);
    let mut update_first = 0;
    let timeout = Duration::from_secs(3);
    let mut measurement_start = Instant::now();
    for index in 0..warmup + measured {
        if index == warmup {
            barrier.wait().await;
            measurement_start = Instant::now();
        }
        let order = wire::encode_client_place_order(
            (lane as u64) << 48 | (nonce_offset + index as u64 + 1),
            "BTC_USDT",
            Side::Buy.code(),
            TimeInForce::GTC.code(),
            10_000,
            100_000, lightning_model::MarginKind::Cross, false);
        let frame = Frame::binary(Payload::Owned(order.to_vec()));
        let sent = Instant::now();
        ws.write_frame(frame).await?;
        let (mut ack, mut update) = (None, None);
        let deadline = tokio::time::Instant::from_std(sent + timeout);
        while ack.is_none() || update.is_none() {
            let frame = tokio::time::timeout_at(deadline, ws.read_frame())
                .await
                .with_context(|| {
                    format!("order {index} timed out, ack={ack:?}, update={update:?}")
                })??;
            let elapsed = sent.elapsed().as_nanos() as u64;
            if frame.opcode != OpCode::Binary {
                continue;
            }
            let bytes = &frame.payload;
            match wire::decode_msg_type(bytes) {
                Some(wire::ORDER_SUBMITTED) => {
                    let (id, _, _) = wire::decode_order_submitted(bytes).context("invalid ACK")?;
                    ack.get_or_insert((id, elapsed));
                }
                Some(wire::ORDER_UPDATE) => {
                    let order = wire::decode_order_update(bytes).context("invalid update")?;
                    if order.status == OrderStatus::Open {
                        update.get_or_insert((order.order_id, elapsed));
                    }
                }
                Some(wire::ORDER_REJECTED | wire::ERROR_MSG) => {
                    anyhow::bail!("order {index} rejected: {:?}", bytes.as_ref());
                }
                _ => {}
            }
        }
        let (ack_id, ack_time) = ack.context("missing ACK")?;
        let (update_id, update_time) = update.context("missing update")?;
        ensure!(
            ack_id == update_id,
            "mismatched order: ACK {ack_id}, update {update_id}"
        );
        if index >= warmup {
            ack_ns.push(ack_time);
            first_update_ns.push(update_time);
            if update_time < ack_time {
                update_first += 1;
            } else {
                gap_ns.push(update_time - ack_time);
            }
        }
        let cancel = wire::encode_client_cancel_order(ack_id as i64);
        let cancel_sent = Instant::now();
        ws.write_frame(Frame::binary(Payload::Owned(cancel.to_vec())))
            .await?;
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let frame = tokio::time::timeout_at(deadline, ws.read_frame())
                .await
                .with_context(|| format!("cancel for {ack_id} timed out"))??;
            if frame.opcode == OpCode::Binary
                && let Some(order) = wire::decode_order_update(&frame.payload)
                && order.order_id == ack_id
                && order.status == OrderStatus::Canceled
            {
                if index >= warmup {
                    let finished = Instant::now();
                    cancel_ns.push((finished - cancel_sent).as_nanos() as u64);
                    cycle_ns.push((finished - sent).as_nanos() as u64);
                }
                break;
            }
        }
    }
    Ok(Samples {
        ack_ns,
        update_ns: first_update_ns,
        gap_ns,
        cancel_ns,
        cycle_ns,
        update_first,
        started: measurement_start,
        finished: Instant::now(),
    })
}

fn main() -> anyhow::Result<()> {
    let workers = std::env::var("WS_PROBE_WORKERS")
        .unwrap_or_else(|_| "1".into())
        .parse::<usize>()?;
    ensure!(workers > 0, "worker count must be positive");
    let mut runtime = if workers == 1 {
        tokio::runtime::Builder::new_current_thread()
    } else {
        let mut builder = tokio::runtime::Builder::new_multi_thread();
        builder.worker_threads(workers);
        builder
    };
    runtime.enable_all().build()?.block_on(run(workers))
}

async fn run(workers: usize) -> anyhow::Result<()> {
    let port: u16 = std::env::var("WS_PROBE_PORT")?.parse()?;
    let warmup: usize = std::env::var("WS_PROBE_WARMUP")
        .unwrap_or_else(|_| "10000".into())
        .parse()?;
    let measured: usize = std::env::var("WS_PROBE_SAMPLES")
        .unwrap_or_else(|_| "10000".into())
        .parse()?;
    let tokens: Vec<String> = match std::env::var("WS_PROBE_TOKENS") {
        Ok(tokens) => serde_json::from_str(&tokens)?,
        Err(_) => vec![std::env::var("WS_PROBE_TOKEN")?],
    };
    let connections = tokens.len();
    let ports: Vec<u16> = match std::env::var("WS_PROBE_PORTS") {
        Ok(ports) => serde_json::from_str(&ports)?,
        Err(_) => vec![port; connections],
    };
    ensure!(ports.len() == connections, "provide one port per token");
    ensure!(
        connections > 0 && measured >= connections,
        "need at least one sample per connection"
    );
    ensure!(
        tokens
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len()
            == connections,
        "use a distinct test account per connection"
    );
    if std::env::var("WS_PROBE_TRADES").as_deref() == Ok("1") {
        return ws_trades::run(ports, tokens, warmup, measured).await;
    }
    if let Ok(interval) = std::env::var("WS_PROBE_INTERVAL_US") {
        let interval = interval.parse::<u64>()?;
        ensure!(interval > 0, "send interval must be positive");
        return ws_pipeline::run(ports, tokens, workers, warmup, measured, interval).await;
    }
    let nonce_offset: u64 = std::env::var("WS_PROBE_NONCE_OFFSET")
        .unwrap_or_else(|_| "0".into())
        .parse()?;
    ensure!(
        nonce_offset < (1 << 48) && warmup as u64 + (measured as u64) < (1 << 48) - nonce_offset,
        "client nonce exceeds its 48-bit lane"
    );
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(connections));
    let mut tasks = tokio::task::JoinSet::new();
    for (lane, token) in tokens.into_iter().enumerate() {
        let count = |total: usize| total / connections + usize::from(lane < total % connections);
        tasks.spawn(run_connection(
            ports[lane],
            lane,
            nonce_offset,
            token,
            count(warmup),
            count(measured),
            barrier.clone(),
        ));
    }

    let mut ack = Vec::with_capacity(measured);
    let mut update = Vec::with_capacity(measured);
    let mut gap = Vec::with_capacity(measured);
    let mut cancel = Vec::with_capacity(measured);
    let mut cycle = Vec::with_capacity(measured);
    let mut update_first = 0;
    let mut started: Option<Instant> = None;
    let mut finished = Instant::now();
    while let Some(result) = tasks.join_next().await {
        let samples = result??;
        ack.extend(samples.ack_ns);
        update.extend(samples.update_ns);
        gap.extend(samples.gap_ns);
        cancel.extend(samples.cancel_ns);
        cycle.extend(samples.cycle_ns);
        update_first += samples.update_first;
        started = Some(started.map_or(samples.started, |start| start.min(samples.started)));
        finished = finished.max(samples.finished);
    }
    ensure!(
        ack.len() == measured
            && update.len() == measured
            && cancel.len() == measured
            && cycle.len() == measured,
        "incomplete sample set"
    );
    let elapsed = (finished - started.context("no completed connection")?).as_secs_f64();
    println!("connections={connections} client_workers={workers} warmup_complete={warmup}");
    println!(
        "measured_place_cancel_cycles={measured} elapsed_s={elapsed:.6} place_per_s={:.2} update_before_ack={update_first}",
        measured as f64 / elapsed,
    );
    print_quantiles("send_to_ack", &mut ack);
    print_quantiles("send_to_first_order_update", &mut update);
    print_quantiles("send_to_cancelled", &mut cancel);
    print_quantiles("place_cancel_cycle", &mut cycle);
    if !gap.is_empty() {
        print_quantiles("ack_to_first_order_update_when_ack_arrived_first", &mut gap);
    }
    Ok(())
}
