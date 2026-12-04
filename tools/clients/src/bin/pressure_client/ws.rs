use super::*;

// ── WS connection helpers (cribbed from market_maker.rs) ─────────────────────

pub(super) struct SpawnExecutor;
impl<Fut> hyper::rt::Executor<Fut> for SpawnExecutor
where
    Fut: std::future::Future + Send + 'static,
    Fut::Output: Send + 'static,
{
    fn execute(&self, fut: Fut) {
        tokio::spawn(fut);
    }
}

pub(super) fn parse_ws_url(url: &str) -> (String, u16, String) {
    let rest = url.strip_prefix("ws://").unwrap_or(url);
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], rest[i..].to_string()),
        None => (rest, "/".to_string()),
    };
    let (host, port) = if let Some(colon) = authority.rfind(':') {
        let port = authority[colon + 1..].parse().unwrap_or(80);
        (authority[..colon].to_string(), port)
    } else {
        (authority.to_string(), 80)
    };
    (host, port, path)
}

pub(super) fn ws_upgrade_request(host: &str, path: &str) -> anyhow::Result<Request<Empty<Bytes>>> {
    Ok(Request::builder()
        .method("GET")
        .uri(path)
        .header("Host", host)
        .header(CONNECTION, "upgrade")
        .header(UPGRADE, "websocket")
        .header("Sec-WebSocket-Key", handshake::generate_key())
        .header("Sec-WebSocket-Version", "13")
        .body(Empty::new())?)
}

pub(super) async fn ws_connect_plain_from(
    url: &str,
    bind_ip: Option<std::net::IpAddr>,
) -> anyhow::Result<WebSocket<TokioIo<hyper::upgrade::Upgraded>>> {
    let (host, port, path) = parse_ws_url(url);
    let _ = &host; // silence unused warning when bind_ip path skips host lookup
    let tcp = if let Some(ip) = bind_ip {
        // Bind to a specific loopback alias so we can spread connections
        // across multiple source IPs and bypass the single-IP ephemeral
        // port cap (~16K on macOS / ~28K on Linux).
        let socket = tokio::net::TcpSocket::new_v4()?;
        socket.bind(std::net::SocketAddr::new(ip, 0))?;
        // Properly await DNS resolution and filter to IPv4 — `localhost`
        // typically resolves to both `[::1]` (v6) and `127.0.0.1` (v4),
        // and the v6 entry first won't connect from an v4-bound socket
        // ("Address family not supported by protocol family", errno 47).
        let dst = match format!("{host}:{port}").parse::<std::net::SocketAddr>() {
            Ok(a) if a.is_ipv4() => a,
            Ok(_) => {
                return Err(anyhow::anyhow!(
                    "bind_ip only supports v4 destinations; got {host}"
                ));
            }
            Err(_) => {
                let addrs = tokio::net::lookup_host(format!("{host}:{port}")).await?;
                addrs.filter(|a| a.is_ipv4()).next().ok_or_else(|| {
                    std::io::Error::new(std::io::ErrorKind::InvalidInput, "no ipv4 addr resolved")
                })?
            }
        };
        socket.connect(dst).await?
    } else {
        TcpStream::connect(format!("{host}:{port}")).await?
    };
    tcp.set_nodelay(true).ok();
    let req = ws_upgrade_request(&host, &path)?;
    let (ws, _) = handshake::client(&SpawnExecutor, req, tcp).await?;
    Ok(ws)
}
