/// WebSocket SBE (binary) encoding for server→client messages.
///
/// All frames: `[msg_type: u8][payload bytes...]`
/// All multi-byte integers/floats are little-endian.

// ── Unicast message type constants ────────────────────────────────────────────
pub const AUTH_OK: u8 = 1;
pub const AUTH_ERROR: u8 = 2;
pub const ORDER_ACCEPTED: u8 = 3;
pub const ORDER_REJECTED: u8 = 4;
pub const ORDER_SUBMITTED: u8 = 5;
pub const ORDER_UPDATE: u8 = 6;
pub const CANCEL_SUBMITTED: u8 = 7;
pub const BALANCE_UPDATE: u8 = 8;
pub const POSITION_UPDATE: u8 = 9;
pub const CANCEL_ALL_OK: u8 = 10;
pub const BATCH_CANCEL_OK: u8 = 11;
pub const PONG_MSG: u8 = 12;
pub const ERROR_MSG: u8 = 13;
pub const ORDERS_PLACED: u8 = 14;
pub const ORDER_DEPTH_RESP: u8 = 15;
pub const TRADING_ACCOUNT_UPDATE: u8 = 16;
pub const PERP_POSITION_UPDATE: u8 = 17;
pub const PRIVATE_TRADE: u8 = 18;
pub const SUBSCRIPTION_ACK: u8 = 19;
pub const CANCEL_REJECTED: u8 = 25;

/// Private orders event: [type:u8][order_id:u64][reason:u8].
pub fn encode_cancel_rejected(order_id: u64, reason: OrderReason) -> Vec<u8> {
    let mut frame = Vec::with_capacity(10);
    frame.push(CANCEL_REJECTED);
    frame.extend_from_slice(&order_id.to_le_bytes());
    frame.push(reason.code());
    frame
}

// ── Broadcast message type constants ─────────────────────────────────────────
pub const TRADE_MSG: u8 = 20;
pub const DEPTH_MSG: u8 = 21;
pub const TICKER_MSG: u8 = 22;
pub const KLINE_MSG: u8 = 23;
pub const AGG_TRADE_MSG: u8 = 24;

use lightning_model::{ClientOrderId, OrderReason, OrderStatus};

/// PERP_POSITION_UPDATE = 17. A zero quantity removes the position.
/// Side uses the position codes: 0 = long, 1 = short.
pub struct PerpPositionUpdate {
    pub margin_mode: lightning_model::MarginKind,
    pub symbol: [u8; 16],
    pub side: u8,
    pub quantity_lots: i64,
    pub entry_price_ticks: i64,
    pub used_margin_atoms: i64,
    pub account_version: u64,
}

impl PerpPositionUpdate {
    pub fn encode(self) -> Vec<u8> {
        let mut frame = Vec::with_capacity(51);
        frame.push(PERP_POSITION_UPDATE);
        frame.extend_from_slice(&self.symbol);
        frame.push(self.side);
        frame.extend_from_slice(&self.quantity_lots.to_le_bytes());
        frame.extend_from_slice(&self.entry_price_ticks.to_le_bytes());
        frame.extend_from_slice(&self.used_margin_atoms.to_le_bytes());
        frame.extend_from_slice(&self.account_version.to_le_bytes());
        frame.push(self.margin_mode as u8);
        frame
    }
}

// ── Helper ───────────────────────────────────────────────────────────────────

/// Copy up to 8 ASCII bytes from `s` into a null-padded fixed array.
#[inline]
fn pack8(s: &str) -> [u8; 8] {
    let mut buf = [0u8; 8];
    let b = s.as_bytes();
    let n = b.len().min(8);
    buf[..n].copy_from_slice(&b[..n]);
    buf
}

// ── Encode functions ──────────────────────────────────────────────────────────

/// AUTH_OK = 1  [user_id: i64]  → 9 B
#[inline]
pub fn encode_auth_ok(user_id: i64) -> Vec<u8> {
    let mut v = Vec::with_capacity(9);
    v.push(AUTH_OK);
    v.extend_from_slice(&user_id.to_le_bytes());
    v
}

/// AUTH_ERROR = 2  [len: u8][reason_utf8 × len]  → 2+len
#[inline]
pub fn encode_auth_error(reason: &str) -> Vec<u8> {
    let b = reason.as_bytes();
    let len = b.len().min(255) as u8;
    let mut v = Vec::with_capacity(2 + len as usize);
    v.push(AUTH_ERROR);
    v.push(len);
    v.extend_from_slice(&b[..len as usize]);
    v
}

/// ORDER_ACCEPTED = 3
/// [order_id:u64][client_order_id:u64][price:f64][qty:f64][side:u8][_pad:7][symbol:u8×8][ts:u64]
/// → 57 B. `side` is a `Side` code (1 = buy, 2 = sell).
#[inline]
pub fn encode_order_accepted(
    order_id: u64,
    client_order_id: u64,
    price: f64,
    qty: f64,
    side: u8,
    symbol: &str,
    ts: u64,
) -> Vec<u8> {
    let mut v = Vec::with_capacity(57);
    v.push(ORDER_ACCEPTED);
    v.extend_from_slice(&order_id.to_le_bytes());
    v.extend_from_slice(&client_order_id.to_le_bytes());
    v.extend_from_slice(&price.to_le_bytes());
    v.extend_from_slice(&qty.to_le_bytes());
    v.push(side);
    v.extend_from_slice(&[0u8; 7]); // _pad
    v.extend_from_slice(&pack8(symbol));
    v.extend_from_slice(&ts.to_le_bytes());
    v
}

/// ORDER_REJECTED = 4 — an order refused before it got an order id (it has
/// no row). `[reason:u8][coid_len:u8][coid × coid_len]` → 3 + coid_len B.
/// `reason` is an `OrderReason` code; `coid_len` 0 = no client order id.
#[inline]
pub fn encode_order_rejected(
    reason: OrderReason,
    client_order_id: Option<&ClientOrderId>,
) -> Vec<u8> {
    let coid = client_order_id.map_or(&[][..], |c| c.as_bytes());
    let mut v = Vec::with_capacity(3 + coid.len());
    v.push(ORDER_REJECTED);
    v.push(reason.code());
    v.push(coid.len() as u8);
    v.extend_from_slice(coid);
    v
}

/// ORDER_SUBMITTED = 5  [order_id:u64][client_order_id:u64][ts:u64]  → 25 B
#[inline]
pub fn encode_order_submitted(order_id: u64, client_order_id: u64, ts: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity(25);
    v.push(ORDER_SUBMITTED);
    v.extend_from_slice(&order_id.to_le_bytes());
    v.extend_from_slice(&client_order_id.to_le_bytes());
    v.extend_from_slice(&ts.to_le_bytes());
    v
}

/// One order's state for an ORDER_UPDATE frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WsOrderUpdate {
    pub margin_mode: Option<lightning_model::MarginKind>,
    pub order_id: u64,
    pub status: OrderStatus,
    pub reason: Option<OrderReason>,
    pub client_order_id: Option<ClientOrderId>,
    /// Cumulative filled quantity.
    pub filled_qty: f64,
    /// Price of the fill this update reports (0 when it reports none).
    pub last_fill_price: f64,
    /// Unix milliseconds.
    pub ts_ms: u64,
    /// 0 until trade ids are carried.
    pub trade_id: u64,
}

/// Fixed part of an ORDER_UPDATE frame.
pub const ORDER_UPDATE_FIXED_LEN: usize = 49;
/// Longest ORDER_UPDATE frame (a 32-byte client order id).
pub const ORDER_UPDATE_MAX_LEN: usize = ORDER_UPDATE_FIXED_LEN + ClientOrderId::MAX_LEN;

/// ORDER_UPDATE = 6
/// [order_id:u64][status:u8][reason:u8][coid_len:u8][mode:u8][mode_version:u8][_pad:3][filled_qty:f64]
/// [last_fill_price:f64][ts_ms:u64][trade_id:u64][coid × coid_len]
/// → 49 + coid_len B. `status` is an `OrderStatus` code, `reason` an
/// `OrderReason` code (0 = none).
///
/// Writes into a caller-owned fixed buffer (no heap) and returns the frame
/// length: for dedicated threads.
#[inline]
pub fn encode_order_update_into(u: &WsOrderUpdate, buf: &mut [u8; ORDER_UPDATE_MAX_LEN]) -> usize {
    let coid = u.client_order_id.as_ref().map_or(&[][..], |c| c.as_bytes());
    buf[0] = ORDER_UPDATE;
    buf[1..9].copy_from_slice(&u.order_id.to_le_bytes());
    buf[9] = u.status.code();
    buf[10] = u.reason.map_or(0, |r| r.code());
    buf[11] = coid.len() as u8;
    buf[12] = u.margin_mode.map_or(0, |m| m as u8);
    buf[13] = u.margin_mode.is_some() as u8;
    buf[14..17].fill(0);
    buf[17..25].copy_from_slice(&u.filled_qty.to_le_bytes());
    buf[25..33].copy_from_slice(&u.last_fill_price.to_le_bytes());
    buf[33..41].copy_from_slice(&u.ts_ms.to_le_bytes());
    buf[41..49].copy_from_slice(&u.trade_id.to_le_bytes());
    buf[49..49 + coid.len()].copy_from_slice(coid);
    ORDER_UPDATE_FIXED_LEN + coid.len()
}

/// [`encode_order_update_into`] as an owned frame (tokio side).
#[inline]
pub fn encode_order_update(u: &WsOrderUpdate) -> Vec<u8> {
    let mut buf = [0u8; ORDER_UPDATE_MAX_LEN];
    let n = encode_order_update_into(u, &mut buf);
    buf[..n].to_vec()
}

/// CANCEL_SUBMITTED = 7  [order_id:u64][ts:u64]  → 17 B
#[inline]
pub fn encode_cancel_submitted(order_id: u64, ts: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity(17);
    v.push(CANCEL_SUBMITTED);
    v.extend_from_slice(&order_id.to_le_bytes());
    v.extend_from_slice(&ts.to_le_bytes());
    v
}

/// BALANCE_UPDATE = 8  [asset:u8×8][balance:f64][available:f64][frozen:f64]  → 33 B
#[inline]
pub fn encode_balance_update(asset: &str, balance: f64, available: f64, frozen: f64) -> Vec<u8> {
    let mut v = Vec::with_capacity(33);
    v.push(BALANCE_UPDATE);
    v.extend_from_slice(&pack8(asset));
    v.extend_from_slice(&balance.to_le_bytes());
    v.extend_from_slice(&available.to_le_bytes());
    v.extend_from_slice(&frozen.to_le_bytes());
    v
}

/// TRADING_ACCOUNT_UPDATE = 16  — the trading (margin) account in atoms,
/// with the fields of `GET /api/trading-account`; `status` is the
/// `RiskStatus` discriminant. After a fill or funding the values are the
/// account as stored, so `transferable` is indicative (it can exceed what
/// a transfer out allows until the next mark tick); the transfer re-checks.
/// [equity:i64][available:i64][used_margin:i64][order_margin:i64]
/// [unrealized_pnl:i64][transferable:i64][status:u8]  → 50 B
#[inline]
pub fn encode_trading_account_update(
    equity: i64,
    available: i64,
    used_margin: i64,
    order_margin: i64,
    unrealized_pnl: i64,
    transferable: i64,
    status: u8,
) -> Vec<u8> {
    let mut v = Vec::with_capacity(50);
    v.push(TRADING_ACCOUNT_UPDATE);
    for field in [
        equity,
        available,
        used_margin,
        order_margin,
        unrealized_pnl,
        transferable,
    ] {
        v.extend_from_slice(&field.to_le_bytes());
    }
    v.push(status);
    v
}

/// POSITION_UPDATE = 9  [symbol:u8×8][qty:f64][avg_price:f64]  → 25 B
#[inline]
pub fn encode_position_update(symbol: &str, qty: f64, avg_price: f64) -> Vec<u8> {
    let mut v = Vec::with_capacity(25);
    v.push(POSITION_UPDATE);
    v.extend_from_slice(&pack8(symbol));
    v.extend_from_slice(&qty.to_le_bytes());
    v.extend_from_slice(&avg_price.to_le_bytes());
    v
}

/// CANCEL_ALL_OK = 10  [cancelled:u32]  → 5 B
#[inline]
pub fn encode_cancel_all_ok(cancelled: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity(5);
    v.push(CANCEL_ALL_OK);
    v.extend_from_slice(&cancelled.to_le_bytes());
    v
}

/// BATCH_CANCEL_OK = 11. The five-byte prefix counts submitted cancels, not final outcomes.
#[inline]
pub fn encode_batch_cancel_ok(submitted: u32) -> Vec<u8> {
    encode_batch_cancel_result(submitted, &[])
}

/// Append zero-based u16 request indices rejected at OMS admission.
/// The frame length determines the count. No order status or owner is disclosed.
pub fn encode_batch_cancel_result(submitted: u32, rejected: &[u16]) -> Vec<u8> {
    let mut v = Vec::with_capacity(5 + 2 * rejected.len());
    v.push(BATCH_CANCEL_OK);
    v.extend_from_slice(&submitted.to_le_bytes());
    for index in rejected {
        v.extend_from_slice(&index.to_le_bytes());
    }
    v
}

/// PONG_MSG = 12  (empty payload)  → 1 B
#[inline]
pub fn encode_pong() -> Vec<u8> {
    vec![PONG_MSG]
}

/// ERROR_MSG = 13  [len:u8][message_utf8 × len]  → 2+len
#[inline]
pub fn encode_error(message: &str) -> Vec<u8> {
    let b = message.as_bytes();
    let len = b.len().min(255) as u8;
    let mut v = Vec::with_capacity(2 + len as usize);
    v.push(ERROR_MSG);
    v.push(len);
    v.extend_from_slice(&b[..len as usize]);
    v
}

/// ORDERS_PLACED = 14
/// [batch_id:u8×16][count:u16][_pad:6]
/// [[client_order_id:u64][order_id:u64][status:u8][reason:u8][_pad:6]] × count
///
/// One entry per order of the request, in request order. `results` is
/// (client_order_id, order_id, status, reason): `order_id` 0 for an order
/// refused before it got an id (status `rejected` with its reason).
#[inline]
pub fn encode_orders_placed(
    batch_id: &str,
    results: &[(u64, u64, OrderStatus, Option<OrderReason>)],
) -> Vec<u8> {
    let count = results.len().min(u16::MAX as usize) as u16;
    let header = 1 + 16 + 2 + 6; // type + batch_id + count + pad
    let per_entry = 8 + 8 + 1 + 1 + 6; // coid + oid + status + reason + pad
    let cap = header + per_entry * count as usize;
    let mut v = Vec::with_capacity(cap);
    v.push(ORDERS_PLACED);
    // batch_id: 16 bytes null-padded
    let mut bid = [0u8; 16];
    let bb = batch_id.as_bytes();
    let n = bb.len().min(16);
    bid[..n].copy_from_slice(&bb[..n]);
    v.extend_from_slice(&bid);
    v.extend_from_slice(&count.to_le_bytes());
    v.extend_from_slice(&[0u8; 6]); // _pad
    for &(coid, oid, status, reason) in &results[..count as usize] {
        v.extend_from_slice(&coid.to_le_bytes());
        v.extend_from_slice(&oid.to_le_bytes());
        v.push(status.code());
        v.push(reason.map_or(0, |r| r.code()));
        v.extend_from_slice(&[0u8; 6]); // _pad
    }
    v
}

/// ORDER_DEPTH_RESP = 15
/// [ts:u64][symbol:u8×8][num_bids:u16][num_asks:u16][_pad:4]
/// [[price:f64][qty:f64]]×(nb+na)
#[inline]
pub fn encode_order_depth_resp(
    ts: u64,
    symbol: &str,
    bids: &[(f64, f64)],
    asks: &[(f64, f64)],
) -> Vec<u8> {
    let nb = bids.len().min(u16::MAX as usize) as u16;
    let na = asks.len().min(u16::MAX as usize) as u16;
    let header = 1 + 8 + 8 + 2 + 2 + 4; // type + ts + symbol + nb + na + pad
    let cap = header + 16 * (nb + na) as usize;
    let mut v = Vec::with_capacity(cap);
    v.push(ORDER_DEPTH_RESP);
    v.extend_from_slice(&ts.to_le_bytes());
    v.extend_from_slice(&pack8(symbol));
    v.extend_from_slice(&nb.to_le_bytes());
    v.extend_from_slice(&na.to_le_bytes());
    v.extend_from_slice(&[0u8; 4]); // _pad
    for &(p, q) in &bids[..nb as usize] {
        v.extend_from_slice(&p.to_le_bytes());
        v.extend_from_slice(&q.to_le_bytes());
    }
    for &(p, q) in &asks[..na as usize] {
        v.extend_from_slice(&p.to_le_bytes());
        v.extend_from_slice(&q.to_le_bytes());
    }
    v
}

/// TRADE_MSG = 20
/// [price:f64][qty:f64][side:u8][_pad:7][ts:u64][symbol:u8×8][trade_id:u64]  → 49 B
/// side: taker Side code, 1=Buy, 2=Sell. `trade_id`: the engine's per-symbol
/// trade id (0 = unknown, e.g. one frame summing several trades).
#[inline]
pub fn encode_trade(
    price: f64,
    qty: f64,
    side: u8,
    ts: u64,
    symbol: &str,
    trade_id: u64,
) -> Vec<u8> {
    let mut v = Vec::with_capacity(49);
    v.push(TRADE_MSG);
    v.extend_from_slice(&price.to_le_bytes());
    v.extend_from_slice(&qty.to_le_bytes());
    v.push(side);
    v.extend_from_slice(&[0u8; 7]); // _pad
    v.extend_from_slice(&ts.to_le_bytes());
    v.extend_from_slice(&pack8(symbol));
    v.extend_from_slice(&trade_id.to_le_bytes());
    v
}

/// DEPTH_MSG = 21
/// [ts:u64][symbol:u8×8][num_bids:u16][num_asks:u16][_pad:4]
/// [[price:f64][qty:f64]]×(nb+na)
#[inline]
pub fn encode_depth(ts: u64, symbol: &str, bids: &[(f64, f64)], asks: &[(f64, f64)]) -> Vec<u8> {
    let nb = bids.len().min(u16::MAX as usize) as u16;
    let na = asks.len().min(u16::MAX as usize) as u16;
    let header = 1 + 8 + 8 + 2 + 2 + 4;
    let cap = header + 16 * (nb + na) as usize;
    let mut v = Vec::with_capacity(cap);
    v.push(DEPTH_MSG);
    v.extend_from_slice(&ts.to_le_bytes());
    v.extend_from_slice(&pack8(symbol));
    v.extend_from_slice(&nb.to_le_bytes());
    v.extend_from_slice(&na.to_le_bytes());
    v.extend_from_slice(&[0u8; 4]); // _pad
    for &(p, q) in &bids[..nb as usize] {
        v.extend_from_slice(&p.to_le_bytes());
        v.extend_from_slice(&q.to_le_bytes());
    }
    for &(p, q) in &asks[..na as usize] {
        v.extend_from_slice(&p.to_le_bytes());
        v.extend_from_slice(&q.to_le_bytes());
    }
    v
}

/// TICKER_MSG = 22
/// [symbol:u8×8][last:f64][change:f64][high:f64][low:f64][volume:f64]  → 49 B
#[inline]
pub fn encode_ticker(
    symbol: &str,
    last: f64,
    change: f64,
    high: f64,
    low: f64,
    volume: f64,
) -> Vec<u8> {
    let mut v = Vec::with_capacity(57);
    v.push(TICKER_MSG);
    v.extend_from_slice(&pack8(symbol));
    v.extend_from_slice(&last.to_le_bytes());
    v.extend_from_slice(&change.to_le_bytes());
    v.extend_from_slice(&high.to_le_bytes());
    v.extend_from_slice(&low.to_le_bytes());
    v.extend_from_slice(&volume.to_le_bytes());
    v
}

/// Public ticker extends the 49-byte prefix with quote turnover at offset 49.
pub fn encode_ticker_with_quote(
    symbol: &str,
    last: f64,
    change: f64,
    high: f64,
    low: f64,
    volume: f64,
    quote_volume: f64,
) -> Vec<u8> {
    let mut frame = encode_ticker(symbol, last, change, high, low, volume);
    frame.extend_from_slice(&quote_volume.to_le_bytes());
    frame
}

/// KLINE_MSG = 23
/// [symbol:u8×8][interval:u8][_pad:7][time:u64][open:f64][high:f64][low:f64][close:f64][volume:f64]
/// → 73 B
#[inline]
pub fn encode_kline(
    symbol: &str,
    interval: u8,
    time: u64,
    open: f64,
    high: f64,
    low: f64,
    close: f64,
    volume: f64,
) -> Vec<u8> {
    let mut v = Vec::with_capacity(73);
    v.push(KLINE_MSG);
    v.extend_from_slice(&pack8(symbol));
    v.push(interval);
    v.extend_from_slice(&[0u8; 7]); // _pad
    v.extend_from_slice(&time.to_le_bytes());
    v.extend_from_slice(&open.to_le_bytes());
    v.extend_from_slice(&high.to_le_bytes());
    v.extend_from_slice(&low.to_le_bytes());
    v.extend_from_slice(&close.to_le_bytes());
    v.extend_from_slice(&volume.to_le_bytes());
    v
}

/// AGG_TRADE_MSG = 24
/// [symbol:u8×8][interval:u8][_pad:7][time:u64][open:f64][high:f64][low:f64][close:f64]
/// [volume:f64][trade_count:u32][_pad2:4]  → 77 B
#[inline]
pub fn encode_agg_trade(
    symbol: &str,
    interval: u8,
    time: u64,
    open: f64,
    high: f64,
    low: f64,
    close: f64,
    volume: f64,
    trade_count: u32,
) -> Vec<u8> {
    let mut v = Vec::with_capacity(77);
    v.push(AGG_TRADE_MSG);
    v.extend_from_slice(&pack8(symbol));
    v.push(interval);
    v.extend_from_slice(&[0u8; 7]); // _pad
    v.extend_from_slice(&time.to_le_bytes());
    v.extend_from_slice(&open.to_le_bytes());
    v.extend_from_slice(&high.to_le_bytes());
    v.extend_from_slice(&low.to_le_bytes());
    v.extend_from_slice(&close.to_le_bytes());
    v.extend_from_slice(&volume.to_le_bytes());
    v.extend_from_slice(&trade_count.to_le_bytes());
    v.extend_from_slice(&[0u8; 4]); // _pad2
    v
}

// ── Decode functions (for pressure_client) ────────────────────────────────────

/// Returns the message type byte, or None if the buffer is empty.
#[inline]
pub fn decode_msg_type(buf: &[u8]) -> Option<u8> {
    buf.first().copied()
}

/// Decode ORDER_UPDATE = 6. `None` for a short or malformed frame, an
/// unknown status or reason code, or an invalid client order id.
pub fn decode_order_update(buf: &[u8]) -> Option<WsOrderUpdate> {
    if buf.len() < ORDER_UPDATE_FIXED_LEN || buf[0] != ORDER_UPDATE {
        return None;
    }
    let u64_at = |at: usize| buf[at..at + 8].try_into().ok().map(u64::from_le_bytes);
    let f64_at = |at: usize| buf[at..at + 8].try_into().ok().map(f64::from_le_bytes);
    let status = OrderStatus::from_code(buf[9])?;
    let reason = match buf[10] {
        0 => None,
        code => Some(OrderReason::from_code(code)?),
    };
    let coid_len = usize::from(buf[11]);
    let coid = buf.get(ORDER_UPDATE_FIXED_LEN..ORDER_UPDATE_FIXED_LEN + coid_len)?;
    let client_order_id = match coid_len {
        0 => None,
        _ => Some(ClientOrderId::parse(std::str::from_utf8(coid).ok()?).ok()?),
    };
    Some(WsOrderUpdate {
        margin_mode: match (buf[12], buf[13]) {
            (0, 0) => None,
            (code, 1) => Some(lightning_model::MarginKind::from_code(code)?),
            _ => return None,
        },
        order_id: u64_at(1)?,
        status,
        reason,
        client_order_id,
        filled_qty: f64_at(17)?,
        last_fill_price: f64_at(25)?,
        ts_ms: u64_at(33)?,
        trade_id: u64_at(41)?,
    })
}

/// Decode TRADING_ACCOUNT_UPDATE = 16
/// Returns (equity, available, used_margin, order_margin, unrealized_pnl,
/// transferable, status)
pub fn decode_trading_account_update(buf: &[u8]) -> Option<(i64, i64, i64, i64, i64, i64, u8)> {
    if buf.len() < 50 || buf[0] != TRADING_ACCOUNT_UPDATE {
        return None;
    }
    let field = |at: usize| buf[at..at + 8].try_into().ok().map(i64::from_le_bytes);
    Some((
        field(1)?,
        field(9)?,
        field(17)?,
        field(25)?,
        field(33)?,
        field(41)?,
        buf[49],
    ))
}

/// Decode ORDER_ACCEPTED = 3
/// Returns (order_id, client_order_id)
pub fn decode_order_accepted(buf: &[u8]) -> Option<(u64, u64)> {
    // 1 + 8 + 8 + ... = at least 17
    if buf.len() < 17 || buf[0] != ORDER_ACCEPTED {
        return None;
    }
    let order_id = u64::from_le_bytes(buf[1..9].try_into().ok()?);
    let client_order_id = u64::from_le_bytes(buf[9..17].try_into().ok()?);
    Some((order_id, client_order_id))
}

/// Decode ORDER_REJECTED = 4. Returns (reason, client_order_id); `None`
/// for a short frame, an unknown reason or an invalid client order id.
pub fn decode_order_rejected(buf: &[u8]) -> Option<(OrderReason, Option<ClientOrderId>)> {
    if buf.len() < 3 || buf[0] != ORDER_REJECTED {
        return None;
    }
    let reason = OrderReason::from_code(buf[1])?;
    let len = usize::from(buf[2]);
    let coid = buf.get(3..3 + len)?;
    let client_order_id = match len {
        0 => None,
        _ => Some(ClientOrderId::parse(std::str::from_utf8(coid).ok()?).ok()?),
    };
    Some((reason, client_order_id))
}

/// Decode ORDER_SUBMITTED = 5
/// Returns (order_id, client_order_id, ts)
pub fn decode_order_submitted(buf: &[u8]) -> Option<(u64, u64, u64)> {
    // 1 + 8 + 8 + 8 = 25
    if buf.len() < 25 || buf[0] != ORDER_SUBMITTED {
        return None;
    }
    let order_id = u64::from_le_bytes(buf[1..9].try_into().ok()?);
    let client_order_id = u64::from_le_bytes(buf[9..17].try_into().ok()?);
    let ts = u64::from_le_bytes(buf[17..25].try_into().ok()?);
    Some((order_id, client_order_id, ts))
}

/// Extract symbol bytes from a DEPTH_MSG frame (bytes [9..17]).
pub fn decode_symbol_from_depth(buf: &[u8]) -> Option<&[u8]> {
    if buf.len() >= 17 && buf[0] == DEPTH_MSG {
        Some(&buf[9..17])
    } else {
        None
    }
}

/// Extract symbol bytes from a TRADE_MSG frame (bytes [33..41]).
pub fn decode_symbol_from_trade(buf: &[u8]) -> Option<&[u8]> {
    // TRADE_MSG: [type:1][price:8][qty:8][side:1][_pad:7][ts:8][symbol:8][trade_id:8]
    if buf.len() >= 41 && buf[0] == TRADE_MSG {
        Some(&buf[33..41])
    } else {
        None
    }
}

/// Extract symbol bytes from a TICKER_MSG frame (bytes [1..9]).
pub fn decode_symbol_from_ticker(buf: &[u8]) -> Option<&[u8]> {
    if buf.len() >= 9 && buf[0] == TICKER_MSG {
        Some(&buf[1..9])
    } else {
        None
    }
}

/// Extract symbol bytes from a KLINE_MSG frame (bytes [1..9]).
pub fn decode_symbol_from_kline(buf: &[u8]) -> Option<&[u8]> {
    if buf.len() >= 9 && buf[0] == KLINE_MSG {
        Some(&buf[1..9])
    } else {
        None
    }
}

/// Extract symbol bytes from an AGG_TRADE_MSG frame (bytes [1..9]).
pub fn decode_symbol_from_agg_trade(buf: &[u8]) -> Option<&[u8]> {
    if buf.len() >= 9 && buf[0] == AGG_TRADE_MSG {
        Some(&buf[1..9])
    } else {
        None
    }
}

/// Convert a null-padded 8-byte symbol field to a &str.
pub fn sym8_to_str(sym: &[u8]) -> &str {
    let end = sym.iter().position(|&b| b == 0).unwrap_or(sym.len());
    std::str::from_utf8(&sym[..end]).unwrap_or("")
}

// ── REST decode helpers ───────────────────────────────────────────────────────

/// Decode a DEPTH_MSG frame into a `serde_json::Value` for REST responses.
/// Returns `{"symbol":..., "bids":[[p,q],...], "asks":[[p,q],...], "ts":...}`.
pub fn decode_depth_for_rest(buf: &[u8]) -> Option<serde_json::Value> {
    // header: type(1) + ts(8) + symbol(8) + nb(2) + na(2) + pad(4) = 25
    if buf.len() < 25 || buf[0] != DEPTH_MSG {
        return None;
    }
    let ts = u64::from_le_bytes(buf[1..9].try_into().ok()?);
    let symbol = sym8_to_str(&buf[9..17]).to_owned();
    let nb = u16::from_le_bytes(buf[17..19].try_into().ok()?) as usize;
    let na = u16::from_le_bytes(buf[19..21].try_into().ok()?) as usize;
    let expected = 25 + (nb + na) * 16;
    if buf.len() < expected {
        return None;
    }
    let mut off = 25usize;
    let mut bids = Vec::with_capacity(nb);
    for _ in 0..nb {
        let p = f64::from_le_bytes(buf[off..off + 8].try_into().ok()?);
        let q = f64::from_le_bytes(buf[off + 8..off + 16].try_into().ok()?);
        bids.push(serde_json::json!([p, q]));
        off += 16;
    }
    let mut asks = Vec::with_capacity(na);
    for _ in 0..na {
        let p = f64::from_le_bytes(buf[off..off + 8].try_into().ok()?);
        let q = f64::from_le_bytes(buf[off + 8..off + 16].try_into().ok()?);
        asks.push(serde_json::json!([p, q]));
        off += 16;
    }
    Some(serde_json::json!({ "symbol": symbol, "bids": bids, "asks": asks, "ts": ts }))
}

/// Decode a TICKER_MSG frame into a `serde_json::Value` for REST responses.
/// Returns `{"symbol":..., "last":..., "change":..., "high":..., "low":..., "volume":...}`.
pub fn decode_ticker_for_rest(buf: &[u8]) -> Option<serde_json::Value> {
    // type(1) + symbol(8) + last(8) + change(8) + high(8) + low(8) + volume(8) = 49
    if buf.len() < 49 || buf[0] != TICKER_MSG {
        return None;
    }
    let symbol = sym8_to_str(&buf[1..9]).to_owned();
    let last = f64::from_le_bytes(buf[9..17].try_into().ok()?);
    let change = f64::from_le_bytes(buf[17..25].try_into().ok()?);
    let high = f64::from_le_bytes(buf[25..33].try_into().ok()?);
    let low = f64::from_le_bytes(buf[33..41].try_into().ok()?);
    let volume = f64::from_le_bytes(buf[41..49].try_into().ok()?);
    let quote_volume = buf.get(49..57).map(|b| f64::from_le_bytes(b.try_into().unwrap()));
    Some(
        serde_json::json!({ "symbol": symbol, "last": last, "change": change,
                             "high": high, "low": low, "volume": volume, "quote_volume": quote_volume }),
    )
}

/// Return the best bid or best ask price from a DEPTH_MSG frame.
/// `want_ask = true` → first ask price; `false` → first bid price.
pub fn decode_best_price(buf: &[u8], want_ask: bool) -> Option<f64> {
    if buf.len() < 25 || buf[0] != DEPTH_MSG {
        return None;
    }
    let nb = u16::from_le_bytes(buf[17..19].try_into().ok()?) as usize;
    let na = u16::from_le_bytes(buf[19..21].try_into().ok()?) as usize;
    if want_ask {
        // asks start after the bid levels
        let off = 25 + nb * 16;
        if na == 0 || buf.len() < off + 8 {
            return None;
        }
        Some(f64::from_le_bytes(buf[off..off + 8].try_into().ok()?))
    } else {
        // first bid is right after the header
        if nb == 0 || buf.len() < 33 {
            return None;
        }
        Some(f64::from_le_bytes(buf[25..33].try_into().ok()?))
    }
}

/// Return `(best_price, protection_price)` for a market order whose requested
/// quantity is fully covered by this depth snapshot. The protection price is
/// the last level needed to fill the order and can be sent to the engine as an
/// IOC limit, preventing execution beyond the notional used by pre-trade risk.
pub fn decode_market_price_band(
    buf: &[u8],
    want_ask: bool,
    requested_qty: f64,
) -> Option<(f64, f64)> {
    if requested_qty <= 0.0 || !requested_qty.is_finite() {
        return None;
    }
    if buf.len() < 25 || buf[0] != DEPTH_MSG {
        return None;
    }
    let nb = u16::from_le_bytes(buf[17..19].try_into().ok()?) as usize;
    let na = u16::from_le_bytes(buf[19..21].try_into().ok()?) as usize;
    let count = if want_ask { na } else { nb };
    let mut off = if want_ask { 25 + nb * 16 } else { 25 };
    if count == 0 || buf.len() < off + count * 16 {
        return None;
    }

    let best = f64::from_le_bytes(buf[off..off + 8].try_into().ok()?);
    let mut remaining = requested_qty;
    for _ in 0..count {
        let price = f64::from_le_bytes(buf[off..off + 8].try_into().ok()?);
        let qty = f64::from_le_bytes(buf[off + 8..off + 16].try_into().ok()?);
        if price <= 0.0 || !price.is_finite() || qty <= 0.0 || !qty.is_finite() {
            return None;
        }
        remaining -= qty;
        if remaining <= 1e-12 {
            return Some((best, price));
        }
        off += 16;
    }
    None
}

// ── Client→Server binary message types (50+) ────────────────────────────────
// Text frames (JSON) remain supported for auth/subscribe/etc.
// Binary frames use these msg_type values for hot-path trading commands.

pub const CLIENT_PLACE_ORDER: u8 = 53;
pub const CLIENT_CANCEL_ORDER: u8 = 51;
pub const CLIENT_PING: u8 = 52;

/// Encode a client PlaceOrder binary frame (37 bytes).
/// Layout: [msg_type:1][coid:u64][symbol:u8×8][side:u8][tif:u8][margin_mode:u8][reduce_only:u8][price_ticks:i64][quantity_lots:i64]
/// price_ticks: integer price in symbol tick units; 0 = market order
/// quantity_lots: integer quantity in symbol lot units
/// side: a `Side` code (1 = buy, 2 = sell)
/// tif:  a `TimeInForce` code (1 = gtc, 2 = ioc, 3 = fok, 4 = post_only)
/// coid: the client order id as a decimal number; 0 = none
/// Any other side or tif byte (0 included) is refused with `invalid_side` /
/// `invalid_order_type`.
#[inline]
pub fn encode_client_place_order(
    coid: u64,
    symbol: &str,
    side: u8,
    tif: u8,
    price_ticks: i64,
    quantity_lots: i64,
    mode: lightning_model::MarginKind,
    reduce_only: bool,
) -> [u8; 37] {
    let mut buf = [0u8; 37];
    buf[0] = CLIENT_PLACE_ORDER;
    buf[1..9].copy_from_slice(&coid.to_le_bytes());
    let sym = pack8(symbol);
    buf[9..17].copy_from_slice(&sym);
    buf[17] = side;
    buf[18] = tif;
    buf[19] = mode as u8;
    buf[20] = u8::from(reduce_only);
    buf[21..29].copy_from_slice(&price_ticks.to_le_bytes());
    buf[29..37].copy_from_slice(&quantity_lots.to_le_bytes());
    buf
}

/// Decode a client PlaceOrder binary frame.
/// Returns (coid, symbol_bytes[8], side, tif, price_ticks, quantity_lots, mode, reduce_only) or None if malformed.
#[inline]
pub fn decode_client_place_order(buf: &[u8]) -> Option<(u64, [u8; 8], u8, u8, i64, i64, u8, u8)> {
    if buf.len() != 37 || buf[0] != CLIENT_PLACE_ORDER {
        return None;
    }
    let coid = u64::from_le_bytes(buf[1..9].try_into().ok()?);
    let sym: [u8; 8] = buf[9..17].try_into().ok()?;
    let side = buf[17];
    let tif = buf[18];
    let price_ticks = i64::from_le_bytes(buf[21..29].try_into().ok()?);
    let quantity_lots = i64::from_le_bytes(buf[29..37].try_into().ok()?);
    Some((coid, sym, side, tif, price_ticks, quantity_lots, buf[19], buf[20]))
}

/// Encode a client CancelOrder binary frame (9 bytes).
/// Layout: [msg_type:1][order_id:i64]
#[inline]
pub fn encode_client_cancel_order(order_id: i64) -> [u8; 9] {
    let mut buf = [0u8; 9];
    buf[0] = CLIENT_CANCEL_ORDER;
    buf[1..9].copy_from_slice(&order_id.to_le_bytes());
    buf
}

/// Decode a client CancelOrder binary frame. Returns order_id or None if malformed.
#[inline]
pub fn decode_client_cancel_order(buf: &[u8]) -> Option<i64> {
    if buf.len() < 9 || buf[0] != CLIENT_CANCEL_ORDER {
        return None;
    }
    Some(i64::from_le_bytes(buf[1..9].try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trade_msg_appends_trade_id() {
        let buf = encode_trade(
            65_000.5,
            0.25,
            2,
            1_700_000_000_000_000,
            "BTC_USDT",
            0x0102_0304_0506_0708,
        );
        assert_eq!(buf.len(), 49);
        assert_eq!(buf[0], TRADE_MSG);
        assert_eq!(f64::from_le_bytes(buf[1..9].try_into().unwrap()), 65_000.5);
        assert_eq!(f64::from_le_bytes(buf[9..17].try_into().unwrap()), 0.25);
        assert_eq!(buf[17], 2);
        assert_eq!(
            u64::from_le_bytes(buf[25..33].try_into().unwrap()),
            1_700_000_000_000_000
        );
        assert_eq!(decode_symbol_from_trade(&buf), Some(&buf[33..41]));
        assert_eq!(sym8_to_str(&buf[33..41]), "BTC_USDT");
        assert_eq!(
            u64::from_le_bytes(buf[41..49].try_into().unwrap()),
            0x0102_0304_0506_0708
        );
    }

    #[test]
    fn trading_account_update_layout_and_roundtrip() {
        let buf = encode_trading_account_update(-1, 2, 3, 4, -5, 6, 2);
        assert_eq!(buf.len(), 50);
        assert_eq!(buf[0], TRADING_ACCOUNT_UPDATE);
        let field = |at: usize| i64::from_le_bytes(buf[at..at + 8].try_into().unwrap());
        assert_eq!([1, 9, 17, 25, 33, 41].map(field), [-1, 2, 3, 4, -5, 6]);
        assert_eq!(buf[49], 2);
        assert_eq!(
            decode_trading_account_update(&buf),
            Some((-1, 2, 3, 4, -5, 6, 2))
        );
        assert_eq!(decode_trading_account_update(&buf[..49]), None);
        assert_eq!(decode_trading_account_update(&encode_pong()), None);
    }

    #[test]
    fn client_place_order_integer_roundtrip() {
        // BTC_USDT: price=65000.00 → 6_500_000 ticks (tick=0.01)
        //           qty=0.001     → 1_000 lots     (step=1e-6)
        let price_ticks: i64 = 6_500_000;
        let quantity_lots: i64 = 1_000;
        let buf = encode_client_place_order(42, "BTC_USDT", 1, 1, price_ticks, quantity_lots, lightning_model::MarginKind::Cross, false);
        assert_eq!(buf.len(), 37);
        assert_eq!(buf[0], CLIENT_PLACE_ORDER);
        let (coid, sym, side, tif, pt, ql, ..) = decode_client_place_order(&buf).unwrap();
        assert_eq!(coid, 42);
        assert_eq!(sym8_to_str(&sym), "BTC_USDT");
        assert_eq!(side, 1);
        assert_eq!(tif, 1);
        assert_eq!(pt, price_ticks);
        assert_eq!(ql, quantity_lots);
    }

    #[test]
    fn client_place_order_market_has_zero_ticks() {
        // Market order: price_ticks=0
        let buf = encode_client_place_order(99, "ETH_USDT", 2, 2, 0, 500, lightning_model::MarginKind::Cross, false);
        let (_, _, _, tif, pt, ql, ..) = decode_client_place_order(&buf).unwrap();
        assert_eq!(tif, 2); // IOC
        assert_eq!(pt, 0); // market order
        assert_eq!(ql, 500);
    }

    /// The side and tif bytes are model codes; 0 is no code at all.
    #[test]
    fn client_place_order_uses_model_codes() {
        use lightning_model::{Side, TimeInForce};
        let buf = encode_client_place_order(
            7,
            "BTC_USDT",
            Side::Sell.code(),
            TimeInForce::PostOnly.code(),
            1,
            1, lightning_model::MarginKind::Cross, false);
        assert_eq!((buf[17], buf[18]), (2, 4));
        let (_, _, side, tif, _, _, ..) = decode_client_place_order(&buf).unwrap();
        assert_eq!(
            (Side::from_code(side), TimeInForce::from_code(tif)),
            (Some(Side::Sell), Some(TimeInForce::PostOnly))
        );
        let zero = encode_client_place_order(7, "BTC_USDT", 0, 0, 1, 1, lightning_model::MarginKind::Cross, false);
        let (_, _, side, tif, _, _, ..) = decode_client_place_order(&zero).unwrap();
        assert_eq!(
            (Side::from_code(side), TimeInForce::from_code(tif)),
            (None, None)
        );
    }

    #[test]
    fn order_update_roundtrip_with_coid_and_reason() {
        let update = WsOrderUpdate {
            margin_mode: Some(lightning_model::MarginKind::Isolated),
            order_id: 0x0102_0304_0506_0708,
            status: OrderStatus::Canceled,
            reason: Some(OrderReason::IocRemainder),
            client_order_id: Some(ClientOrderId::parse("abc").unwrap()),
            filled_qty: 0.25,
            last_fill_price: 50_000.5,
            ts_ms: 1_700_000_000_123,
            trade_id: 9,
        };
        let buf = encode_order_update(&update);
        assert_eq!(buf.len(), 52);
        assert_eq!(buf[0], ORDER_UPDATE);
        assert_eq!(&buf[1..9], &0x0102_0304_0506_0708u64.to_le_bytes());
        assert_eq!((buf[9], buf[10], buf[11]), (5, 3, 3));
        assert_eq!(&buf[12..17], &[2, 1, 0, 0, 0]);
        let mut other = buf.clone();
        for (mode, version) in [(0, 1), (3, 1), (1, 0), (2, 2)] {
            other[12] = mode;
            other[13] = version;
            assert_eq!(decode_order_update(&other), None);
        }
        other[12..14].fill(0);
        assert_eq!(decode_order_update(&other).unwrap().margin_mode, None);
        assert_eq!(&buf[17..25], &0.25f64.to_le_bytes());
        assert_eq!(&buf[25..33], &50_000.5f64.to_le_bytes());
        assert_eq!(&buf[33..41], &1_700_000_000_123u64.to_le_bytes());
        assert_eq!(&buf[41..49], &9u64.to_le_bytes());
        assert_eq!(&buf[49..], b"abc");
        assert_eq!(decode_order_update(&buf), Some(update));

        // No client order id, no reason: the fixed 49 bytes.
        let plain = WsOrderUpdate {
            reason: None,
            client_order_id: None,
            status: OrderStatus::Open,
            ..update
        };
        let buf = encode_order_update(&plain);
        assert_eq!((buf.len(), buf[9], buf[10], buf[11]), (49, 2, 0, 0));
        assert_eq!(decode_order_update(&buf), Some(plain));
        // Truncated id bytes and unknown codes do not decode.
        assert_eq!(
            decode_order_update(&encode_order_update(&update)[..51]),
            None
        );
        let mut bad = encode_order_update(&plain);
        bad[9] = 0;
        assert_eq!(decode_order_update(&bad), None);
    }

    #[test]
    fn order_rejected_layout() {
        let coid = ClientOrderId::parse("k-1").unwrap();
        let buf = encode_order_rejected(OrderReason::InvalidClientOrderId, Some(&coid));
        assert_eq!(buf, [ORDER_REJECTED, 29, 3, b'k', b'-', b'1']);
        assert_eq!(
            decode_order_rejected(&buf),
            Some((OrderReason::InvalidClientOrderId, Some(coid)))
        );
        let bare = encode_order_rejected(OrderReason::InsufficientMargin, None);
        assert_eq!(bare, [ORDER_REJECTED, 31, 0]);
        assert_eq!(
            decode_order_rejected(&bare),
            Some((OrderReason::InsufficientMargin, None))
        );
        assert_eq!(decode_order_rejected(&buf[..5]), None);
        assert_eq!(decode_order_rejected(&[ORDER_REJECTED, 0, 0]), None);
    }

    #[test]
    fn orders_placed_carries_reason() {
        let buf = encode_orders_placed(
            "b1",
            &[
                (11, 11, OrderStatus::Pending, None),
                (
                    0,
                    0,
                    OrderStatus::Rejected,
                    Some(OrderReason::InsufficientMargin),
                ),
            ],
        );
        assert_eq!(buf.len(), 25 + 2 * 24, "entry size unchanged");
        assert_eq!(&buf[1..3], b"b1");
        assert_eq!(&buf[17..19], &2u16.to_le_bytes());
        let first = &buf[25..49];
        assert_eq!(&first[..8], &11u64.to_le_bytes());
        assert_eq!(&first[8..16], &11u64.to_le_bytes());
        assert_eq!((first[16], first[17]), (1, 0));
        let second = &buf[49..73];
        assert_eq!(&second[8..16], &0u64.to_le_bytes());
        assert_eq!((second[16], second[17]), (6, 31));
        assert_eq!(&second[18..], &[0; 6]);
    }

    #[test]
    fn client_place_order_rejects_short_buffer() {
        let buf = [CLIENT_PLACE_ORDER; 10]; // too short
        assert!(decode_client_place_order(&buf).is_none());
    }

    #[test]
    fn market_price_band_requires_enough_depth_on_both_sides() {
        let buf = encode_depth(
            1,
            "BTC_USDT",
            &[(100.0, 1.0), (99.0, 2.0)],
            &[(101.0, 1.5), (102.0, 2.0)],
        );
        assert_eq!(
            decode_market_price_band(&buf, true, 2.0),
            Some((101.0, 102.0))
        );
        assert_eq!(
            decode_market_price_band(&buf, false, 2.0),
            Some((100.0, 99.0))
        );
        assert_eq!(decode_market_price_band(&buf, true, 4.0), None);
        assert_eq!(decode_market_price_band(&buf, false, 4.0), None);
    }
}

/// Extract the symbol string from any broadcast message frame (TRADE/DEPTH/TICKER/KLINE/AGG_TRADE).
/// Returns None if the frame is too short or not a recognized broadcast type.
pub fn decode_broadcast_symbol(buf: &[u8]) -> Option<String> {
    let sym_bytes = match buf.first().copied()? {
        DEPTH_MSG => decode_symbol_from_depth(buf)?,
        TRADE_MSG => decode_symbol_from_trade(buf)?,
        TICKER_MSG => decode_symbol_from_ticker(buf)?,
        KLINE_MSG => decode_symbol_from_kline(buf)?,
        AGG_TRADE_MSG => decode_symbol_from_agg_trade(buf)?,
        _ => return None,
    };
    Some(sym8_to_str(sym_bytes).to_owned())
}

/// A single settled fill. No counterparty or account identifiers are exposed.
pub fn encode_private_trade(
    fill: &super::persist_event::FillInsertPayload,
    fee_asset: &str,
    mode: lightning_model::MarginKind,
) -> Vec<u8> {
    let mut frame = Vec::with_capacity(70);
    frame.push(PRIVATE_TRADE);
    frame.extend_from_slice(&fill.instrument_id.to_le_bytes());
    frame.extend_from_slice(&fill.trade_id.to_le_bytes());
    frame.extend_from_slice(&fill.order_id.to_le_bytes());
    frame.extend_from_slice(&[fill.side, fill.liquidity]);
    for value in [
        fill.price_atoms,
        fill.quantity_atoms,
        fill.fee_atoms,
        fill.realized_pnl_atoms,
        fill.ts_ms,
    ] {
        frame.extend_from_slice(&value.to_le_bytes());
    }
    frame.extend_from_slice(&pack8(fee_asset));
    frame.push(mode as u8);
    frame
}
