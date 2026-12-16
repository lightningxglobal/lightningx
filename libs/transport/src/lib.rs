pub mod aeron;
pub mod gateway_link;
pub mod trace;
pub mod tracer;
pub mod wire;

/// Transport层抽象 - Aeron的trait定义 + Mock实现
///
/// 用于屏蔽实际Aeron实现，通过trait定义来实现解耦和测试隔离
pub use self::wire::sbe::{CancelOrderRequest, NewOrderRequest, TradeNotification};
pub use self::wire::sbe::{side_from_wire, side_to_wire, tif_from_wire, tif_to_wire};
use lightning_matching_core::market_data::{
    Depth50SnapshotEvent, DepthSnapshotEvent, Level2SnapshotEvent,
};
use lightning_model::{OrderReason, OrderUpdateKind, Side};
use std::sync::mpsc::{Receiver, Sender, channel};

// ============================================================================
// WS fast-path: Aeron command sent from async WS handler to Aeron spin thread
// ============================================================================

/// OMS-local route. The matching wire request stays unchanged.
#[derive(Clone, Copy, Debug)]
pub struct RoutedCancel {
    pub order_id: u64,
    pub participant_id: u64,
    pub response_stream_id: i32,
    pub instrument_id: u16,
}

impl RoutedCancel {
    pub fn request(self) -> CancelOrderRequest {
        CancelOrderRequest {
            order_id: self.order_id,
            participant_id: self.participant_id,
            response_stream_id: self.response_stream_id,
            _pad: [0; 4],
        }
    }
}

/// A command queued by the WS/REST handler for the Aeron spin thread to publish.
pub enum AeronCmd {
    NewOrder(NewOrderRequest),
    Cancel(RoutedCancel),
    /// Batch-cancel: all requests published in one tight loop inside the spin thread.
    BatchCancel(smallvec::SmallVec<[RoutedCancel; 64]>),
    /// One claim attempt per cancel. The liquidation task retries orders still open.
    LiquidationCancel(smallvec::SmallVec<[RoutedCancel; 64]>),
    /// Batch-new-order: all requests published in one tight loop so the engine
    /// processes the entire batch before the next depth snapshot fires (10ms).
    BatchNewOrder(smallvec::SmallVec<[NewOrderRequest; 32]>),
}

/// Order metadata stored by the WS handler so the Aeron event loop can
/// create the DB row and freeze funds after the engine confirms the order.
pub struct OrderMeta {
    pub user_id: i64,
    pub symbol: [u8; 16],
    pub side: Side,
    pub terms: lightning_model::OrderTerms,
    /// When the OMS received the order (Unix ms): the order row's `created_at`.
    pub created_at_ms: i64,
    /// The trigger order a fired child order came from.
    pub parent_order_id: Option<u64>,
    /// Limit price, or the protective cap sent with a market / liquidation order.
    pub price: Option<f64>,
    pub qty: f64,
    /// `None` for system orders (trigger children, liquidations) and
    /// customer orders sent without one.
    pub client_order_id: Option<lightning_model::ClientOrderId>,
    pub freeze_price: f64,
    pub initial_margin_atoms: i64,
    /// Capacity on the submitting WebSocket for its first matching response.
    pub first_reply_slot: Option<gateway_link::ws_reply::WsReplySlot>,
    /// Non-zero only for forced-liquidation orders.
    /// The user is settled at this price; the exchange pockets the spread vs actual fill price.
    pub liq_price_ticks: i64,
}

#[inline]
pub fn pack_str16(value: &str) -> [u8; 16] {
    let mut out = [0u8; 16];
    let bytes = value.as_bytes();
    let n = bytes.len().min(16);
    out[..n].copy_from_slice(&bytes[..n]);
    out
}

#[inline]
pub fn unpack_str16(value: &[u8; 16]) -> Option<&str> {
    let end = value.iter().position(|&b| b == 0).unwrap_or(16);
    std::str::from_utf8(&value[..end]).ok()
}

#[derive(Debug)]
pub enum TransportError {
    Disconnected,
    BackPressured,
    Closed,
}

#[derive(Debug)]
pub enum InboundMsg {
    NewOrder(NewOrderRequest),
    CancelOrder(CancelOrderRequest),
}

pub enum MarketDataMsg {
    DepthSnapshot(DepthSnapshotEvent),
    Depth50Snapshot(Depth50SnapshotEvent),
    Level2Snapshot(Level2SnapshotEvent),
}

// ============================================================================
// Outbound order update message
// ============================================================================

#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct OrderUpdateMsg {
    /// Update kind wire code (1..=7); equal to the `OrderUpdateKind` codes.
    pub kind: u8,
    /// Engine reject wire code (see `reject_reason_to_wire`); 0 when the
    /// update is not a reject.
    pub reject_reason: u8,
    /// Exact `OrderReason` code of a reject (former padding byte 2). Engines
    /// and OMSes before it existed write 0 here and never read it, so the
    /// frame stays readable both ways; readers fall back to `reject_reason`
    /// when it is 0 or a code they do not know. On a `CANCELED` update it
    /// holds the engine's own cancel reason (see `with_cancel_reason`), 0
    /// when the engine is answering a cancel request; an OMS that predates
    /// it ignores the byte there and records the cancel as the user's.
    pub exact_reason: u8,
    /// Byte 0 is the order update source, remaining bytes are reserved.
    pub _pad1: [u8; 5],
    pub sequence: u64,
    pub order_id: u64,
    pub client_order_id: u64,
    pub participant_id: u64,
    pub fill_price: f64,
    pub fill_qty: f64,
    /// Remaining quantity, except on `TAKER_EXECUTION` (kind 6): there these
    /// 8 bytes (body 56..64) hold the fill's trade id as a little-endian
    /// u64 — write it with `taker_execution`, read it with `taker_trade_id`,
    /// never through this field. Engines before the trade id wrote 0.0 (all
    /// zero bytes) on kind 6 and no OMS reads the field for kind 6, so
    /// engine and OMS upgrade independently.
    pub remaining_qty: f64,
    pub timestamp: u64,
}

static_assertions::const_assert_eq!(std::mem::size_of::<OrderUpdateMsg>(), 72);

/// Engine reject wire codes in `OrderUpdateMsg.reject_reason`. These are the
/// codes engines have always sent; they never change, so engine and OMS
/// upgrade independently. Several model reasons share one code.
pub mod reject_wire {
    pub const INVALID_ORDER: u8 = 2;
    pub const NOT_FILLED: u8 = 3;
    pub const SYMBOL_MISMATCH: u8 = 4;
    pub const PRICE_OUT_OF_BAND: u8 = 7;
    pub const ABOVE_MAX_ORDER: u8 = 8;
    pub const TOO_MANY_OPEN_ORDERS: u8 = 9;
    pub const CIRCUIT_BREAKER: u8 = 10;
}

/// Engine side: the wire code an engine reject reason is published with.
pub fn reject_reason_to_wire(reason: OrderReason) -> u8 {
    use reject_wire::*;
    match reason {
        OrderReason::EngineSymbolMismatch => SYMBOL_MISMATCH,
        OrderReason::PriceOutOfBand => PRICE_OUT_OF_BAND,
        OrderReason::AboveMaxOrderQty => ABOVE_MAX_ORDER,
        OrderReason::TooManyOpenOrders => TOO_MANY_OPEN_ORDERS,
        OrderReason::CircuitBreaker => CIRCUIT_BREAKER,
        // Zero-fill IOC / market / FOK / PostOnly.
        r if r.status() == lightning_model::OrderStatus::Canceled => NOT_FILLED,
        // Invalid side / TIF / price / quantity, place_order errors.
        _ => INVALID_ORDER,
    }
}

/// OMS side: the model reason of a coarse engine reject wire code; `None` for
/// 0 or a code no engine sends. `INVALID_ORDER` covers many causes, so it
/// reads as the neutral `SystemBusy` rather than guessing one.
pub fn reject_reason_from_wire(code: u8) -> Option<OrderReason> {
    use reject_wire::*;
    Some(match code {
        INVALID_ORDER => OrderReason::SystemBusy,
        NOT_FILLED => OrderReason::IocRemainder,
        SYMBOL_MISMATCH => OrderReason::EngineSymbolMismatch,
        PRICE_OUT_OF_BAND => OrderReason::PriceOutOfBand,
        ABOVE_MAX_ORDER => OrderReason::AboveMaxOrderQty,
        TOO_MANY_OPEN_ORDERS => OrderReason::TooManyOpenOrders,
        CIRCUIT_BREAKER => OrderReason::CircuitBreaker,
        _ => return None,
    })
}

// Permanent wire codes, independent of order stream routing and the symbols
// enabled on a host. Append new symbols without renumbering existing entries.
const ORDER_UPDATE_SOURCES: &[&str] = &["BTC_USDT", "ETH_USDT", "SOL_USDT"];

pub fn order_update_source(symbol: &str) -> Option<u8> {
    ORDER_UPDATE_SOURCES.iter().position(|&s| s == symbol)
        .and_then(|i| u8::try_from(i + 1).ok())
}

pub fn order_update_source_symbol(source: u8) -> Option<&'static str> {
    ORDER_UPDATE_SOURCES.get(usize::from(source.checked_sub(1)?)).copied()
}

impl OrderUpdateMsg {
    /// Body byte 3 was zero in earlier releases. It identifies the symbol
    /// authority on a private response stream shared by multiple matchers.
    pub fn source(&self) -> u8 {
        self._pad1[0]
    }

    pub fn with_source(mut self, source: u8) -> Self {
        self._pad1[0] = source;
        self
    }

    /// The update kind, or `None` for a code this build does not know.
    #[inline]
    pub fn kind(&self) -> Option<OrderUpdateKind> {
        OrderUpdateKind::from_code(self.kind)
    }

    /// The reason of a reject: the exact byte when it holds a known
    /// `OrderReason`, else the coarse `reject_reason` code (frames from
    /// engines that predate the exact byte carry 0 there).
    pub fn reject_order_reason(&self) -> Option<OrderReason> {
        OrderReason::from_code(self.exact_reason)
            .or_else(|| reject_reason_from_wire(self.reject_reason))
    }

    /// Individual taker execution on the private response stream. The order
    /// fields identify the taker request and its maker, as in TradeNotification;
    /// `trade_id` is the fill's engine trade id (in the `remaining_qty` slot).
    pub fn taker_execution(
        taker: u64,
        maker: u64,
        participant: u64,
        price: f64,
        qty: f64,
        ts: u64,
        trade_id: u64,
    ) -> Self {
        let mut msg = Self::filled(taker, maker, participant, price, qty, ts);
        msg.kind = OrderUpdateKind::TakerExecution.code();
        msg.remaining_qty = f64::from_bits(trade_id);
        msg
    }

    /// The trade id of a `TAKER_EXECUTION`; `None` for every other kind and
    /// for 0, which engines that predate the trade id send.
    #[inline]
    pub fn taker_trade_id(&self) -> Option<u64> {
        let id = { self.remaining_qty }.to_bits();
        (self.kind == OrderUpdateKind::TakerExecution.code() && id != 0).then_some(id)
    }

    pub fn accepted(order_id: u64, client_order_id: u64, participant_id: u64, ts: u64) -> Self {
        Self {
            kind: OrderUpdateKind::Accepted.code(),
            reject_reason: 0,
            exact_reason: 0,
            _pad1: [0; 5],
            sequence: 0,
            order_id,
            client_order_id,
            participant_id,
            fill_price: 0.0,
            fill_qty: 0.0,
            remaining_qty: 0.0,
            timestamp: ts,
        }
    }

    pub fn filled(
        order_id: u64,
        client_order_id: u64,
        participant_id: u64,
        price: f64,
        qty: f64,
        ts: u64,
    ) -> Self {
        Self {
            kind: OrderUpdateKind::Filled.code(),
            reject_reason: 0,
            exact_reason: 0,
            _pad1: [0; 5],
            sequence: 0,
            order_id,
            client_order_id,
            participant_id,
            fill_price: price,
            fill_qty: qty,
            remaining_qty: 0.0,
            timestamp: ts,
        }
    }

    pub fn partial_fill(
        order_id: u64,
        client_order_id: u64,
        participant_id: u64,
        price: f64,
        filled: f64,
        remaining: f64,
        ts: u64,
    ) -> Self {
        Self {
            kind: OrderUpdateKind::PartialFill.code(),
            reject_reason: 0,
            exact_reason: 0,
            _pad1: [0; 5],
            sequence: 0,
            order_id,
            client_order_id,
            participant_id,
            fill_price: price,
            fill_qty: filled,
            remaining_qty: remaining,
            timestamp: ts,
        }
    }

    pub fn cancelled(
        order_id: u64,
        client_order_id: u64,
        participant_id: u64,
        cancelled_qty: f64,
        ts: u64,
    ) -> Self {
        Self {
            kind: OrderUpdateKind::Canceled.code(),
            reject_reason: 0,
            exact_reason: 0,
            _pad1: [0; 5],
            sequence: 0,
            order_id,
            client_order_id,
            participant_id,
            fill_price: 0.0,
            fill_qty: cancelled_qty,
            remaining_qty: 0.0,
            timestamp: ts,
        }
    }

    /// Refusal of a cancellation, never a change to the original order's status.
    pub fn cancel_rejected(order_id: u64, participant_id: u64, reason: OrderReason, ts: u64) -> Self {
        Self { kind: OrderUpdateKind::CancelRejected.code(), order_id, ..Self::rejected(0, participant_id, reason, ts) }
    }

    pub fn rejected(
        client_order_id: u64,
        participant_id: u64,
        reason: OrderReason,
        ts: u64,
    ) -> Self {
        Self {
            kind: OrderUpdateKind::Rejected.code(),
            reject_reason: reject_reason_to_wire(reason),
            exact_reason: reason.code(),
            _pad1: [0; 5],
            sequence: 0,
            order_id: 0,
            client_order_id,
            participant_id,
            fill_price: 0.0,
            fill_qty: 0.0,
            remaining_qty: 0.0,
            timestamp: ts,
        }
    }

    /// A `CANCELED` update the engine sends on its own, not in answer to a
    /// cancel request: `reason` (a canceled-range reason) is carried in
    /// `exact_reason`.
    pub fn with_cancel_reason(mut self, reason: OrderReason) -> Self {
        debug_assert_eq!(reason.status(), lightning_model::OrderStatus::Canceled);
        self.exact_reason = reason.code();
        self
    }

    /// The engine's own reason of a `CANCELED` update (`with_cancel_reason`);
    /// `None` for every other kind, for 0 (an answer to a cancel request)
    /// and for a code that is not a canceled-range reason.
    pub fn engine_cancel_reason(&self) -> Option<OrderReason> {
        if self.kind() != Some(OrderUpdateKind::Canceled) {
            return None;
        }
        OrderReason::from_code(self.exact_reason)
            .filter(|reason| reason.status() == lightning_model::OrderStatus::Canceled)
    }

    pub fn with_sequence(mut self, sequence: u64) -> Self {
        self.sequence = sequence;
        self
    }
}

// ============================================================================
// Publisher & Subscriber Traits
// ============================================================================

pub trait OrderSubscriber: Send {
    fn poll(&mut self) -> Option<InboundMsg>;
    fn is_connected(&self) -> bool;
    /// Drive the Aeron conductor (heartbeat, connection state, flow control).
    /// Must be called before poll() in invoker mode.
    fn do_work(&mut self);
}

pub trait OrderUpdatePublisher: Send {
    fn publish(&mut self, msg: &OrderUpdateMsg) -> Result<(), TransportError>;
    fn do_work(&mut self);
}

pub trait TradePublisher: Send {
    fn publish(&mut self, msg: &TradeNotification) -> Result<(), TransportError>;
    fn do_work(&mut self);
}

pub trait MarketDataPublisher: Send {
    fn publish_depth(&mut self, msg: &DepthSnapshotEvent) -> Result<(), TransportError>;
    fn publish_depth50(&mut self, msg: &Depth50SnapshotEvent) -> Result<(), TransportError>;
    fn publish_level2(&mut self, msg: &Level2SnapshotEvent) -> Result<(), TransportError>;
    fn do_work(&mut self);
}

// ============================================================================
// Mock Implementation (for testing)
// ============================================================================

pub struct MockOrderSubscriber {
    rx: Receiver<InboundMsg>,
    pub tx: Sender<InboundMsg>,
}

impl MockOrderSubscriber {
    pub fn new() -> Self {
        let (tx, rx) = channel();
        Self { rx, tx }
    }
}

impl OrderSubscriber for MockOrderSubscriber {
    fn poll(&mut self) -> Option<InboundMsg> {
        self.rx.try_recv().ok()
    }

    fn is_connected(&self) -> bool {
        true
    }

    fn do_work(&mut self) {
        // Mock: no-op
    }
}

pub struct MockOrderUpdatePublisher {
    pub rx: Receiver<OrderUpdateMsg>,
    tx: Sender<OrderUpdateMsg>,
}

impl MockOrderUpdatePublisher {
    pub fn new() -> Self {
        let (tx, rx) = channel();
        Self { rx, tx }
    }
}

impl OrderUpdatePublisher for MockOrderUpdatePublisher {
    fn publish(&mut self, msg: &OrderUpdateMsg) -> Result<(), TransportError> {
        self.tx.send(*msg).map_err(|_| TransportError::Closed)
    }

    fn do_work(&mut self) {
        // Mock: no-op
    }
}

pub struct MockTradePublisher {
    pub rx: Receiver<TradeNotification>,
    tx: Sender<TradeNotification>,
}

impl MockTradePublisher {
    pub fn new() -> Self {
        let (tx, rx) = channel();
        Self { rx, tx }
    }
}

impl TradePublisher for MockTradePublisher {
    fn publish(&mut self, msg: &TradeNotification) -> Result<(), TransportError> {
        self.tx.send(*msg).map_err(|_| TransportError::Closed)
    }

    fn do_work(&mut self) {
        // Mock: no-op
    }
}

pub struct MockMarketDataPublisher {
    pub depth_rx: Receiver<DepthSnapshotEvent>,
    pub depth50_rx: Receiver<Depth50SnapshotEvent>,
    pub level2_rx: Receiver<Level2SnapshotEvent>,
    depth_tx: Sender<DepthSnapshotEvent>,
    depth50_tx: Sender<Depth50SnapshotEvent>,
    level2_tx: Sender<Level2SnapshotEvent>,
}

impl MockMarketDataPublisher {
    pub fn new() -> Self {
        let (depth_tx, depth_rx) = channel();
        let (depth50_tx, depth50_rx) = channel();
        let (level2_tx, level2_rx) = channel();
        Self {
            depth_rx,
            depth50_rx,
            level2_rx,
            depth_tx,
            depth50_tx,
            level2_tx,
        }
    }
}

impl MarketDataPublisher for MockMarketDataPublisher {
    fn publish_depth(&mut self, msg: &DepthSnapshotEvent) -> Result<(), TransportError> {
        self.depth_tx.send(*msg).map_err(|_| TransportError::Closed)
    }

    fn publish_depth50(&mut self, msg: &Depth50SnapshotEvent) -> Result<(), TransportError> {
        self.depth50_tx
            .send(*msg)
            .map_err(|_| TransportError::Closed)
    }

    fn publish_level2(&mut self, msg: &Level2SnapshotEvent) -> Result<(), TransportError> {
        self.level2_tx
            .send(*msg)
            .map_err(|_| TransportError::Closed)
    }

    fn do_work(&mut self) {
        // Mock: no-op
    }
}

// ============================================================================
// Factory Functions
// ============================================================================

pub fn mock_transport() -> (
    Box<dyn OrderSubscriber>,
    Box<dyn OrderUpdatePublisher>,
    Box<dyn TradePublisher>,
    Box<dyn MarketDataPublisher>,
) {
    let subscriber = MockOrderSubscriber::new();
    let order_update_pub = MockOrderUpdatePublisher::new();
    let trade_pub = MockTradePublisher::new();
    let market_data_pub = MockMarketDataPublisher::new();

    (
        Box::new(subscriber),
        Box::new(order_update_pub),
        Box::new(trade_pub),
        Box::new(market_data_pub),
    )
}

// For convenience in tests
pub fn mock_transport_with_parts() -> (
    MockOrderSubscriber,
    MockOrderUpdatePublisher,
    MockTradePublisher,
    MockMarketDataPublisher,
) {
    (
        MockOrderSubscriber::new(),
        MockOrderUpdatePublisher::new(),
        MockTradePublisher::new(),
        MockMarketDataPublisher::new(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An engine's own cancel carries its reason in the exact byte; an
    /// answer to a cancel request (0), a non-cancel kind and a
    /// rejected-range code read as no engine reason.
    #[test]
    fn engine_cancel_reason_is_read_only_from_canceled_updates() {
        let answer = OrderUpdateMsg::cancelled(5, 0, 9, 0.0, 1);
        assert_eq!(answer.engine_cancel_reason(), None);
        let own = answer.with_cancel_reason(OrderReason::AdminCanceled);
        assert_eq!(own.engine_cancel_reason(), Some(OrderReason::AdminCanceled));
        assert_eq!(
            (own.kind(), own.reject_reason),
            (Some(OrderUpdateKind::Canceled), 0)
        );
        let mut rejected_range = answer;
        rejected_range.exact_reason = OrderReason::SystemBusy.code();
        assert_eq!(rejected_range.engine_cancel_reason(), None);
        let reject = OrderUpdateMsg::rejected(5, 9, OrderReason::IocRemainder, 1);
        assert_eq!(reject.engine_cancel_reason(), None);
    }

    #[test]
    fn rejected_update_carries_the_old_engine_code() {
        let msg = OrderUpdateMsg::rejected(7, 9, OrderReason::PriceOutOfBand, 1);
        let (reason, coid, pid) = (msg.reject_reason, msg.client_order_id, msg.participant_id);
        assert_eq!(reason, 7);
        assert_eq!((coid, pid), (7, 9));
        assert_eq!(msg.kind(), Some(OrderUpdateKind::Rejected));
    }

    /// The reject codes every engine reject path published before the model
    /// reasons existed (a04960b symbol_thread.rs). Old OMSes and new ones read
    /// the same bytes.
    #[test]
    fn engine_reject_reasons_keep_their_old_wire_codes() {
        let cases = [
            (OrderReason::EngineSymbolMismatch, 4), // symbol mismatch
            (OrderReason::InvalidQuantity, 2),      // quantity <= 0
            (OrderReason::CircuitBreaker, 10),      // breaker halted
            (OrderReason::PriceOutOfBand, 7),       // price band
            (OrderReason::AboveMaxOrderQty, 8),     // lot / notional cap
            (OrderReason::TooManyOpenOrders, 9),    // open-order cap
            (OrderReason::InvalidPrice, 2),         // place_order errors
            (OrderReason::InvalidOrderType, 2),
            (OrderReason::SystemBusy, 2),
            (OrderReason::InvalidSide, 2),  // new: unknown side byte
            (OrderReason::IocRemainder, 3), // zero-fill IOC / market
            (OrderReason::FokNotFilled, 3),
            (OrderReason::PostOnlyWouldTake, 3),
        ];
        for (reason, code) in cases {
            let msg = OrderUpdateMsg::rejected(1, 2, reason, 3);
            let got = msg.reject_reason;
            assert_eq!(got, code, "{reason:?}");
        }
        for code in [2u8, 3, 4, 7, 8, 9, 10] {
            let reason = reject_reason_from_wire(code).expect("known engine code");
            assert_eq!(reject_reason_to_wire(reason), code, "round trip {code}");
        }
        assert_eq!(reject_reason_from_wire(0), None);
        assert_eq!(reject_reason_from_wire(6), None, "retired STP code");
    }

    #[test]
    fn rejects_carry_the_exact_reason_in_the_old_padding_byte() {
        for reason in [
            OrderReason::EngineSymbolMismatch,
            OrderReason::InvalidQuantity,
            OrderReason::InvalidPrice,
            OrderReason::InvalidSide,
            OrderReason::InvalidOrderType,
            OrderReason::SystemBusy,
            OrderReason::IocRemainder,
            OrderReason::FokNotFilled,
            OrderReason::PostOnlyWouldTake,
            OrderReason::CircuitBreaker,
            OrderReason::InvalidSymbol, // OMS-local rejects (order_send submit_local)
        ] {
            let msg = OrderUpdateMsg::rejected(1, 2, reason, 3);
            let mut buf = [0u8; 80];
            let n = crate::wire::sbe::encode_order_update(&msg, &mut buf).unwrap();
            assert_eq!(n, 80);
            // 8-byte SBE header, then kind, reject_reason, exact byte.
            assert_eq!(buf[10], reason.code(), "{reason:?}");
            assert_eq!(buf[9], reject_reason_to_wire(reason), "{reason:?}");
            let back = crate::wire::sbe::decode_order_update(&buf[..n]).unwrap();
            assert_eq!(back.reject_order_reason(), Some(reason));
        }
        // Non-reject updates leave it 0.
        let exact = OrderUpdateMsg::partial_fill(1, 2, 3, 1.0, 1.0, 0.0, 4).exact_reason;
        assert_eq!(exact, 0);
    }

    /// Frames written by ad66658 engines: exact byte 0, coarse code only.
    #[test]
    fn old_reject_frames_fall_back_to_the_coarse_code() {
        const AD66658_REJ7: &str = "48000f0001000000050700000000000000000000000000000000000000000000e9030000000000002a000000000000000000000000000000000000000000000000000000000000000500000000000000";
        const AD66658_REJ2: &str = "48000f0001000000050200000000000000000000000000000000000000000000e9030000000000002a000000000000000000000000000000000000000000000000000000000000000500000000000000";
        let unhex = |h: &str| -> Vec<u8> {
            (0..h.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap())
                .collect()
        };
        let rej7 = crate::wire::sbe::decode_order_update(&unhex(AD66658_REJ7)).unwrap();
        let (coid, pid) = (rej7.client_order_id, rej7.participant_id);
        assert_eq!((coid, pid), (1001, 42));
        assert_eq!(rej7.kind(), Some(OrderUpdateKind::Rejected));
        assert_eq!(
            rej7.reject_order_reason(),
            Some(OrderReason::PriceOutOfBand)
        );
        let rej2 = crate::wire::sbe::decode_order_update(&unhex(AD66658_REJ2)).unwrap();
        assert_eq!(
            rej2.reject_order_reason(),
            Some(OrderReason::SystemBusy),
            "neutral, not a guess"
        );

        // A new frame differs from the old one only in the exact byte.
        let mut buf = [0u8; 80];
        let msg = OrderUpdateMsg::rejected(1001, 42, OrderReason::PriceOutOfBand, 5);
        crate::wire::sbe::encode_order_update(&msg, &mut buf).unwrap();
        let mut old = buf.to_vec();
        old[10] = 0;
        assert_eq!(old, unhex(AD66658_REJ7));

        // An exact code this build does not know falls back to the coarse one.
        let mut unknown = msg;
        unknown.exact_reason = 200;
        assert_eq!(
            unknown.reject_order_reason(),
            Some(OrderReason::PriceOutOfBand)
        );
    }

    #[test]
    fn partial_fill_and_other_updates_keep_reject_reason_zero_and_old_kinds() {
        let ioc = OrderUpdateMsg::partial_fill(1, 2, 3, 100.0, 1.0, 0.0, 4);
        let reason = ioc.reject_reason;
        assert_eq!(reason, 0);
        // Update kind bytes are the old constants (ACCEPTED=1 .. TAKER_EXECUTION=6).
        let kinds = [
            (OrderUpdateMsg::accepted(1, 2, 3, 4).kind, 1),
            (OrderUpdateMsg::filled(1, 2, 3, 1.0, 1.0, 4).kind, 2),
            (ioc.kind, 3),
            (OrderUpdateMsg::cancelled(1, 2, 3, 1.0, 4).kind, 4),
            (
                OrderUpdateMsg::rejected(1, 2, OrderReason::InvalidQuantity, 4).kind,
                5,
            ),
            (
                OrderUpdateMsg::taker_execution(1, 2, 3, 1.0, 1.0, 4, 5).kind,
                6,
            ),
        ];
        for (got, want) in kinds {
            assert_eq!(got, want);
        }
        let mut bad = ioc;
        bad.kind = 0;
        assert_eq!(bad.kind(), None);
        bad.kind = 8;
        assert_eq!(bad.kind(), None);
        let refused = OrderUpdateMsg::cancel_rejected(9, 4, OrderReason::SystemBusy, 5);
        assert_eq!((refused.kind(), refused.order_id, { refused.sequence }), (Some(OrderUpdateKind::CancelRejected), 9, 0));
    }

    #[test]
    fn taker_execution_carries_trade_id_in_72_bytes() {
        assert_eq!(std::mem::size_of::<OrderUpdateMsg>(), 72);
        let msg = OrderUpdateMsg::taker_execution(10, 20, 30, 100.5, 2.0, 40, u64::MAX >> 1);
        assert_eq!(msg.taker_trade_id(), Some(u64::MAX >> 1));
        let (taker, maker, price, qty) = (
            msg.order_id,
            msg.client_order_id,
            msg.fill_price,
            msg.fill_qty,
        );
        assert_eq!((taker, maker, price, qty), (10, 20, 100.5, 2.0));
        let mut buf = [0u8; 80];
        assert_eq!(wire::sbe::encode_order_update(&msg, &mut buf), Ok(80));
        let back = wire::sbe::decode_order_update(&buf).unwrap();
        assert_eq!(back.taker_trade_id(), Some(u64::MAX >> 1));
        // 0 reads as "no trade id", as from an engine that predates it.
        assert_eq!(
            OrderUpdateMsg::taker_execution(10, 20, 30, 1.0, 1.0, 40, 0).taker_trade_id(),
            None
        );
        // Other kinds never carry one, whatever their remaining quantity.
        let partial = OrderUpdateMsg::partial_fill(10, 20, 30, 1.0, 1.0, 3.0, 40);
        assert_eq!(partial.taker_trade_id(), None);
    }

    #[test]
    fn test_mock_order_subscriber() {
        let mut subscriber = MockOrderSubscriber::new();
        assert!(subscriber.is_connected());

        let req = NewOrderRequest {
            client_order_id: 1,
            participant_id: 456,
            price_ticks: 10_050,       // 100.5 at tick=0.01
            quantity_lots: 10_000_000, // 10.0 at step=1e-6
            side: 0,
            time_in_force: 0,
            response_stream_id: 200,
            reduce_only: 0,
            _pad: [0; 9],
            symbol: [0; 16],
        };

        subscriber.tx.send(InboundMsg::NewOrder(req)).unwrap();
        let msg = subscriber.poll().expect("should receive message");

        match msg {
            InboundMsg::NewOrder(_r) => {
                // Verified message was received successfully
                assert!(true);
            }
            _ => panic!("expected NewOrder"),
        }
    }

    #[test]
    fn test_mock_order_update_publisher() {
        let mut publisher = MockOrderUpdatePublisher::new();
        let msg = OrderUpdateMsg::accepted(1, 2, 3, 1000);
        publisher.publish(&msg).expect("publish failed");

        let received = publisher.rx.recv().expect("receive failed");
        assert_eq!(received.kind(), Some(OrderUpdateKind::Accepted));
    }

    #[test]
    fn test_mock_trade_publisher() {
        let mut publisher = MockTradePublisher::new();
        let msg = TradeNotification {
            sequence: 1,
            taker_order_id: 10,
            maker_order_id: 20,
            price: 100.5,
            quantity: 5.0,
            side: 0,
            _pad: [0; 7],
            symbol: [0; 16],
        };

        publisher.publish(&msg).expect("publish failed");
        let _received = publisher.rx.recv().expect("receive failed");
        // Verified message was received successfully
        assert!(true);
    }

    #[test]
    fn test_mock_market_data_publisher() {
        let mut publisher = MockMarketDataPublisher::new();

        let snapshot = DepthSnapshotEvent::new(1000, 1);

        publisher.publish_depth(&snapshot).expect("publish failed");
        let _received = publisher.depth_rx.recv().expect("receive failed");
        // Verified message was received successfully
        assert!(true);
    }
}

/// Shared fuzzing/robustness entry point: run EVERY wire decoder against
/// one buffer. Used by tests/sbe_robustness.rs (deterministic, in CI) and
/// fuzz/fuzz_targets/decode_all.rs (coverage-guided, nightly, offline).
/// Keep this list in sync when adding decoders.
pub fn fuzz_exercise_decoders(buf: &[u8]) {
    let _ = wire::sbe::decode_header(buf);
    let _ = wire::sbe::decode_new_order(buf);
    let _ = wire::sbe::decode_cancel_order(buf);
    let _ = wire::sbe::decode_order_update(buf);
    let _ = wire::persist_event::PersistFrame::from_bytes(buf);
    let _ = wire::ws_sbe::decode_msg_type(buf);
    let _ = wire::ws_sbe::decode_order_update(buf);
    let _ = wire::ws_sbe::decode_order_accepted(buf);
    let _ = wire::ws_sbe::decode_order_rejected(buf);
    let _ = wire::ws_sbe::decode_order_submitted(buf);
    let _ = wire::ws_sbe::decode_symbol_from_depth(buf);
    let _ = wire::ws_sbe::decode_symbol_from_trade(buf);
    let _ = wire::ws_sbe::decode_symbol_from_ticker(buf);
    let _ = wire::ws_sbe::decode_symbol_from_kline(buf);
    let _ = wire::ws_sbe::decode_symbol_from_agg_trade(buf);
    let _ = wire::ws_sbe::decode_depth_for_rest(buf);
    let _ = wire::ws_sbe::decode_ticker_for_rest(buf);
    let _ = wire::ws_sbe::decode_best_price(buf, true);
    let _ = wire::ws_sbe::decode_best_price(buf, false);
    let _ = wire::ws_sbe::decode_client_place_order(buf);
    let _ = wire::ws_sbe::decode_client_cancel_order(buf);
    let _ = wire::ws_sbe::decode_broadcast_symbol(buf);
}
