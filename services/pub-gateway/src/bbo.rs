use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use fastwebsockets::{FragmentCollectorRead, Frame, OpCode, WebSocketError, upgrade};
use lightning_transport::wire::ws_sbe;
use serde::Serialize;

use super::{AppState, PublicClientMsg};

pub(super) struct CachedDepth {
    pub bytes: Arc<[u8]>,
    pub received: Instant,
}

pub(super) fn router(state: AppState) -> Router {
    Router::new()
        .route("/ws/bbo", get(ws_bbo_handler))
        .with_state(state)
}

#[derive(Serialize)]
struct Quote<'a> {
    symbol: &'a str,
    bid: Option<f64>,
    ask: Option<f64>,
    bids: serde_json::Value,
    asks: serde_json::Value,
    observed_at_unix_us: u64,
    age_ms: u64,
}

async fn ws_bbo_handler(State(state): State<AppState>, mut req: Request) -> Response {
    let Ok((response, upgraded)) = upgrade::upgrade(&mut req) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    tokio::spawn(async move {
        let Ok(mut socket) = upgraded.await else {
            return;
        };
        socket.set_auto_pong(false);
        socket.set_auto_close(false);
        let (reader, mut writer) = socket.split(tokio::io::split);
        let mut reader = FragmentCollectorRead::new(reader);
        let mut no_auto_send = |_: Frame<'_>| std::future::ready(Ok::<(), WebSocketError>(()));
        let mut subscriptions = HashMap::<String, Option<Instant>>::new();
        let mut poll = tokio::time::interval(Duration::from_millis(25));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            let next = reader.read_frame(&mut no_auto_send);
            tokio::pin!(next);
            let frame = loop {
                tokio::select! {
                    result = &mut next => {
                        let Ok(frame) = result else { return };
                        break frame;
                    }
                    _ = poll.tick(), if !subscriptions.is_empty() => {
                        let quotes: Vec<_> = subscriptions.iter_mut().filter_map(|(symbol, sent)| {
                            let entry = state.last_depth.get(symbol)?;
                            if *sent == Some(entry.received) {
                                return None;
                            }
                            let quote = from_depth(symbol, &entry.bytes, entry.received.elapsed())?;
                            *sent = Some(entry.received);
                            Some(quote)
                        }).collect();
                        if !quotes.is_empty() {
                            let Ok(payload) = serde_json::to_vec(&quotes) else { return };
                            let written = tokio::time::timeout(Duration::from_secs(2),
                                writer.write_frame(Frame::text(payload.into()))).await;
                            if !matches!(written, Ok(Ok(()))) {
                                return;
                            }
                        }
                    }
                }
            };
            match frame.opcode {
                OpCode::Close => return,
                OpCode::Ping => {
                    let written = tokio::time::timeout(
                        Duration::from_secs(2),
                        writer.write_frame(Frame::pong(frame.payload)),
                    )
                    .await;
                    if !matches!(written, Ok(Ok(()))) {
                        return;
                    }
                }
                OpCode::Text => {
                    let Some(message) = std::str::from_utf8(&frame.payload)
                        .ok()
                        .and_then(PublicClientMsg::parse)
                    else {
                        continue;
                    };
                    match message {
                        PublicClientMsg::Subscribe { channels } => {
                            for symbol in channels.iter().filter_map(|ch| ch.strip_prefix("bbo.")) {
                                subscriptions.entry(symbol.to_owned()).or_default();
                            }
                        }
                        PublicClientMsg::Unsubscribe { channels } => {
                            for symbol in channels.iter().filter_map(|ch| ch.strip_prefix("bbo.")) {
                                subscriptions.remove(symbol);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    });
    response.map(|_| Body::empty())
}

fn from_depth<'a>(symbol: &'a str, depth: &[u8], age: Duration) -> Option<Quote<'a>> {
    if depth.first().copied()? != ws_sbe::DEPTH_MSG {
        return None;
    }
    let observed_at_unix_us = u64::from_le_bytes(depth.get(1..9)?.try_into().ok()?);
    let best = |ask| ws_sbe::decode_best_price(depth, ask).filter(|p| p.is_finite() && *p > 0.0);
    let mut book = ws_sbe::decode_depth_for_rest(depth)?;
    Some(Quote {
        bids: book["bids"].take(),
        asks: book["asks"].take(),
        symbol,
        bid: best(false),
        ask: best(true),
        observed_at_unix_us,
        age_ms: age.as_millis() as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_full_cache_symbol_and_preserves_observation() {
        let frame = ws_sbe::encode_depth(
            123456,
            "DOGE_USDT",
            &[(1.0, 2.0), (0.9, 4.0)],
            &[(1.1, 5.0)],
        );
        let quote = from_depth("DOGE_USDT", &frame, Duration::from_millis(27)).unwrap();
        assert_eq!(
            (
                quote.symbol,
                quote.bid,
                quote.ask,
                quote.observed_at_unix_us
            ),
            ("DOGE_USDT", Some(1.0), Some(1.1), 123456)
        );
        assert_eq!(quote.age_ms, 27);
        assert_eq!(quote.bids, serde_json::json!([[1.0, 2.0], [0.9, 4.0]]));
        assert_eq!(quote.asks, serde_json::json!([[1.1, 5.0]]));
        let empty_ask = ws_sbe::encode_depth(123457, "DOGE_USDT", &[(1.0, 2.0)], &[]);
        assert_eq!(
            from_depth("DOGE_USDT", &empty_ask, Duration::ZERO)
                .unwrap()
                .ask,
            None
        );
    }
}
