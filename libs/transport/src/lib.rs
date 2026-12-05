pub mod aeron;
pub mod gateway_link;
pub mod tracer;
pub mod wire;

/// Transport层抽象 - Aeron的trait定义 + Mock实现
///
/// 用于屏蔽实际Aeron实现，通过trait定义来实现解耦和测试隔离
pub use self::wire::sbe::{CancelOrderRequest, NewOrderRequest, TradeNotification};
use lightning_model::{OrderReason, OrderUpdateKind, Side};
use lightning_matching_core::market_data::{Depth50SnapshotEvent, DepthSnapshotEvent, Level2SnapshotEvent};
use std::sync::mpsc::{Receiver, Sender, channel};

// ============================================================================
// WS fast-path: Aeron command sent from async WS handler to Aeron spin thread
// ============================================================================

/// A command queued by the WS/REST handler for the Aeron spin thread to publish.
pub enum AeronCmd {
    NewOrder(NewOrderRequest),
    Cancel(CancelOrderRequest),
    /// Batch-cancel: all requests published in one tight loop inside the spin thread.
    BatchCancel(smallvec::SmallVec<[CancelOrderRequest; 64]>),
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
    pub order_type: [u8; 16],
    pub price: Option<f64>,
    pub qty: f64,
    pub client_order_id: String,
    pub freeze_price: f64,
    pub initial_margin_atoms: i64,
    /// REST publishes the order and reservation before matching acknowledges it.
    pub provisional_persisted: bool,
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
    pub kind: u8, // OrderUpdateKind code
    /// OrderReason code: set on REJECTED and on an IOC partial fill whose
    /// remainder was dropped; 0 otherwise.
    pub reject_reason: u8,
    pub _pad1: [u8; 6],
    pub sequence: u64,
    pub order_id: u64,
    pub client_order_id: u64,
    pub participant_id: u64,
    pub fill_price: f64,
    pub fill_qty: f64,
    pub remaining_qty: f64,
    pub timestamp: u64,
}

static_assertions::const_assert_eq!(std::mem::size_of::<OrderUpdateMsg>(), 72);

impl OrderUpdateMsg {
    /// The update kind, or `None` for a code this build does not know.
    #[inline]
    pub fn kind(&self) -> Option<OrderUpdateKind> {
        OrderUpdateKind::from_code(self.kind)
    }

    /// Individual taker execution on the private response stream. The order
    /// fields identify the taker request and its maker, as in TradeNotification.
    pub fn taker_execution(taker: u64, maker: u64, participant: u64, price: f64, qty: f64, ts: u64) -> Self {
        let mut msg = Self::filled(taker, maker, participant, price, qty, ts);
        msg.kind = OrderUpdateKind::TakerExecution.code();
        msg
    }

    pub fn accepted(order_id: u64, client_order_id: u64, participant_id: u64, ts: u64) -> Self {
        Self {
            kind: OrderUpdateKind::Accepted.code(),
            reject_reason: 0,
            _pad1: [0; 6],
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
            _pad1: [0; 6],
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
        reason: Option<OrderReason>,
    ) -> Self {
        Self {
            kind: OrderUpdateKind::PartialFill.code(),
            reject_reason: reason.map_or(0, OrderReason::code),
            _pad1: [0; 6],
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
            _pad1: [0; 6],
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

    pub fn rejected(client_order_id: u64, participant_id: u64, reason: OrderReason, ts: u64) -> Self {
        Self {
            kind: OrderUpdateKind::Rejected.code(),
            reject_reason: reason.code(),
            _pad1: [0; 6],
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

    #[test]
    fn rejected_update_carries_reason_code() {
        let msg = OrderUpdateMsg::rejected(7, 9, OrderReason::PriceOutOfBand, 1);
        let (reason, coid, pid) = (msg.reject_reason, msg.client_order_id, msg.participant_id);
        assert_eq!(reason, 28);
        assert_eq!((coid, pid), (7, 9));
        assert_eq!(msg.kind(), Some(OrderUpdateKind::Rejected));
    }

    #[test]
    fn partial_fill_carries_optional_reason_and_unknown_kind_reads_none() {
        let ioc = OrderUpdateMsg::partial_fill(1, 2, 3, 100.0, 1.0, 0.0, 4, Some(OrderReason::IocRemainder));
        let reason = ioc.reject_reason;
        assert_eq!(reason, OrderReason::IocRemainder.code());
        assert_eq!(ioc.kind(), Some(OrderUpdateKind::PartialFill));
        let gtc = OrderUpdateMsg::partial_fill(1, 2, 3, 100.0, 1.0, 2.0, 4, None);
        let reason = gtc.reject_reason;
        assert_eq!(reason, 0);
        let mut bad = gtc;
        bad.kind = 0;
        assert_eq!(bad.kind(), None);
        bad.kind = 7;
        assert_eq!(bad.kind(), None);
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
            side: 1,
            time_in_force: 1,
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
            side: 1,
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
