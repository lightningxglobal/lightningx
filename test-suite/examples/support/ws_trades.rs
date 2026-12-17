//! Two distinct owners: rest a GTC, cross with IOC, then reverse the sides.
use super::*;

async fn submit(
    ws: &mut Socket,
    nonce: u64,
    side: Side,
    tif: TimeInForce,
) -> anyhow::Result<Instant> {
    let bytes = wire::encode_client_place_order(
        nonce,
        "BTC_USDT",
        side.code(),
        tif.code(),
        10_000,
        100_000, lightning_model::MarginKind::Cross, false);
    let frame = Frame::binary(Payload::Owned(bytes.to_vec()));
    let start = Instant::now();
    ws.write_frame(frame).await?;
    Ok(start)
}

async fn wait_order(
    ws: &mut Socket,
    start: Instant,
    target: OrderStatus,
    known: Option<u64>,
) -> anyhow::Result<(u64, u64, u64)> {
    let mut ack = known.map(|id| (id, 0));
    let mut update = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let frame = tokio::time::timeout_at(deadline, ws.read_frame()).await??;
        let elapsed = start.elapsed().as_nanos() as u64;
        if frame.opcode != OpCode::Binary {
            continue;
        }
        match wire::decode_msg_type(&frame.payload) {
            Some(wire::ORDER_SUBMITTED) => {
                let (id, _, _) =
                    wire::decode_order_submitted(&frame.payload).context("missing ACK")?;
                ack = Some((id, elapsed));
            }
            Some(wire::ORDER_UPDATE) => {
                let order =
                    wire::decode_order_update(&frame.payload).context("invalid order update")?;
                if order.status == target {
                    update = Some((order.order_id, elapsed));
                } else {
                    ensure!(
                        order.status == OrderStatus::Open,
                        "unexpected status {:?}",
                        order.status
                    );
                }
            }
            Some(wire::ORDER_REJECTED | wire::ERROR_MSG) => {
                anyhow::bail!("trade probe rejected {:?}", frame.payload)
            }
            _ => {}
        }
        if let (Some((id, a)), Some((updated, u))) = (ack, update) {
            ensure!(id == updated, "trade probe ACK and update ids differ");
            return Ok((id, a, u));
        }
    }
}

pub async fn run(
    ports: Vec<u16>,
    tokens: Vec<String>,
    warm: usize,
    count: usize,
) -> anyhow::Result<()> {
    ensure!(tokens.len() == 2, "trade probe requires two accounts");
    let mut maker = connect(ports[0], tokens[0].clone()).await?;
    let mut taker = connect(ports[1], tokens[1].clone()).await?;
    let mut samples = [const { Vec::new() }; 5];
    let mut start = Instant::now();
    for i in 0..warm + count {
        if i == warm {
            start = Instant::now();
        }
        let side = if i % 2 == 0 { Side::Buy } else { Side::Sell };
        let nonce = 1 + i as u64 * 2;
        let sent = submit(&mut maker, nonce, side, TimeInForce::GTC).await?;
        let (id, ack, open) = wait_order(&mut maker, sent, OrderStatus::Open, None).await?;
        let cross = submit(&mut taker, nonce + 1, side.opposite(), TimeInForce::IOC).await?;
        let ((_, _, maker_fill), (_, ioc_ack, taker_fill)) = tokio::try_join!(
            wait_order(&mut maker, cross, OrderStatus::Filled, Some(id)),
            wait_order(&mut taker, cross, OrderStatus::Filled, None),
        )?;
        if i >= warm {
            for (v, n) in samples
                .iter_mut()
                .zip([ack, open, ioc_ack, maker_fill, taker_fill])
            {
                v.push(n);
            }
        }
    }
    let seconds = start.elapsed().as_secs_f64();
    println!(
        "trades={count} elapsed_s={seconds:.6} trades_per_s={:.2}",
        count as f64 / seconds
    );
    for (label, values) in [
        "maker_ack",
        "maker_open",
        "ioc_ack",
        "ioc_to_maker_fill",
        "ioc_to_taker_fill",
    ]
    .into_iter()
    .zip(&mut samples)
    {
        print_quantiles(label, values);
    }
    Ok(())
}
