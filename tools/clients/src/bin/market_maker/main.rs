/// market-maker: professional two-sided market maker for LightningX.
///
/// Fair value: Binance real-time depth snapshot (best bid/ask mid-price).
/// Quoting:    N bid + N ask levels, computed from mid with configurable spread.
/// Risk:       inventory skew shifts quotes to reduce position; hard limit stops quoting.
/// Lifecycle:  cancel-ALL → wait confirm → place-ALL on each re-quote cycle.
///             Fills (full and partial) tracked; P&L reported on each cycle.
/// Auth:       static API key sent over WebSocket — no REST login required.
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use fastwebsockets::{Frame, OpCode, Payload, WebSocket, handshake};
use http_body_util::Empty;
use hyper::{
    Request,
    body::Bytes,
    header::{CONNECTION, UPGRADE},
};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tracing::{info, warn};

// ── WS connection helpers ─────────────────────────────────────────────────────

mod config;
mod messages;
mod quoting;
mod ws;

use config::*;
use messages::*;
use quoting::*;
use ws::*;

// ── Per-symbol quoting loop (dual-WS: Binance depth + Exchange) ───────────────

async fn run_symbol(cfg: &'static SymbolConfig, exchange_ws_url: String) {
    let mut inv = Inventory::default();
    let mut book = QuoteBook::default();
    let mut balance: HashMap<String, f64> = HashMap::new();
    let mut order_counter: u64 = 0;

    info!("[{}] market-maker started", cfg.symbol);

    let mut backoff = Duration::from_secs(1);
    loop {
        // ── Connect Exchange WS ──────────────────────────────────────────────
        let mut exch_ws = loop {
            match ws_connect_plain(&exchange_ws_url).await {
                Ok(ws) => {
                    backoff = Duration::from_secs(1);
                    break ws;
                }
                Err(e) => {
                    warn!("[{}] Exchange WS failed: {e}", cfg.symbol);
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(30));
                }
            }
        };
        exch_ws.set_writev(false);
        exch_ws.set_auto_close(true);
        exch_ws.set_auto_pong(true);
        // Authenticate with API key — no REST login needed.
        let auth = json!({"type":"auth_key","api_key": robot_api_key()}).to_string();
        if exch_ws
            .write_frame(Frame::text(Payload::Owned(auth.into_bytes())))
            .await
            .is_err()
        {
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
            continue;
        }
        // Reset local book and state; cancel stale engine orders from last session.
        book.bids.clear();
        book.asks.clear();
        let mut state = QuoteState::Idle;
        let cancel_sym = json!({"type":"cancel_symbol","symbol":cfg.symbol}).to_string();
        let _ = exch_ws
            .write_frame(Frame::text(Payload::Owned(cancel_sym.into_bytes())))
            .await;

        // ── Connect Binance depth WS ─────────────────────────────────────────
        let stream = binance_stream();
        let binance_url = format!("{BINANCE_WS_BASE}/{stream}");
        let mut binance_ws = loop {
            match ws_connect_tls(&binance_url).await {
                Ok(ws) => break ws,
                Err(e) => {
                    warn!("[{}] Binance WS failed: {e}", cfg.symbol);
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
            }
        };
        binance_ws.set_auto_close(true);
        binance_ws.set_auto_pong(true);
        info!("[{}] Binance connected — dual-WS loop active", cfg.symbol);

        'conn: loop {
            tokio::select! {
                biased;

                // ── Exchange WS: inbound ─────────────────────────────────────
                frame = exch_ws.read_frame() => {
                    match frame {
                        Ok(f) if f.opcode == OpCode::Close => { warn!("[{}] Exchange WS closed", cfg.symbol); break 'conn; }
                        Err(e) => { warn!("[{}] Exchange WS error: {e}", cfg.symbol); break 'conn; }
                        Ok(f) if f.opcode == OpCode::Text => {
                            if let Ok(text) = std::str::from_utf8(&f.payload) {
                                let (cont, msg) = on_exch_msg(text, &mut book, &mut inv, &mut balance, &mut state, cfg, &mut order_counter);
                                if !cont { break 'conn; }
                                if let Some(m) = msg {
                                    if exch_ws.write_frame(Frame::text(Payload::Owned(m.into_bytes()))).await.is_err() {
                                        warn!("[{}] Exchange WS write error", cfg.symbol);
                                        break 'conn;
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }

                // ── Binance: depth inbound ───────────────────────────────────
                frame = binance_ws.read_frame() => {
                    match frame {
                        Ok(f) if f.opcode == OpCode::Close => { warn!("[{}] Binance WS closed", cfg.symbol); break 'conn; }
                        Err(e) => { warn!("[{}] Binance error: {e}", cfg.symbol); break 'conn; }
                        Ok(f) if f.opcode == OpCode::Text => {
                            if let Ok(text) = std::str::from_utf8(&f.payload) {
                                let msg = on_binance_depth(text, &mut book, &mut inv, &balance, &mut state, cfg, &mut order_counter);
                                if let Some(m) = msg {
                                    if exch_ws.write_frame(Frame::text(Payload::Owned(m.into_bytes()))).await.is_err() {
                                        warn!("[{}] Exchange WS write error", cfg.symbol);
                                        break 'conn;
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        if !book.is_empty() {
            warn!(
                "[{}] WS dropped with {} live quotes; will cancel on reconnect",
                cfg.symbol,
                book.all_ids().len()
            );
            book.bids.clear();
            book.asks.clear();
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
}

// ── Startup transfer ──────────────────────────────────────────────────────────

/// Move `MM_TRANSFER_ATOMS` (default 10,000 USDT) from the robot wallet into
/// its trading account once at startup. Connect errors, timeouts and 5xx
/// answers are retried with backoff and the same `client_transfer_id`, so the
/// market maker can start before the desk. A wallet already emptied by an
/// earlier run is only a warning; any other answer stops the market maker.
async fn transfer_to_trading() -> anyhow::Result<()> {
    let amount_atoms: i64 = match std::env::var("MM_TRANSFER_ATOMS") {
        Ok(v) => v.parse()?,
        Err(_) => 1_000_000_000_000,
    };
    let started = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    let client_transfer_id = format!("mm-{}", started.as_secs());
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;
    let retryable = |e: &reqwest::Error| e.is_connect() || e.is_timeout();
    let mut backoff = Duration::from_secs(1);
    let (status, text) = loop {
        let sent = http
            .post(format!("{}/api/transfers", exchange_url()))
            .header("X-API-KEY", robot_api_key())
            .json(&json!({
                "direction": "to_trading",
                "amount": lightning_domain::money::AmountAtoms::from_atoms(amount_atoms).to_decimal_string(),
                "client_transfer_id": client_transfer_id,
            }))
            .send()
            .await;
        let attempt = match sent {
            Ok(resp) => {
                let status = resp.status();
                resp.text().await.map(|text| (status, text))
            }
            Err(e) => Err(e),
        };
        match attempt {
            Ok((status, text)) if status.is_server_error() => {
                warn!("transfer {client_transfer_id}: {status} {text}; retrying in {backoff:?}");
            }
            Ok(answer) => break answer,
            Err(e) if retryable(&e) => {
                warn!("transfer {client_transfer_id}: {e}; retrying in {backoff:?}");
            }
            Err(e) => return Err(e.into()),
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(30));
    };
    if !status.is_success() {
        anyhow::bail!("transfer {client_transfer_id} failed: {status} {text}");
    }
    let body: Value = serde_json::from_str(&text)
        .map_err(|e| anyhow::anyhow!("transfer {client_transfer_id}: {e}: {status} {text}"))?;
    match body["status"].as_str() {
        Some("pending" | "done") => {
            info!("transfer {client_transfer_id}: {amount_atoms} atoms to the trading account");
        }
        Some("rejected") if body["reject_reason"] == "insufficient_funding" => {
            warn!(
                "transfer {client_transfer_id} rejected: wallet has too little; trading with what the account holds"
            );
        }
        _ => anyhow::bail!("transfer {client_transfer_id} failed: {status} {body}"),
    }
    Ok(())
}

// ── Main ──────────────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    info!(
        "LightningX Market Maker starting… api_key={}",
        robot_api_key()
    );
    transfer_to_trading().await?;

    let ws_url = exchange_ws_url();
    let handles: Vec<_> = SYMBOLS
        .iter()
        .map(|cfg| {
            let url = ws_url.clone();
            tokio::spawn(async move { run_symbol(cfg, url).await })
        })
        .collect();

    tokio::signal::ctrl_c().await?;
    info!("Shutting down…");
    for h in &handles {
        h.abort();
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    info!("Done.");
    Ok(())
}

#[cfg(test)]
mod tests;
