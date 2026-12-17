use anyhow::Context;
use fastwebsockets::{Frame, WebSocket, handshake};
use http_body_util::Empty;
use hyper::{Request, body::Bytes};
use hyper_util::rt::TokioIo;
use lightning_model::{OrderStatus, Side, TimeInForce};
use lightning_transport::wire::ws_sbe as wire;
use std::time::Duration;
use tokio::net::TcpStream;

type Socket = WebSocket<TokioIo<hyper::upgrade::Upgraded>>;

struct Spawn;

impl<F: Future<Output = ()> + Send + 'static> hyper::rt::Executor<F> for Spawn {
    fn execute(&self, future: F) {
        tokio::spawn(future);
    }
}

async fn connect(port: u16, token: &str) -> anyhow::Result<Socket> {
    let address = format!("127.0.0.1:{port}");
    let request = Request::builder()
        .uri(format!("http://{address}/api/pri/v1/ws"))
        .header("Host", address)
        .header("Upgrade", "websocket")
        .header("Connection", "upgrade")
        .header("Sec-WebSocket-Key", handshake::generate_key())
        .header("Sec-WebSocket-Version", "13")
        .body(Empty::<Bytes>::new())?;
    let (mut socket, _) = handshake::client(
        &Spawn,
        request,
        TcpStream::connect(&format!("127.0.0.1:{port}")).await?,
    )
    .await?;
    let login = serde_json::json!({ "type": "auth", "token": token }).to_string();
    socket
        .write_frame(Frame::text(login.into_bytes().into()))
        .await?;
    let auth = tokio::time::timeout(Duration::from_secs(3), socket.read_frame()).await??;
    anyhow::ensure!(
        auth.payload.first() == Some(&wire::AUTH_OK),
        "gateway auth failed"
    );
    Ok(socket)
}

async fn state_update(socket: &mut Socket, status: OrderStatus) -> anyhow::Result<u64> {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let frame = socket.read_frame().await?;
            if frame.payload.first() == Some(&wire::ORDER_SUBMITTED) {
                anyhow::bail!("request ACK was sent to a different session");
            }
            if let Some(update) = wire::decode_order_update(&frame.payload) {
                if update.status == status {
                    return Ok(update.order_id);
                }
            }
        }
    })
    .await?
}

#[tokio::test]
#[ignore = "requires the two-gateway and two-OMS smoke stack"]
async fn same_user_sessions_are_independent() -> anyhow::Result<()> {
    let ports: [u16; 2] = serde_json::from_str(&std::env::var("OMS_TEST_GATEWAY_PORTS")?)?;
    let token = std::env::var("OMS_TEST_SESSION_TOKEN")?;
    let other_token = std::env::var("OMS_TEST_OTHER_TOKEN")?;
    let mut other_user = connect(ports[1], &other_token).await?;
    let mut original = connect(ports[0], &token).await?;
    let mut same = connect(ports[0], &token).await?;
    let mut remote = connect(ports[1], &token).await?;
    let order = wire::encode_client_place_order(
        51000,
        "BTC_USDT",
        Side::Buy.code(),
        TimeInForce::GTC.code(),
        10_000,
        100_000, lightning_model::MarginKind::Cross, false);
    original
        .write_frame(Frame::binary(order.to_vec().into()))
        .await?;

    let (id, ack_count) = tokio::time::timeout(Duration::from_secs(3), async {
        let mut id = None;
        let mut ack_count = 0;
        loop {
            let frame = original.read_frame().await?;
            ack_count += usize::from(frame.payload.first() == Some(&wire::ORDER_SUBMITTED));
            if let Some(update) = wire::decode_order_update(&frame.payload)
                .filter(|update| update.status == OrderStatus::Open)
            {
                // A binary client order id reads back as its decimal string.
                anyhow::ensure!(
                    update.client_order_id.map(|c| c.as_str() == "51000") == Some(true),
                    "the update carries the client order id"
                );
                id = Some(update.order_id);
            }
            if let Some(order) = id.filter(|_| ack_count > 0) {
                return Ok::<_, anyhow::Error>((order, ack_count));
            }
        }
    })
    .await??;
    assert_eq!(ack_count, 1);
    assert_eq!(
        state_update(&mut same, OrderStatus::Open)
            .await
            .context("same gateway second session OPEN")?,
        id
    );
    assert_eq!(
        state_update(&mut remote, OrderStatus::Open)
            .await
            .context("other gateway OPEN")?,
        id
    );

    remote
        .write_frame(Frame::binary(order.to_vec().into()))
        .await?;
    let duplicate_id = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let frame = remote.read_frame().await?;
            if let Some((returned, _, _)) = wire::decode_order_submitted(&frame.payload) {
                return Ok::<_, anyhow::Error>(returned);
            }
        }
    })
    .await??;
    assert_eq!(
        duplicate_id, id,
        "same client order key reserved a second order"
    );

    let cancel = wire::encode_client_cancel_order(i64::try_from(id)?);
    other_user
        .write_frame(Frame::binary(cancel.to_vec().into()))
        .await?;
    let rejected = tokio::time::timeout(Duration::from_secs(3), other_user.read_frame()).await??;
    assert_eq!(rejected.payload.first(), Some(&wire::ERROR_MSG));
    drop(original);
    remote
        .write_frame(Frame::binary(cancel.to_vec().into()))
        .await?;
    assert_eq!(state_update(&mut same, OrderStatus::Canceled).await?, id);
    assert_eq!(state_update(&mut remote, OrderStatus::Canceled).await?, id);
    Ok(())
}
