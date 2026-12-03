use anyhow::{Context, ensure};
use fastwebsockets::{Frame, OpCode, Payload, handshake};
use http_body_util::Empty;
use hyper::{Request, body::Bytes};
use lightning_exchange::ws_sbe as wire;
use std::time::{Duration, Instant};
use tokio::net::TcpStream;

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

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let port: u16 = std::env::var("WS_PROBE_PORT")?.parse()?;
    let warmup: usize = std::env::var("WS_PROBE_WARMUP")
        .unwrap_or_else(|_| "10000".into())
        .parse()?;
    let measured: usize = std::env::var("WS_PROBE_SAMPLES")
        .unwrap_or_else(|_| "10000".into())
        .parse()?;
    ensure!(measured > 0, "sample count must be positive");
    let token = std::env::var("WS_PROBE_TOKEN")?;
    let host = format!("127.0.0.1:{port}");
    let tcp = TcpStream::connect(&host).await?;
    tcp.set_nodelay(true)?;
    let req = Request::builder()
        .uri("/ws")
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

    let mut ack_ns = Vec::with_capacity(measured);
    let mut first_update_ns = Vec::with_capacity(measured);
    let mut gap_ns = Vec::with_capacity(measured);
    let mut update_first = 0;
    let timeout = Duration::from_secs(3);
    let mut measurement_start = Instant::now();
    for index in 0..warmup + measured {
        if index == warmup {
            println!("warmup_complete={warmup}");
            measurement_start = Instant::now();
        }
        let order =
            wire::encode_client_place_order(index as u64 + 1, "BTC_USDT", 0, 0, 10_000, 100_000);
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
                    let (id, _, status, _, _, _) =
                        wire::decode_order_update(bytes).context("invalid update")?;
                    if status == wire::WS_STATUS_OPEN {
                        update.get_or_insert((id, elapsed));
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
        ws.write_frame(Frame::binary(Payload::Owned(cancel.to_vec())))
            .await?;
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let frame = tokio::time::timeout_at(deadline, ws.read_frame())
                .await
                .with_context(|| format!("cancel for {ack_id} timed out"))??;
            if frame.opcode == OpCode::Binary
                && let Some((id, _, status, _, _, _)) = wire::decode_order_update(&frame.payload)
                && id == ack_id
                && status == wire::WS_STATUS_CANCELED
            {
                break;
            }
        }
    }
    println!(
        "measured_place_cancel_cycles={measured} elapsed_s={:.6} update_before_ack={update_first}",
        measurement_start.elapsed().as_secs_f64()
    );
    print_quantiles("send_to_ack", &mut ack_ns);
    print_quantiles("send_to_first_order_update", &mut first_update_ns);
    if !gap_ns.is_empty() {
        print_quantiles(
            "ack_to_first_order_update_when_ack_arrived_first",
            &mut gap_ns,
        );
    }
    Ok(())
}
