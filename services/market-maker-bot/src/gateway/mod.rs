use crate::{book::Book, config::Config, feed::Snapshot};
use anyhow::{Result, bail, ensure};
use external_data::websocket;
use fastwebsockets::{Frame, OpCode, WebSocketError};
use lightning_transport::wire::ws_sbe;
use market_maker_bot::Credentials;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::{
    sync::watch,
    time::{self, Instant, timeout},
};

mod latency;
mod protocol;
mod schedule;
mod startup;
use protocol::{RestOrder, handle};
use schedule::Schedule;
#[cfg(test)]
mod tests;

const PAGE_SIZE: usize = 500;

async fn open_orders(
    http: &reqwest::Client,
    cfg: &Config,
    credentials: &Credentials,
    symbol: Option<&str>,
) -> Result<Vec<RestOrder>> {
    let mut request = http
        .get(format!(
            "{}/api/pri/v1/orders",
            cfg.gateway_url.trim_end_matches('/')
        ))
        .query(&[("status", "open")])
        .query(&[("limit", PAGE_SIZE)]);
    if let Some(symbol) = symbol {
        request = request.query(&[("symbol", symbol)]);
    }
    Ok(credentials
        .http(request)?
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}

async fn restore(
    http: &reqwest::Client,
    cfg: &Config,
    credentials: &Credentials,
) -> Result<Vec<Book>> {
    let mut books = Vec::new();
    for pair in &cfg.pairs {
        let rows = open_orders(http, cfg, credentials, Some(&pair.symbol)).await?;
        ensure!(
            rows.len() < PAGE_SIZE,
            "open order snapshot may be truncated for {}",
            pair.symbol
        );
        let mut book = Book::default();
        protocol::restore(&mut book, pair, rows)?;
        books.push(book);
    }
    Ok(books)
}

async fn login(cfg: &Config, credentials: &Credentials) -> Result<websocket::Socket> {
    let url = cfg
        .gateway_url
        .trim_end_matches('/')
        .replacen("http", "ws", 1);
    let mut socket = websocket::connect(&format!("{url}/api/pri/v1/ws")).await?;
    websocket::send_text(&mut socket, &credentials.ws()?.to_string()).await?;
    let auth = timeout(Duration::from_secs(5), socket.read_frame()).await??;
    ensure!(
        auth.payload.first() == Some(&ws_sbe::AUTH_OK),
        "gateway authentication failed"
    );
    Ok(socket)
}

struct SessionState<'a> {
    window: &'a std::cell::RefCell<latency::Window>,
    starting: bool,
    seq: u64,
    schedule: Schedule,
}

pub async fn run(
    cfg: &Config,
    credentials: &Credentials,
    feed: &mut watch::Receiver<Snapshot>,
    mut stopping: watch::Receiver<bool>,
) -> Result<()> {
    let window = std::cell::RefCell::new(latency::Window::new()?);
    let mut timer = time::interval_at(Instant::now() + latency::PERIOD, latency::PERIOD);
    timer.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let mut state = SessionState {
        window: &window,
        starting: true,
        seq: u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos())?,
        schedule: Schedule::new(cfg.pairs.len()),
    };
    let sessions = async {
        loop {
            match session(cfg, credentials, feed, &mut stopping, &mut state).await {
                Ok(()) => return Ok(()),
                Err(error) => {
                    tracing::warn!(%error,"gateway session failed");
                    time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    };
    tokio::pin!(sessions);
    loop {
        tokio::select! {
            result=&mut sessions=>return result,
            _=timer.tick()=>window.borrow_mut().report(),
        }
    }
}

async fn send_changes<W: tokio::io::AsyncWrite + Unpin>(
    cfg: &Config,
    books: &mut [Book],
    feed: &watch::Receiver<Snapshot>,
    stopping: &watch::Receiver<bool>,
    state: &mut SessionState<'_>,
    writer: &mut fastwebsockets::WebSocketWrite<W>,
) -> Result<()> {
    for (index, (pair, book)) in cfg.pairs.iter().zip(books).enumerate() {
        let prices = if *stopping.borrow() {
            None
        } else {
            pair.quotable(feed.borrow().prices(&pair.external, cfg.max_age_ms))
        };
        ensure!(
            !book.timed_out(),
            "{} order response timed out",
            pair.symbol
        );
        if state
            .schedule
            .waiting(index, Instant::now(), prices.is_some())
        {
            continue;
        }
        if let Some(request) = book.reconcile(pair, prices, &mut state.seq)? {
            let placing = matches!(request, crate::book::Command::Place { .. });
            for payload in protocol::frames(pair, request) {
                if placing && !book.can_continue_placing(pair) {
                    break;
                }
                let frame = Frame::text(serde_json::to_vec(&payload)?.into());
                let sent = std::time::Instant::now();
                timeout(Duration::from_secs(2), writer.write_frame(frame)).await??;
                if let Some(batch) = payload["batch_id"].as_str() {
                    book.sent(batch, sent);
                }
            }
            if placing {
                state
                    .schedule
                    .record(index, Instant::now(), pair.quote_interval_ms);
            }
        }
    }
    Ok(())
}

async fn session(
    cfg: &Config,
    credentials: &Credentials,
    feed: &mut watch::Receiver<Snapshot>,
    stopping: &mut watch::Receiver<bool>,
    state: &mut SessionState<'_>,
) -> Result<()> {
    let mut socket = login(cfg, credentials).await?;
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()?;
    let mut books = if state.starting || *stopping.borrow() {
        startup::clear_orders(&http, cfg, credentials, &mut socket).await?;
        state.starting = false;
        cfg.pairs.iter().map(|_| Book::default()).collect()
    } else {
        restore(&http, cfg, credentials).await?
    };
    socket.set_auto_pong(false);
    socket.set_auto_close(false);
    if feed.borrow().requested.is_none() && !*stopping.borrow() {
        // Give the initial snapshot a chance to preserve existing queue positions.
        tokio::select! {
            result = feed.changed() => result?,
            result = stopping.changed() => result?,
            _ = time::sleep(Duration::from_millis(cfg.max_age_ms)) => {}
        }
    }
    let (mut reader, mut writer) = socket.split(tokio::io::split);
    let mut no_auto_send = |_: Frame<'_>| std::future::ready(Ok::<(), WebSocketError>(()));
    let tick = Duration::from_millis(cfg.poll_ms.min(100));
    let mut wake = Instant::now();
    let mut last_received = Instant::now();
    let mut last_ping = Instant::now();
    loop {
        let read = reader.read_frame(&mut no_auto_send);
        tokio::pin!(read);
        loop {
            let received = tokio::select! {
                frame = &mut read => {
                    last_received = Instant::now();
                    let frame = frame?;
                    match frame.opcode {
                        OpCode::Binary => {
                            if let Some(receipt)=handle(&mut books,&frame.payload)? {
                                state.window.borrow_mut().record(receipt,last_received.into_std());
                            }
                        }
                        OpCode::Close => bail!("gateway closed"),
                        OpCode::Ping => {
                            let pong = Frame::pong(frame.payload);
                            timeout(Duration::from_secs(2), writer.write_frame(pong)).await??;
                        }
                        _ => {}
                    }
                    true
                }
                result = feed.changed() => { result?; false }
                result = stopping.changed() => { result?; false }
                _ = time::sleep_until(wake) => false
            };
            ensure!(
                last_received.elapsed() < Duration::from_secs(15),
                "gateway heartbeat expired"
            );
            if last_ping.elapsed() >= Duration::from_secs(5) {
                timeout(
                    Duration::from_secs(2),
                    writer.write_frame(Frame::binary(vec![ws_sbe::CLIENT_PING].into())),
                )
                .await??;
                last_ping = Instant::now();
            }
            let now = Instant::now();
            send_changes(cfg, &mut books, feed, stopping, state, &mut writer).await?;
            wake = state
                .schedule
                .next_deadline(now)
                .map_or(now + tick, |due| due.min(now + tick));
            if *stopping.borrow() && books.iter().all(|b| b.is_empty()) {
                return Ok(());
            }
            if received {
                break;
            }
        }
    }
}
