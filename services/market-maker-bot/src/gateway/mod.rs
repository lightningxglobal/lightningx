use crate::{book::Book, config::Config, feed::Snapshot};
use anyhow::{Result, bail, ensure};
use external_data::websocket;
use fastwebsockets::{Frame, OpCode, WebSocketError};
use lightning_transport::wire::ws_sbe;
use serde_json::json;
use std::time::Duration;
use tokio::{
    sync::watch,
    time::{self, Instant, timeout},
};

mod protocol;
use protocol::{RestOrder, encode, handle};
#[cfg(test)]
mod tests;

async fn restore(cfg: &Config, token: &str) -> Result<Vec<Book>> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()?;
    let mut books = Vec::new();
    for pair in &cfg.pairs {
        let rows = http
            .get(format!(
                "{}/api/orders",
                cfg.gateway_url.trim_end_matches('/')
            ))
            .bearer_auth(token)
            .query(&[
                ("symbol", pair.symbol.as_str()),
                ("status", "open"),
                ("limit", "500"),
            ])
            .send()
            .await?
            .error_for_status()?
            .json::<Vec<RestOrder>>()
            .await?;
        ensure!(
            rows.len() < 500,
            "open order snapshot may be truncated for {}",
            pair.symbol
        );
        let mut book = Book::default();
        protocol::restore(&mut book, pair, rows)?;
        books.push(book);
    }
    Ok(books)
}

async fn login(cfg: &Config, token: &str) -> Result<websocket::Socket> {
    let url = cfg
        .gateway_url
        .trim_end_matches('/')
        .replacen("http", "ws", 1);
    let mut socket = websocket::connect(&format!("{url}/ws")).await?;
    websocket::send_text(
        &mut socket,
        &json!({"type":"auth","token":token}).to_string(),
    )
    .await?;
    let auth = timeout(Duration::from_secs(5), socket.read_frame()).await??;
    ensure!(
        auth.payload.first() == Some(&ws_sbe::AUTH_OK),
        "gateway authentication failed"
    );
    socket.set_auto_pong(false);
    socket.set_auto_close(false);
    Ok(socket)
}

async fn send_changes<W: tokio::io::AsyncWrite + Unpin>(
    cfg: &Config,
    books: &mut [Book],
    feed: &watch::Receiver<Snapshot>,
    stopping: &watch::Receiver<bool>,
    seq: &mut u64,
    writer: &mut fastwebsockets::WebSocketWrite<W>,
) -> Result<()> {
    for (pair, book) in cfg.pairs.iter().zip(books) {
        let prices = if *stopping.borrow() {
            None
        } else {
            feed.borrow().prices(&pair.external, cfg.max_age_ms)
        };
        if let Some(request) = book.reconcile(pair, prices, seq)? {
            let frame = Frame::text(serde_json::to_vec(&encode(pair, request))?.into());
            timeout(Duration::from_secs(2), writer.write_frame(frame)).await??;
        }
    }
    Ok(())
}

pub async fn session(
    cfg: &Config,
    token: &str,
    feed: &mut watch::Receiver<Snapshot>,
    stopping: &mut watch::Receiver<bool>,
    seq: &mut u64,
) -> Result<()> {
    let socket = login(cfg, token).await?;
    let mut books = restore(cfg, token).await?;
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
    let mut tick = time::interval(Duration::from_millis(cfg.poll_ms.min(100)));
    tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let mut last_received = Instant::now();
    let mut last_ping = Instant::now();
    loop {
        let read = reader.read_frame(&mut no_auto_send);
        tokio::pin!(read);
        loop {
            let received = tokio::select! {
                frame = &mut read => {
                    let frame = frame?;
                    last_received = Instant::now();
                    match frame.opcode {
                        OpCode::Binary => handle(&mut books, &frame.payload)?,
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
                _ = tick.tick() => false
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
            send_changes(cfg, &mut books, feed, stopping, seq, &mut writer).await?;
            if *stopping.borrow() && books.iter().all(|b| b.is_empty()) {
                return Ok(());
            }
            if received {
                break;
            }
        }
    }
}
