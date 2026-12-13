use std::{
    future::Future,
    sync::{Arc, OnceLock},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use fastwebsockets::{
    FragmentCollectorRead, Frame, OpCode, Payload, WebSocket, WebSocketError, handshake,
};
use http_body_util::Empty;
use hyper::{Request, Uri, body::Bytes, header, upgrade::Upgraded};
use hyper_util::rt::TokioIo;
use tokio::{net::TcpStream, time::timeout};
use tokio_rustls::{TlsConnector, rustls};

pub type Socket = WebSocket<TokioIo<Upgraded>>;

pub fn validate_url(url: &str) -> Result<Uri> {
    let uri: Uri = url.parse().context("invalid WebSocket URL")?;
    ensure!(
        matches!(uri.scheme_str(), Some("ws" | "wss")),
        "expected ws:// or wss://"
    );
    ensure!(
        uri.authority().is_some_and(|a| !a.as_str().contains('@')),
        "expected a WebSocket host"
    );
    Ok(uri)
}

pub async fn connect(url: &str) -> Result<Socket> {
    timeout(Duration::from_secs(5), upgrade(validate_url(url)?))
        .await
        .context("WebSocket connection timed out")?
}

async fn upgrade(uri: Uri) -> Result<Socket> {
    let authority = uri.authority().context("missing WebSocket authority")?;
    let tls = uri.scheme_str() == Some("wss");
    let host = authority.host().trim_matches(['[', ']']);
    let port = authority.port_u16().unwrap_or(if tls { 443 } else { 80 });
    let tcp = TcpStream::connect((host, port)).await?;
    tcp.set_nodelay(true)?;
    let request = Request::builder()
        .uri(uri.path_and_query().map_or("/", |path| path.as_str()))
        .header(header::HOST, authority.as_str())
        .header(header::UPGRADE, "websocket")
        .header(header::CONNECTION, "Upgrade")
        .header("Sec-WebSocket-Key", handshake::generate_key())
        .header("Sec-WebSocket-Version", "13")
        .body(Empty::<Bytes>::new())?;
    let (ws, response) = if tls {
        let name = rustls::pki_types::ServerName::try_from(host.to_owned())?;
        let stream = tls_connector()?.connect(name, tcp).await?;
        handshake::client(&SpawnExecutor, request, stream).await?
    } else {
        handshake::client(&SpawnExecutor, request, tcp).await?
    };
    ensure!(
        response.status() == hyper::StatusCode::SWITCHING_PROTOCOLS,
        "WebSocket upgrade returned {}",
        response.status()
    );
    Ok(ws)
}

fn tls_connector() -> Result<TlsConnector> {
    static TLS: OnceLock<TlsConnector> = OnceLock::new();
    if let Some(connector) = TLS.get() {
        return Ok(connector.clone());
    }
    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs()?);
    if roots.is_empty() {
        bail!("no native TLS trust roots");
    }
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(TLS
        .get_or_init(|| TlsConnector::from(Arc::new(config)))
        .clone())
}

pub async fn send_text(socket: &mut Socket, text: &str) -> Result<()> {
    timeout(
        Duration::from_secs(5),
        socket.write_frame(Frame::text(text.as_bytes().into())),
    )
    .await
    .context("WebSocket write timed out")??;
    Ok(())
}

pub enum Heartbeat {
    None,
    WebSocket,
    Text(&'static str),
}

pub async fn receive_text(
    mut socket: Socket,
    idle_timeout: Duration,
    heartbeat: Heartbeat,
    mut receive: impl FnMut(&[u8]),
) -> Result<()> {
    socket.set_auto_pong(false);
    socket.set_auto_close(false);
    let (reader, mut writer) = socket.split(tokio::io::split);
    let mut reader = FragmentCollectorRead::new(reader);
    let mut no_auto_send = |_: Frame<'_>| std::future::ready(Ok::<(), WebSocketError>(()));

    loop {
        let next = reader.read_frame(&mut no_auto_send);
        tokio::pin!(next);
        let frame = tokio::select! {
            frame = &mut next => frame?,
            _ = tokio::time::sleep(idle_timeout) => {
                let ping = match heartbeat {
                    Heartbeat::None => bail!("WebSocket receive timed out"),
                    Heartbeat::WebSocket => Frame::new(true, OpCode::Ping, None, Payload::Borrowed(b"")),
                    Heartbeat::Text(text) => Frame::text(text.as_bytes().into()),
                };
                timeout(Duration::from_secs(5), writer.write_frame(ping)).await??;
                timeout(Duration::from_secs(5), &mut next).await
                    .context("WebSocket did not respond to ping")??
            }
        };

        match frame.opcode {
            OpCode::Text => receive(&frame.payload),
            OpCode::Close => return Ok(()),
            OpCode::Ping => {
                timeout(
                    Duration::from_secs(5),
                    writer.write_frame(Frame::pong(frame.payload)),
                )
                .await??;
            }
            _ => {}
        }
    }
}

struct SpawnExecutor;

impl<F: Future<Output = ()> + Send + 'static> hyper::rt::Executor<F> for SpawnExecutor {
    fn execute(&self, future: F) {
        tokio::spawn(future);
    }
}
