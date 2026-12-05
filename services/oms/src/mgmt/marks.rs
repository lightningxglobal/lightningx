//! Posted mark prices: `POST/GET /mgmt/v1/mark-prices`. The management
//! side validates each mark and hands it to worker 0, which applies it;
//! the answer does not wait for the worker. Marks live in memory only.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use lightning_domain::money::AmountAtoms;
use lightning_domain::symbol_rules::SymbolRules;
use lightning_transport::wire::persist_event::pack_str;
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::MgmtCommand;
use super::server::{Ctx, LOG_TARGET, error};

/// The worker that applies marks. The risk engine is shared by every
/// worker of the OMS, so one applies each mark once.
const MARK_WORKER: usize = 0;
const MAX_MARKS: usize = 64;
const MAX_SOURCE_LEN: usize = 64;
const DROP_WARN_EVERY: Duration = Duration::from_secs(1);

/// `MARK_STALE_MS`: a posted mark older than this is not fresh.
pub(crate) fn mark_stale_ms() -> u64 {
    env_or("MARK_STALE_MS", lightning_domain::risk::engine::DEFAULT_MARK_STALE_MS)
}

fn env_or(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

struct Posted {
    price_atoms: i64,
    ticks: i64,
    at: Instant,
    source: String,
    seq: u64,
}

#[derive(Default)]
struct Book {
    /// Last accepted seq per (source, symbol).
    seqs: HashMap<(String, [u8; 16]), u64>,
    /// Last accepted mark per symbol, from any source.
    last: HashMap<[u8; 16], Posted>,
    last_drop_warning: Option<Instant>,
}

pub(crate) struct Marks {
    /// The configured symbols (`SYMBOLS`); any other is unknown.
    symbols: Vec<String>,
    stale_after_ms: AtomicU64,
    max_jump_bps: i64,
    book: Mutex<Book>,
}

impl Marks {
    pub(crate) fn new(symbols: Vec<String>, stale_after: Duration, max_jump_bps: i64) -> Self {
        let stale_after_ms = AtomicU64::new(stale_after.as_millis() as u64);
        Self { symbols, stale_after_ms, max_jump_bps, book: Mutex::default() }
    }

    fn stale_after(&self) -> Duration {
        Duration::from_millis(self.stale_after_ms.load(Ordering::Relaxed))
    }

    /// Tests age marks by shrinking the threshold instead of racing a
    /// wall clock against slow HTTP round trips.
    #[cfg(test)]
    pub(crate) fn set_stale_after(&self, stale_after: Duration) {
        self.stale_after_ms.store(stale_after.as_millis() as u64, Ordering::Relaxed);
    }

    pub(crate) fn from_env() -> Self {
        let symbols = std::env::var("SYMBOLS")
            .unwrap_or_else(|_| "ETH_USDT,BTC_USDT,SOL_USDT".to_string())
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let jump = env_or("MARK_MAX_JUMP_BPS", 1000);
        Self::new(symbols, Duration::from_millis(mark_stale_ms()), jump as i64)
    }

    /// Every configured symbol has a posted mark younger than the stale
    /// threshold.
    pub(crate) fn all_fresh(&self) -> bool {
        let book = self.book.lock();
        self.symbols.iter().all(|symbol| {
            book.last.get(&pack_str::<16>(symbol)).is_some_and(|m| m.at.elapsed() <= self.stale_after())
        })
    }
}

#[derive(Deserialize)]
struct MarkBody {
    source: String,
    seq: u64,
    marks: Vec<MarkEntry>,
}

#[derive(Deserialize)]
struct MarkEntry {
    symbol: String,
    price_atoms: i64,
}

/// The mark's ticks and notional scale if it may be applied, otherwise
/// the reason it is ignored.
fn check(marks: &Marks, book: &Book, source: &str, seq: u64, entry: &MarkEntry) -> Result<(i64, i64), &'static str> {
    if !marks.symbols.iter().any(|s| *s == entry.symbol) {
        return Err("unknown_symbol");
    }
    let rules = SymbolRules::for_symbol(&entry.symbol);
    let ticks = rules
        .price_atoms_to_ticks(AmountAtoms::from_atoms(entry.price_atoms))
        .map_err(|_| "bad_price")?;
    let symbol = pack_str::<16>(&entry.symbol);
    if book.seqs.get(&(source.to_owned(), symbol)).is_some_and(|last| seq <= *last) {
        return Err("stale_seq");
    }
    // Against the last posted value, unless there is none or it is stale.
    if let Some(previous) = book.last.get(&symbol)
        && previous.at.elapsed() <= marks.stale_after()
    {
        let moved = (i128::from(entry.price_atoms) - i128::from(previous.price_atoms)).abs() * 10_000;
        if moved > i128::from(marks.max_jump_bps) * i128::from(previous.price_atoms) {
            return Err("out_of_band");
        }
    }
    Ok((ticks, rules.notional_scale))
}

pub(super) async fn post_marks(State(ctx): State<Arc<Ctx>>, body: Bytes) -> Response {
    let body: MarkBody = match serde_json::from_slice(&body) {
        Ok(body) => body,
        Err(e) => return error(StatusCode::BAD_REQUEST, &format!("malformed body: {e}")),
    };
    if body.source.is_empty() || body.source.len() > MAX_SOURCE_LEN {
        return error(StatusCode::BAD_REQUEST, "source must be 1 to 64 bytes");
    }
    if body.marks.is_empty() || body.marks.len() > MAX_MARKS {
        return error(StatusCode::BAD_REQUEST, "marks must hold 1 to 64 entries");
    }
    let marks = &ctx.marks;
    let mut accepted = 0;
    let mut ignored: Vec<Value> = Vec::new();
    let mut book = marks.book.lock();
    for entry in &body.marks {
        let (ticks, notional_scale) = match check(marks, &book, &body.source, body.seq, entry) {
            Ok(applied) => applied,
            Err(reason) => {
                ignored.push(json!({"symbol": entry.symbol, "reason": reason}));
                continue;
            }
        };
        let symbol = pack_str::<16>(&entry.symbol);
        let command = MgmtCommand::MarkPrice { symbol, price_ticks: ticks, notional_scale };
        if !ctx.dispatch.enqueue(MARK_WORKER, command) {
            // Dropped; the poster's next post carries a newer mark.
            let now = Instant::now();
            if book.last_drop_warning.is_none_or(|at| now.duration_since(at) >= DROP_WARN_EVERY) {
                book.last_drop_warning = Some(now);
                tracing::warn!(target: LOG_TARGET, symbol = %entry.symbol, "mark dropped: management queue full");
            }
            ignored.push(json!({"symbol": entry.symbol, "reason": "queue_full"}));
            continue;
        }
        book.seqs.insert((body.source.clone(), symbol), body.seq);
        let posted = Posted {
            price_atoms: entry.price_atoms,
            ticks,
            at: Instant::now(),
            source: body.source.clone(),
            seq: body.seq,
        };
        book.last.insert(symbol, posted);
        accepted += 1;
    }
    drop(book);
    if !ignored.is_empty() {
        tracing::info!(target: LOG_TARGET, source = %body.source, seq = body.seq, accepted, ignored = ?ignored, "marks partly ignored");
    }
    Json(json!({"accepted": accepted, "ignored": ignored})).into_response()
}

pub(super) async fn get_marks(State(ctx): State<Arc<Ctx>>) -> Json<Value> {
    let marks = &ctx.marks;
    let out: Vec<Value> = {
        let book = marks.book.lock();
        marks
            .symbols
            .iter()
            .filter_map(|symbol| {
                let m = book.last.get(&pack_str::<16>(symbol))?;
                let age = m.at.elapsed();
                Some(json!({
                    "symbol": symbol,
                    "price_atoms": m.price_atoms,
                    "ticks": m.ticks,
                    "age_ms": age.as_millis() as u64,
                    "source": m.source,
                    "seq": m.seq,
                    "fresh": age <= marks.stale_after(),
                }))
            })
            .collect()
    };
    Json(json!({"marks": out, "marks_fresh": marks.all_fresh()}))
}
