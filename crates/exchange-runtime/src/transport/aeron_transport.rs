use crate::market_data::{Depth50SnapshotEvent, DepthSnapshotEvent, Level2SnapshotEvent};
/// 真实的Aeron Transport实现
///
/// 通过aeron-wrapper与Aeron C client集成
/// 支持四个独立的流：
/// - Stream 1: 入站委托 (NewOrder/CancelOrder)
/// - Stream 2: 出站订单更新 (OrderAccepted/Filled/etc)
/// - Stream 3: 出站成交 (TradeNotification)
/// - Stream 4: 出站行情 (DepthSnapshot/Depth50/Level2)
use crate::sbe::{
    self, CancelOrderRequest, NewOrderRequest, TEMPLATE_ORDER_UPDATE, TEMPLATE_TRADE_NOTIFICATION,
    TradeNotification,
};
use crate::transport::counter_forward::{
    COUNTER_FORWARD_KIND_CANCEL, COUNTER_FORWARD_KIND_NEW_ORDER, COUNTER_FORWARD_KIND_WS_FRAME,
    CounterForwardCancel, CounterForwardMsg, CounterForwardNewOrder, CounterForwardWsFrame,
};
use crate::transport::{
    InboundMsg, MarketDataPublisher, OrderSubscriber, OrderUpdateMsg, OrderUpdatePublisher,
    TradePublisher, TransportError,
};

use aeron_wrapper::{AeronClient, Error as AeronError, NoopLifecycle, PollCallback, Pub};
use parking_lot::Mutex;
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_BACKPRESSURE_SPINS: u32 = 100_000;
// Bumped to 5 M each so even sustained 100 K msg/s × 50 s pile-ups don't
// drop. Memory cost: ORDER_INBOUND × 3 engines ≈ 1.2 GB, plus others ≈ 2.3 GB
// total — fine on a modern host, prevents the silent-drop failure mode
// where the engine inbound ring full triggers a recv-spin stall → engine
// ou_pub spin → conductor timeout → entire Aeron client death.
const ORDER_INBOUND_RING: usize = 1 << 22; // 4_194_304
const ORDER_UPDATE_RING: usize = 1 << 22; // 4_194_304
const TRADE_RING: usize = 1 << 22; // 4_194_304
// Depth events are periodic (every 10-50 ms from the engine), not burst-driven.
// DeskDepthMsg enum is ~12.9 KB (dominated by Level2SnapshotEvent with 400 levels).
// 5M entries × 12.9 KB × 3 rings ≈ 193 GB — was causing 10 GB RSS.
// 1024 is plenty: at 100 snapshots/s the public recv drains faster than they arrive.
const DEPTH_RING: usize = 1_024;
const COUNTER_FORWARD_RING: usize = 65_536;

/// Zero-copy publish: retry `try_claim` on back-pressure, then run the
/// writer directly into Aeron's term-log buffer (saves the staging-array
/// memcpy + the encoder→buffer memcpy that `publisher.send(&bytes)` does).
fn publish_with_retry_claim<F: FnOnce(&mut [u8])>(
    publisher: &mut impl Pub,
    length: usize,
    writer: F,
) -> Result<(), TransportError> {
    let mut spins = 0u32;
    let claim_result = loop {
        match publisher.try_claim(length) {
            Ok(claim) => break Ok(claim),
            Err(AeronError::BackPressured) => {
                spins += 1;
                if spins >= MAX_BACKPRESSURE_SPINS {
                    break Err(TransportError::BackPressured);
                }
                if spins % 1024 == 0 {
                    std::thread::yield_now();
                } else {
                    std::hint::spin_loop();
                }
            }
            Err(AeronError::NotConnected) => break Err(TransportError::Disconnected),
            Err(AeronError::Closed) => break Err(TransportError::Closed),
            Err(_) => break Err(TransportError::BackPressured),
        }
    };
    let mut claim = claim_result?;
    writer(claim.as_mut_slice());
    claim.commit().map_err(|_| TransportError::BackPressured)
}

// ============================================================================
// 入站订阅者 - 接收委托
// ============================================================================

struct OrderInboundCallback {
    tx: Producer<InboundMsg>,
    dropped: Arc<AtomicU64>,
}

impl PollCallback for OrderInboundCallback {
    fn on_data(&mut self, data: &[u8]) {
        // 解析SBE消息：首8字节是header，后续是消息体
        if data.len() < 8 {
            return;
        }

        // 读取template_id (offset 2, 2字节, little-endian)
        let template_id = u16::from_le_bytes([data[2], data[3]]);

        match template_id {
            1 => {
                // Single audited decode path (covered by the hostile-input
                // robustness suite) instead of a local unsafe read.
                if let Some(req) = crate::transport::sbe::decode_new_order(data) {
                    if let Err(rtrb::PushError::Full(_)) = self.tx.push(InboundMsg::NewOrder(req))
                    {
                        self.dropped.fetch_add(1, Ordering::Relaxed);
                    }
                } else {
                    // A frame that claims template 1 but fails the audited
                    // decode is either corruption or a producer bug — both
                    // worth screaming about (S5 drill debugging found this
                    // silent-drop hiding a real defect).
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(
                        "NewOrder frame failed decode: len={} head={:02x?}",
                        data.len(),
                        &data[..data.len().min(24)]
                    );
                }
            }
            2 => {
                if let Some(req) = crate::transport::sbe::decode_cancel_order(data) {
                    if let Err(rtrb::PushError::Full(_)) =
                        self.tx.push(InboundMsg::CancelOrder(req))
                    {
                        self.dropped.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            _ => {}
        }
    }
}

pub struct AeronOrderSubscriber {
    subscriber: Arc<Mutex<Box<aeron_wrapper::Subscriber<OrderInboundCallback, ImageTracker>>>>,
    rx: Consumer<InboundMsg>,
    dropped: Arc<AtomicU64>,
    last_reported_dropped: u64,
    client: Arc<AeronClient>,
    image_live: Arc<std::sync::atomic::AtomicI64>,
    image_ever: Arc<AtomicU64>,
    image_joins: Arc<Mutex<Vec<(i32, i64)>>>,
}

impl AeronOrderSubscriber {
    pub fn new(client: Arc<AeronClient>, channel: &str, stream_id: i32) -> Result<Self, String> {
        // Return to matching before decoding a large ready IPC backlog.
        Self::with_fragment_limit(client, channel, stream_id, 256)
    }

    pub fn new_for_replay(
        client: Arc<AeronClient>,
        channel: &str,
        stream_id: i32,
    ) -> Result<Self, String> {
        Self::with_fragment_limit(client, channel, stream_id, 10_000)
    }

    fn with_fragment_limit(
        client: Arc<AeronClient>,
        channel: &str,
        stream_id: i32,
        fragment_limit: usize,
    ) -> Result<Self, String> {
        let (tx, rx) = RingBuffer::<InboundMsg>::new(ORDER_INBOUND_RING);
        let dropped = Arc::new(AtomicU64::new(0));
        let live = Arc::new(std::sync::atomic::AtomicI64::new(0));
        let ever = Arc::new(AtomicU64::new(0));
        let joins: Arc<Mutex<Vec<(i32, i64)>>> = Arc::new(Mutex::new(Vec::new()));

        let subscriber = client
            .add_subscription(
                channel,
                stream_id,
                fragment_limit,
                OrderInboundCallback {
                    tx,
                    dropped: dropped.clone(),
                },
                ImageTracker {
                    live: live.clone(),
                    ever: ever.clone(),
                    joins: joins.clone(),
                },
            )
            .map_err(|e| format!("Failed to add subscription: {:?}", e))?;

        // 立即返回，不等待连接（官方pattern）
        // 连接管理在matching_thread中处理
        use tracing::info;
        info!(
            "✓ Order subscriber created on stream {} (will connect when client connects)",
            stream_id
        );

        Ok(Self {
            subscriber: Arc::new(Mutex::new(subscriber)),
            rx,
            dropped,
            last_reported_dropped: 0,
            client,
            image_live: live,
            image_ever: ever,
            image_joins: joins,
        })
    }

    /// Bounded-replay completion (see PersistSubscriber::replay_image_closed).
    pub fn replay_image_closed(&self) -> bool {
        self.image_ever.load(Ordering::Relaxed) > 0
            && self.image_live.load(Ordering::Relaxed) <= 0
    }

    /// (session_id, join_position) of every live image seen so far — the
    /// per-session replay upper bound (see ImageTracker docs).
    pub fn image_joins(&self) -> Vec<(i32, i64)> {
        self.image_joins.lock().clone()
    }

    pub fn dropped_messages(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

impl OrderSubscriber for AeronOrderSubscriber {
    fn do_work(&mut self) {
        self.client.do_work();
    }

    fn poll(&mut self) -> Option<InboundMsg> {
        if let Ok(message) = self.rx.pop() {
            return Some(message);
        }
        // Aeron回调需要显式的poll()调用来触发
        // poll()会调用on_data()回调，回调写入SPSC ring。
        {
            let mut sub = self.subscriber.lock();
            let _ = sub.poll();
        } // 立即释放lock

        let current_dropped = self.dropped.load(Ordering::Relaxed);
        if current_dropped != self.last_reported_dropped {
            tracing::warn!(
                "Aeron order inbound ring full: {} messages dropped (total)",
                current_dropped
            );
            self.last_reported_dropped = current_dropped;
        }

        self.rx.pop().ok()
    }

    fn is_connected(&self) -> bool {
        self.subscriber.lock().is_connected()
    }
}

// ============================================================================
// 出站发布者 - 发送订单更新
// ============================================================================

pub struct AeronOrderUpdatePublisher {
    client: Arc<AeronClient>,
    publisher: aeron_wrapper::Publisher,
}

impl AeronOrderUpdatePublisher {
    pub fn new(client: Arc<AeronClient>, channel: &str, stream_id: i32) -> Result<Self, String> {
        let publisher = client
            .add_publication(channel, stream_id)
            .map_err(|e| format!("Failed to add publication: {:?}", e))?;

        // 立即返回，不等待连接（官方pattern）
        use tracing::info;
        info!("✓ Order update publisher created on stream {}", stream_id);

        Ok(Self { client, publisher })
    }
}

impl OrderUpdatePublisher for AeronOrderUpdatePublisher {
    fn do_work(&mut self) {
        self.client.do_work();
    }

    fn publish(&mut self, msg: &OrderUpdateMsg) -> Result<(), TransportError> {
        use tracing::info;
        let result = publish_with_retry_claim(&mut self.publisher, 80, |buf| {
            // Buffer is exactly 80 B (8-byte header + 72-byte body); the
            // encoder never errors here, so ignore the Result.
            let _ = sbe::encode_order_update(msg, buf);
        });
        if let Err(ref e) = result {
            info!("[AeronOrderUpdatePublisher] publish failed: {:?}", e);
        }
        result
    }
}

// ============================================================================
// 出站发布者 - 发送成交通知
// ============================================================================

pub struct AeronTradePublisher {
    client: Arc<AeronClient>,
    publisher: aeron_wrapper::Publisher,
}

impl AeronTradePublisher {
    pub fn new(client: Arc<AeronClient>, channel: &str, stream_id: i32) -> Result<Self, String> {
        let publisher = client
            .add_publication(channel, stream_id)
            .map_err(|e| format!("Failed to add publication: {:?}", e))?;

        // 立即返回，不等待连接（官方pattern）
        use tracing::info;
        info!("✓ Trade publisher created on stream {}", stream_id);

        Ok(Self { client, publisher })
    }
}

impl TradePublisher for AeronTradePublisher {
    fn do_work(&mut self) {
        self.client.do_work();
    }

    fn publish(&mut self, msg: &TradeNotification) -> Result<(), TransportError> {
        publish_with_retry_claim(&mut self.publisher, 72, |buf| {
            let _ = sbe::encode_trade_notification(msg, buf);
        })
    }
}

// ============================================================================
// 出站发布者 - 发送行情数据
// ============================================================================

pub struct AeronMarketDataPublisher {
    client: Arc<AeronClient>,
    depth_publisher: aeron_wrapper::Publisher,
    depth50_publisher: aeron_wrapper::Publisher,
    level2_publisher: aeron_wrapper::Publisher,
}

impl AeronMarketDataPublisher {
    pub fn new(
        client: Arc<AeronClient>,
        channel: &str,
        depth_stream_id: i32,
        depth50_stream_id: i32,
        level2_stream_id: i32,
    ) -> Result<Self, String> {
        let depth_publisher = client
            .add_publication(channel, depth_stream_id)
            .map_err(|e| format!("Failed to add depth publication: {:?}", e))?;

        let depth50_publisher = client
            .add_publication(channel, depth50_stream_id)
            .map_err(|e| format!("Failed to add depth50 publication: {:?}", e))?;

        let level2_publisher = client
            .add_publication(channel, level2_stream_id)
            .map_err(|e| format!("Failed to add level2 publication: {:?}", e))?;

        // 立即返回，不等待连接（官方pattern）
        use tracing::info;
        info!(
            "✓ Market data publishers created on streams {}, {}, {}",
            depth_stream_id, depth50_stream_id, level2_stream_id
        );

        Ok(Self {
            client,
            depth_publisher,
            depth50_publisher,
            level2_publisher,
        })
    }
}

impl MarketDataPublisher for AeronMarketDataPublisher {
    fn do_work(&mut self) {
        self.client.do_work();
    }

    fn publish_depth(&mut self, msg: &DepthSnapshotEvent) -> Result<(), TransportError> {
        let len = std::mem::size_of::<DepthSnapshotEvent>();
        publish_with_retry_claim(&mut self.depth_publisher, len, |buf| unsafe {
            std::ptr::copy_nonoverlapping(
                msg as *const DepthSnapshotEvent as *const u8,
                buf.as_mut_ptr(),
                len,
            );
        })
    }

    fn publish_depth50(&mut self, msg: &Depth50SnapshotEvent) -> Result<(), TransportError> {
        let len = std::mem::size_of::<Depth50SnapshotEvent>();
        publish_with_retry_claim(&mut self.depth50_publisher, len, |buf| unsafe {
            std::ptr::copy_nonoverlapping(
                msg as *const Depth50SnapshotEvent as *const u8,
                buf.as_mut_ptr(),
                len,
            );
        })
    }

    fn publish_level2(&mut self, msg: &Level2SnapshotEvent) -> Result<(), TransportError> {
        let len = std::mem::size_of::<Level2SnapshotEvent>();
        publish_with_retry_claim(&mut self.level2_publisher, len, |buf| unsafe {
            std::ptr::copy_nonoverlapping(
                msg as *const Level2SnapshotEvent as *const u8,
                buf.as_mut_ptr(),
                len,
            );
        })
    }
}

// ============================================================================
// 柜台侧 - 发送委托到引擎 (Stream 1)
// ============================================================================

pub struct DeskOrderPublisher {
    client: Arc<AeronClient>,
    publisher: DeskOrderPublication,
}

enum DeskOrderPublication {
    Shared(aeron_wrapper::Publisher),
    Separate(aeron_wrapper::ExclusivePublisher),
}

// ============================================================================
// 柜台 ↔ 柜台 - 转发 wrong-owner 私有请求/响应
// ============================================================================

pub struct CounterForwardPublisher {
    client: Arc<AeronClient>,
    publisher: aeron_wrapper::Publisher,
}

impl CounterForwardPublisher {
    pub fn new(client: Arc<AeronClient>, channel: &str, stream_id: i32) -> Result<Self, String> {
        let publisher = client
            .add_publication(channel, stream_id)
            .map_err(|e| format!("Failed to add counter-forward publication: {:?}", e))?;
        tracing::info!("✓ CounterForwardPublisher created on stream {}", stream_id);
        Ok(Self { client, publisher })
    }

    pub fn do_work(&mut self) {
        self.client.do_work();
    }

    pub fn publish_new_order(
        &mut self,
        msg: &CounterForwardNewOrder,
    ) -> Result<(), TransportError> {
        publish_pod(&mut self.publisher, msg)
    }

    pub fn publish_cancel(&mut self, msg: &CounterForwardCancel) -> Result<(), TransportError> {
        publish_pod(&mut self.publisher, msg)
    }

    pub fn publish_ws_frame(&mut self, msg: &CounterForwardWsFrame) -> Result<(), TransportError> {
        publish_pod(&mut self.publisher, msg)
    }
}

#[inline]
fn publish_pod<T: Copy>(
    publisher: &mut aeron_wrapper::Publisher,
    msg: &T,
) -> Result<(), TransportError> {
    let len = std::mem::size_of::<T>();
    publish_with_retry_claim(publisher, len, |buf| unsafe {
        std::ptr::copy_nonoverlapping(msg as *const T as *const u8, buf.as_mut_ptr(), len);
    })
}

struct CounterForwardCallback {
    tx: Producer<CounterForwardMsg>,
    dropped: Arc<AtomicU64>,
}

impl PollCallback for CounterForwardCallback {
    fn on_data(&mut self, data: &[u8]) {
        let Some(kind) = data.first().copied() else {
            return;
        };
        let msg = match kind {
            COUNTER_FORWARD_KIND_NEW_ORDER
                if data.len() >= std::mem::size_of::<CounterForwardNewOrder>() =>
            unsafe {
                Some(CounterForwardMsg::NewOrder(std::ptr::read_unaligned(
                    data.as_ptr() as *const CounterForwardNewOrder,
                )))
            },
            COUNTER_FORWARD_KIND_CANCEL
                if data.len() >= std::mem::size_of::<CounterForwardCancel>() =>
            unsafe {
                Some(CounterForwardMsg::Cancel(std::ptr::read_unaligned(
                    data.as_ptr() as *const CounterForwardCancel,
                )))
            },
            COUNTER_FORWARD_KIND_WS_FRAME
                if data.len() >= std::mem::size_of::<CounterForwardWsFrame>() =>
            unsafe {
                Some(CounterForwardMsg::WsFrame(std::ptr::read_unaligned(
                    data.as_ptr() as *const CounterForwardWsFrame,
                )))
            },
            _ => None,
        };
        if let Some(msg) = msg {
            if let Err(rtrb::PushError::Full(_)) = self.tx.push(msg) {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

pub struct CounterForwardSubscriber {
    subscriber: Arc<Mutex<Box<aeron_wrapper::Subscriber<CounterForwardCallback>>>>,
    rx: Consumer<CounterForwardMsg>,
    dropped: Arc<AtomicU64>,
    last_reported_dropped: u64,
    client: Arc<AeronClient>,
}

impl CounterForwardSubscriber {
    pub fn new(client: Arc<AeronClient>, channel: &str, stream_id: i32) -> Result<Self, String> {
        let (tx, rx) = RingBuffer::<CounterForwardMsg>::new(COUNTER_FORWARD_RING);
        let dropped = Arc::new(AtomicU64::new(0));
        let subscriber = client
            .add_subscription(
                channel,
                stream_id,
                10_000,
                CounterForwardCallback {
                    tx,
                    dropped: dropped.clone(),
                },
                NoopLifecycle,
            )
            .map_err(|e| format!("Failed to subscribe to counter-forward: {:?}", e))?;
        tracing::info!("✓ CounterForwardSubscriber created on stream {}", stream_id);
        Ok(Self {
            subscriber: Arc::new(Mutex::new(subscriber)),
            rx,
            dropped,
            last_reported_dropped: 0,
            client,
        })
    }

    pub fn do_work(&mut self) {
        self.client.do_work();
    }

    pub fn poll(&mut self) -> Option<CounterForwardMsg> {
        if let Ok(message) = self.rx.pop() {
            return Some(message);
        }
        {
            let mut sub = self.subscriber.lock();
            let _ = sub.poll();
        }
        let current_dropped = self.dropped.load(Ordering::Relaxed);
        if current_dropped != self.last_reported_dropped {
            tracing::warn!(
                "Aeron counter-forward ring full: {} messages dropped (total)",
                current_dropped
            );
            self.last_reported_dropped = current_dropped;
        }
        self.rx.pop().ok()
    }

    pub fn dropped_messages(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// Whether this deployment uses one native order publication per desk and symbol.
pub fn separate_ipc_order_sessions_enabled(channel: &str) -> bool {
    channel == "aeron:ipc" && std::env::var("AERON_IPC_ORDER_SESSIONS").as_deref() == Ok("separate")
}

impl DeskOrderPublisher {
    pub fn new(client: Arc<AeronClient>, channel: &str, stream_id: i32) -> Result<Self, String> {
        let separate = separate_ipc_order_sessions_enabled(channel);
        // Archive replay relies on one total input order per symbol.
        if separate && super::journal::archive_config_from_env().is_some() {
            return Err("Separate IPC order sessions require Archive to be disabled".to_string());
        }

        let (publisher, session_id) = if separate {
            let publisher = client
                .add_exclusive_publication(channel, stream_id)
                .map_err(|e| format!("Failed to add exclusive desk order publication: {e:?}"))?;
            let session_id = publisher.session_id();
            (DeskOrderPublication::Separate(publisher), session_id)
        } else {
            let publisher = client
                .add_publication(channel, stream_id)
                .map_err(|e| format!("Failed to add desk order publication: {e:?}"))?;
            let session_id = publisher.session_id();
            (DeskOrderPublication::Shared(publisher), session_id)
        };

        tracing::info!(
            stream_id,
            session_id,
            separate,
            "desk order publication ready"
        );

        Ok(Self { client, publisher })
    }

    pub fn do_work(&mut self) {
        self.client.do_work();
    }

    fn publish_frame(
        &mut self,
        length: usize,
        writer: impl FnOnce(&mut [u8]),
    ) -> Result<(), TransportError> {
        match &mut self.publisher {
            DeskOrderPublication::Shared(publisher) => {
                publish_with_retry_claim(publisher, length, writer)
            }
            DeskOrderPublication::Separate(publisher) => {
                publish_with_retry_claim(publisher, length, writer)
            }
        }
    }

    pub fn publish_new_order(
        &mut self,
        req: &crate::sbe::NewOrderRequest,
    ) -> Result<(), crate::transport::TransportError> {
        self.publish_frame(72, |buf| {
            let _ = crate::sbe::encode_new_order(req, buf);
        })
    }

    pub fn publish_cancel(
        &mut self,
        req: &crate::sbe::CancelOrderRequest,
    ) -> Result<(), crate::transport::TransportError> {
        self.publish_frame(32, |buf| {
            let _ = crate::sbe::encode_cancel_order(req, buf);
        })
    }
}

// ============================================================================
// 柜台侧 - 接收订单更新 (Stream 2)
// ============================================================================

struct OrderUpdateCallback {
    tx: Producer<crate::transport::OrderUpdateMsg>,
    dropped: Arc<AtomicU64>,
}

impl PollCallback for OrderUpdateCallback {
    fn on_data(&mut self, data: &[u8]) {
        // SBE: 8-byte header + 72-byte body = 80 bytes
        if data.len() < 80 {
            return;
        }
        let template_id = u16::from_le_bytes([data[2], data[3]]);
        if template_id == TEMPLATE_ORDER_UPDATE {
            if let Some(msg) = sbe::decode_order_update(data) {
                if let Err(rtrb::PushError::Full(_)) = self.tx.push(msg) {
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }
}

pub struct DeskOrderUpdateSubscriber {
    subscriber: Arc<Mutex<Box<aeron_wrapper::Subscriber<OrderUpdateCallback>>>>,
    rx: Consumer<crate::transport::OrderUpdateMsg>,
    dropped: Arc<AtomicU64>,
    last_reported_dropped: u64,
    client: Arc<AeronClient>,
}

impl DeskOrderUpdateSubscriber {
    pub fn new(client: Arc<AeronClient>, channel: &str, stream_id: i32) -> Result<Self, String> {
        let (tx, rx) = RingBuffer::<crate::transport::OrderUpdateMsg>::new(ORDER_UPDATE_RING);
        let dropped = Arc::new(AtomicU64::new(0));
        let subscriber = client
            .add_subscription(
                channel,
                stream_id,
                10_000,
                OrderUpdateCallback {
                    tx,
                    dropped: dropped.clone(),
                },
                NoopLifecycle,
            )
            .map_err(|e| format!("Failed to subscribe to order updates: {:?}", e))?;

        use tracing::info;
        info!(
            "✓ DeskOrderUpdateSubscriber created on stream {}",
            stream_id
        );

        Ok(Self {
            subscriber: Arc::new(Mutex::new(subscriber)),
            rx,
            dropped,
            last_reported_dropped: 0,
            client,
        })
    }

    pub fn do_work(&mut self) {
        self.client.do_work();
    }

    pub fn poll(&mut self) -> Option<crate::transport::OrderUpdateMsg> {
        if let Ok(message) = self.rx.pop() {
            return Some(message);
        }
        {
            let mut sub = self.subscriber.lock();
            let _ = sub.poll();
        }
        let current_dropped = self.dropped.load(Ordering::Relaxed);
        if current_dropped != self.last_reported_dropped {
            tracing::warn!(
                "Aeron order-update ring full: {} messages dropped (total)",
                current_dropped
            );
            self.last_reported_dropped = current_dropped;
        }
        self.rx.pop().ok()
    }

    pub fn dropped_messages(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

// ============================================================================
// 柜台侧 - 接收成交通知 (Stream 3)
// ============================================================================

struct TradeNotificationCallback {
    tx: Producer<TradeNotification>,
    dropped: Arc<AtomicU64>,
}

impl PollCallback for TradeNotificationCallback {
    fn on_data(&mut self, data: &[u8]) {
        // SBE: 8-byte header + 64-byte body = 72 bytes
        if data.len() < 72 {
            return;
        }
        let template_id = u16::from_le_bytes([data[2], data[3]]);
        if template_id == TEMPLATE_TRADE_NOTIFICATION {
            unsafe {
                let msg =
                    std::ptr::read_unaligned(&data[8] as *const u8 as *const TradeNotification);
                if let Err(rtrb::PushError::Full(_)) = self.tx.push(msg) {
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }
}

pub struct DeskTradeSubscriber {
    subscriber: Arc<Mutex<Box<aeron_wrapper::Subscriber<TradeNotificationCallback>>>>,
    rx: Consumer<TradeNotification>,
    dropped: Arc<AtomicU64>,
    last_reported_dropped: u64,
    client: Arc<AeronClient>,
}

impl DeskTradeSubscriber {
    pub fn new(client: Arc<AeronClient>, channel: &str, stream_id: i32) -> Result<Self, String> {
        let (tx, rx) = RingBuffer::<TradeNotification>::new(TRADE_RING);
        let dropped = Arc::new(AtomicU64::new(0));
        let subscriber = client
            .add_subscription(
                channel,
                stream_id,
                10_000,
                TradeNotificationCallback {
                    tx,
                    dropped: dropped.clone(),
                },
                NoopLifecycle,
            )
            .map_err(|e| format!("Failed to subscribe to trades: {:?}", e))?;

        use tracing::info;
        info!("✓ DeskTradeSubscriber created on stream {}", stream_id);

        Ok(Self {
            subscriber: Arc::new(Mutex::new(subscriber)),
            rx,
            dropped,
            last_reported_dropped: 0,
            client,
        })
    }

    pub fn do_work(&mut self) {
        self.client.do_work();
    }

    pub fn poll(&mut self) -> Option<TradeNotification> {
        if let Ok(message) = self.rx.pop() {
            return Some(message);
        }
        {
            let mut sub = self.subscriber.lock();
            let _ = sub.poll();
        }
        let current_dropped = self.dropped.load(Ordering::Relaxed);
        if current_dropped != self.last_reported_dropped {
            tracing::warn!(
                "Aeron trade ring full: {} messages dropped (total)",
                current_dropped
            );
            self.last_reported_dropped = current_dropped;
        }
        self.rx.pop().ok()
    }

    pub fn dropped_messages(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

// ============================================================================
// 柜台侧 - 接收深度行情 (Streams 4, 5, 6)
// ============================================================================

#[derive(Clone, Copy)]
pub enum DeskDepthMsg {
    Depth(DepthSnapshotEvent),
    Depth50(Depth50SnapshotEvent),
    Level2(Level2SnapshotEvent),
}

struct DepthCallback {
    tx: Producer<DeskDepthMsg>,
    dropped: Arc<AtomicU64>,
}

impl PollCallback for DepthCallback {
    fn on_data(&mut self, data: &[u8]) {
        let depth_size = std::mem::size_of::<DepthSnapshotEvent>();
        let depth50_size = std::mem::size_of::<Depth50SnapshotEvent>();
        let level2_size = std::mem::size_of::<Level2SnapshotEvent>();

        let msg = if data.len() >= depth_size && data.len() < depth50_size {
            unsafe {
                let evt = std::ptr::read_unaligned(data.as_ptr() as *const DepthSnapshotEvent);
                Some(DeskDepthMsg::Depth(evt))
            }
        } else if data.len() >= depth50_size && data.len() < level2_size {
            unsafe {
                let evt = std::ptr::read_unaligned(data.as_ptr() as *const Depth50SnapshotEvent);
                Some(DeskDepthMsg::Depth50(evt))
            }
        } else if data.len() >= level2_size {
            unsafe {
                let evt = std::ptr::read_unaligned(data.as_ptr() as *const Level2SnapshotEvent);
                Some(DeskDepthMsg::Level2(evt))
            }
        } else {
            None
        };

        if let Some(m) = msg {
            if let Err(rtrb::PushError::Full(_)) = self.tx.push(m) {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

pub struct DeskDepthSubscriber {
    depth_sub: Arc<Mutex<Box<aeron_wrapper::Subscriber<DepthCallback>>>>,
    depth50_sub: Arc<Mutex<Box<aeron_wrapper::Subscriber<DepthCallback>>>>,
    level2_sub: Arc<Mutex<Box<aeron_wrapper::Subscriber<DepthCallback>>>>,
    depth_rx: Consumer<DeskDepthMsg>,
    depth50_rx: Consumer<DeskDepthMsg>,
    level2_rx: Consumer<DeskDepthMsg>,
    dropped: Arc<AtomicU64>,
    client: Arc<AeronClient>,
    poll_counter: u64,
}

impl DeskDepthSubscriber {
    pub fn new(
        client: Arc<AeronClient>,
        channel: &str,
        depth_stream: i32,
        depth50_stream: i32,
        level2_stream: i32,
    ) -> Result<Self, String> {
        let (depth_tx, depth_rx) = RingBuffer::<DeskDepthMsg>::new(DEPTH_RING);
        let (depth50_tx, depth50_rx) = RingBuffer::<DeskDepthMsg>::new(DEPTH_RING);
        let (level2_tx, level2_rx) = RingBuffer::<DeskDepthMsg>::new(DEPTH_RING);
        let dropped = Arc::new(AtomicU64::new(0));

        let depth_sub = client
            .add_subscription(
                channel,
                depth_stream,
                10_000,
                DepthCallback {
                    tx: depth_tx,
                    dropped: dropped.clone(),
                },
                NoopLifecycle,
            )
            .map_err(|e| format!("Failed to subscribe to depth: {:?}", e))?;

        let depth50_sub = client
            .add_subscription(
                channel,
                depth50_stream,
                10_000,
                DepthCallback {
                    tx: depth50_tx,
                    dropped: dropped.clone(),
                },
                NoopLifecycle,
            )
            .map_err(|e| format!("Failed to subscribe to depth50: {:?}", e))?;

        let level2_sub = client
            .add_subscription(
                channel,
                level2_stream,
                10_000,
                DepthCallback {
                    tx: level2_tx,
                    dropped: dropped.clone(),
                },
                NoopLifecycle,
            )
            .map_err(|e| format!("Failed to subscribe to level2: {:?}", e))?;

        use tracing::info;
        info!(
            "✓ DeskDepthSubscriber created on streams {}, {}, {}",
            depth_stream, depth50_stream, level2_stream
        );

        Ok(Self {
            depth_sub: Arc::new(Mutex::new(depth_sub)),
            depth50_sub: Arc::new(Mutex::new(depth50_sub)),
            level2_sub: Arc::new(Mutex::new(level2_sub)),
            depth_rx,
            depth50_rx,
            level2_rx,
            dropped,
            client,
            poll_counter: 0,
        })
    }

    pub fn do_work(&mut self) {
        self.client.do_work();
    }

    pub fn poll(&mut self) -> Option<DeskDepthMsg> {
        {
            let mut s = self.depth_sub.lock();
            let _ = s.poll();
        }
        {
            let mut s = self.depth50_sub.lock();
            let _ = s.poll();
        }
        {
            let mut s = self.level2_sub.lock();
            let _ = s.poll();
        }
        // Round-robin across the three rings so depth20 bursts cannot starve depth50/level2.
        let r = self.poll_counter % 3;
        self.poll_counter = self.poll_counter.wrapping_add(1);
        match r {
            0 => self
                .depth_rx
                .pop()
                .or_else(|_| self.depth50_rx.pop())
                .or_else(|_| self.level2_rx.pop()),
            1 => self
                .depth50_rx
                .pop()
                .or_else(|_| self.level2_rx.pop())
                .or_else(|_| self.depth_rx.pop()),
            _ => self
                .level2_rx
                .pop()
                .or_else(|_| self.depth_rx.pop())
                .or_else(|_| self.depth50_rx.pop()),
        }
        .ok()
    }

    pub fn dropped_messages(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

// ============================================================================
// PersistEvent — desk-server → redis-writer / pg-writer
// ============================================================================

use crate::transport::persist_event::{FRAME_SIZE as PERSIST_FRAME_SIZE, PersistFrame};

const PERSIST_RING: usize = 16 * 1024;

pub struct PersistPublisher {
    client: Arc<AeronClient>,
    publisher: DeskOrderPublication,
}

impl PersistPublisher {
    pub fn new(client: Arc<AeronClient>, channel: &str, stream_id: i32) -> Result<Self, String> {
        Self::with_session(client, channel, stream_id, false)
    }

    pub fn with_session(
        client: Arc<AeronClient>,
        channel: &str,
        stream_id: i32,
        exclusive: bool,
    ) -> Result<Self, String> {
        let publisher = if exclusive {
            client.add_exclusive_publication(channel, stream_id)
                .map(DeskOrderPublication::Separate)
        } else {
            client.add_publication(channel, stream_id)
                .map(DeskOrderPublication::Shared)
        }.map_err(|e| format!("Failed to add persist publication: {e:?}"))?;
        tracing::info!(stream_id, exclusive, frame_size = PERSIST_FRAME_SIZE, "persist publication ready");
        Ok(Self { client, publisher })
    }

    pub fn do_work(&self) {
        self.client.do_work();
    }

    pub fn publish(&mut self, frame: &PersistFrame) -> Result<(), TransportError> {
        let bytes = frame.as_bytes();
        let write = |buf: &mut [u8]| buf.copy_from_slice(bytes);
        match &mut self.publisher {
            DeskOrderPublication::Shared(publisher) => publish_with_retry_claim(publisher, bytes.len(), write),
            DeskOrderPublication::Separate(publisher) => publish_with_retry_claim(publisher, bytes.len(), write),
        }
    }
}

struct PersistCallback {
    tx: Producer<PersistFrame>,
    dropped: Arc<AtomicU64>,
}

impl PollCallback for PersistCallback {
    fn on_data(&mut self, data: &[u8]) {
        let Some(frame) = PersistFrame::from_bytes(data) else {
            return;
        };
        if let Err(rtrb::PushError::Full(_)) = self.tx.push(frame) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub struct PersistSubscriber {
    subscriber: Arc<Mutex<Box<aeron_wrapper::Subscriber<PersistCallback, ImageTracker>>>>,
    rx: Consumer<PersistFrame>,
    dropped: Arc<AtomicU64>,
    last_reported_dropped: u64,
    client: Arc<AeronClient>,
    image_live: Arc<std::sync::atomic::AtomicI64>,
    image_ever: Arc<AtomicU64>,
    image_joins: Arc<Mutex<Vec<(i32, i64)>>>,
}

/// Lifecycle hook counting live images. A bounded archive replay closes its
/// image when the configured length has been delivered, so
/// "saw an image, now zero live" == replay complete — event-driven, no
/// quiet-period heuristic.
pub struct ImageTracker {
    live: Arc<std::sync::atomic::AtomicI64>,
    ever: Arc<AtomicU64>,
    /// session_id → join position of every image seen on this
    /// subscription. The journal replay boundary: frames recorded BEFORE a
    /// session's join position must come from replay, frames at/after it
    /// arrive via the live image — no overlap, no gap.
    joins: Arc<Mutex<Vec<(i32, i64)>>>,
}

impl aeron_wrapper::LifecycleCallbacks for ImageTracker {
    fn on_image_available(&mut self, image: *mut aeron_wrapper::bindings::aeron::aeron_image_t) {
        self.live.fetch_add(1, Ordering::Relaxed);
        self.ever.fetch_add(1, Ordering::Relaxed);
        unsafe {
            let mut c: aeron_wrapper::bindings::aeron::aeron_image_constants_t =
                std::mem::zeroed();
            if aeron_wrapper::bindings::aeron::aeron_image_constants(image, &mut c) == 0 {
                self.joins.lock().push((c.session_id, c.join_position));
            }
        }
    }
    fn on_image_unavailable(
        &mut self,
        _image: *mut aeron_wrapper::bindings::aeron::aeron_image_t,
    ) {
        self.live.fetch_sub(1, Ordering::Relaxed);
    }
}

impl PersistSubscriber {
    pub fn new(client: Arc<AeronClient>, channel: &str, stream_id: i32) -> Result<Self, String> {
        let (tx, rx) = RingBuffer::<PersistFrame>::new(PERSIST_RING);
        let dropped = Arc::new(AtomicU64::new(0));
        let live = Arc::new(std::sync::atomic::AtomicI64::new(0));
        let ever = Arc::new(AtomicU64::new(0));
        let joins: Arc<Mutex<Vec<(i32, i64)>>> = Arc::new(Mutex::new(Vec::new()));
        let subscriber = client
            .add_subscription(
                channel,
                stream_id,
                10_000.min(PERSIST_RING),
                PersistCallback {
                    tx,
                    dropped: dropped.clone(),
                },
                ImageTracker {
                    live: live.clone(),
                    ever: ever.clone(),
                    joins: joins.clone(),
                },
            )
            .map_err(|e| format!("Failed to add persist subscription: {:?}", e))?;
        tracing::info!("✓ PersistSubscriber created on stream {}", stream_id);
        Ok(Self {
            subscriber: Arc::new(Mutex::new(subscriber)),
            rx,
            dropped,
            last_reported_dropped: 0,
            client,
            image_live: live,
            image_ever: ever,
            image_joins: joins,
        })
    }

    /// (session_id, join_position) of every live image seen (see ImageTracker).
    pub fn image_joins(&self) -> Vec<(i32, i64)> {
        self.image_joins.lock().clone()
    }

    /// Bounded-replay completion: an image appeared and every image is gone
    /// again (a bounded archive replay closes its image at the configured
    /// length). Event-driven — no quiet-period heuristic.
    pub fn replay_image_closed(&self) -> bool {
        self.image_ever.load(Ordering::Relaxed) > 0
            && self.image_live.load(Ordering::Relaxed) <= 0
    }

    pub fn do_work(&self) {
        self.client.do_work();
    }

    /// Drain buffered frames before polling Aeron for another batch.
    /// Caller is expected to spin-loop until `None`.
    pub fn poll(&mut self) -> Option<PersistFrame> {
        if let Ok(frame) = self.rx.pop() {
            return Some(frame);
        }
        {
            let mut sub = self.subscriber.lock();
            let _ = sub.poll();
        }
        let dropped = self.dropped.load(Ordering::Relaxed);
        if dropped != self.last_reported_dropped {
            tracing::warn!(
                "PersistSubscriber ring full: {} frames dropped (total)",
                dropped
            );
            self.last_reported_dropped = dropped;
        }
        self.rx.pop().ok()
    }

    pub fn dropped_frames(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    pub fn is_connected(&self) -> bool {
        self.subscriber.lock().is_connected()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an isolated native Aeron Media Driver in AERON_DIR"]
    fn persist_subscriber_drains_burst_without_dropping() {
        let dir = std::env::var("AERON_DIR").expect("isolated AERON_DIR");
        let client = Arc::new(AeronClient::new(&dir).expect("Aeron client"));
        let mut subscriber = PersistSubscriber::new(client.clone(), "aeron:ipc", 703201).unwrap();
        let mut publisher = PersistPublisher::new(client.clone(), "aeron:ipc", 703201).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !subscriber.is_connected() {
            assert!(
                std::time::Instant::now() < deadline,
                "subscription never connected"
            );
            client.do_work();
        }

        // Fill the IPC image before polling so several batches are ready at once.
        let count = 2 * 10_000;
        for seq in 1..=count {
            let mut frame = PersistFrame::zero();
            frame.seq = seq;
            while publisher.publish(&frame).is_err() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "publish stalled at {seq}"
                );
                client.do_work();
            }
        }

        for expected in 1..=count {
            loop {
                let frame = subscriber.poll();
                assert_eq!(
                    subscriber.dropped_frames(),
                    0,
                    "persist callback ring overflowed"
                );
                if let Some(frame) = frame {
                    let seq = frame.seq;
                    assert_eq!(seq, expected);
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "missing persist frame {expected}"
                );
                client.do_work();
            }
        }
        assert!(subscriber.poll().is_none());
    }

    #[test]
    #[ignore = "requires an isolated native Aeron Media Driver in AERON_DIR"]
    fn desk_updates_drain_buffered_messages_before_polling_again() {
        let dir = std::env::var("AERON_DIR").expect("isolated AERON_DIR");
        let client = Arc::new(AeronClient::new(&dir).expect("Aeron client"));
        let channel = "aeron:ipc";
        let stream = 703202;
        let mut subscriber = DeskOrderUpdateSubscriber::new(client.clone(), channel, stream).unwrap();
        let mut publisher = AeronOrderUpdatePublisher::new(client.clone(), channel, stream).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut publish = |id| {
            while publisher.publish(&OrderUpdateMsg::accepted(id, id, 1, 0)).is_err() {
                assert!(std::time::Instant::now() < deadline, "order update publish timed out");
                client.do_work();
            }
        };

        publish(1);
        publish(2);
        while subscriber.rx.slots() < 2 {
            assert!(std::time::Instant::now() < deadline, "initial order updates did not arrive");
            client.do_work();
            subscriber.subscriber.lock().poll();
        }

        publish(3);
        let first = subscriber.poll().expect("buffered update");
        let order_id = first.order_id;
        assert_eq!(order_id, 1);
        assert_eq!(subscriber.rx.slots(), 1, "new Aeron traffic was polled before the buffer drained");
        let second = subscriber.poll().expect("second buffered update");
        let order_id = second.order_id;
        assert_eq!(order_id, 2);
        assert_eq!(subscriber.rx.slots(), 0);

        loop {
            if let Some(third) = subscriber.poll() {
                let order_id = third.order_id;
                assert_eq!(order_id, 3);
                break;
            }
            assert!(std::time::Instant::now() < deadline, "third update did not arrive");
            client.do_work();
        }
    }

    #[test]
    #[ignore = "requires an isolated native Aeron Media Driver in AERON_DIR"]
    fn live_order_poll_limits_backlog_without_reordering() {
        let dir = std::env::var("AERON_DIR").expect("isolated AERON_DIR");
        let client = Arc::new(AeronClient::new(&dir).expect("Aeron client"));
        let channel = "aeron:ipc";
        let stream = 703203;
        let mut subscriber = AeronOrderSubscriber::new(client.clone(), channel, stream).unwrap();
        let mut publisher = DeskOrderPublisher::new(client.clone(), channel, stream).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);

        let count = 600;
        for order_id in 1..=count {
            let request = NewOrderRequest {
                client_order_id: order_id,
                participant_id: 1,
                price_ticks: 100,
                quantity_lots: 1,
                side: 0,
                time_in_force: 0,
                response_stream_id: 200,
                reduce_only: 0,
                _pad: [0; 9],
                symbol: crate::transport::pack_str16("BTC_USDT"),
            };
            while publisher.publish_new_order(&request).is_err() {
                assert!(std::time::Instant::now() < deadline, "order publication timed out");
                client.do_work();
            }
        }

        for expected in 1..=count {
            let request = loop {
                match subscriber.poll() {
                    Some(InboundMsg::NewOrder(request)) => break request,
                    Some(other) => panic!("unexpected command: {other:?}"),
                    None => {
                        assert!(std::time::Instant::now() < deadline, "order {expected} missing");
                        client.do_work();
                    }
                }
            };
            let order_id = request.client_order_id;
            assert_eq!(order_id, expected);
            assert!(subscriber.rx.slots() < 256, "polled past the live batch limit");
        }
        assert_eq!(subscriber.dropped_messages(), 0);
        assert!(subscriber.poll().is_none());
    }

    #[test]
    #[ignore = "requires an isolated native Aeron Media Driver in AERON_DIR"]
    fn separate_ipc_order_sessions_isolate_an_uncommitted_claim() {
        assert_eq!(
            std::env::var("AERON_IPC_ORDER_SESSIONS").as_deref(),
            Ok("separate"),
            "run with AERON_IPC_ORDER_SESSIONS=separate"
        );
        let dir = std::env::var("AERON_DIR").expect("isolated AERON_DIR");
        let client = Arc::new(AeronClient::new(&dir).expect("Aeron client"));
        let channel = "aeron:ipc";
        let stream = 703204;
        let mut subscriber = AeronOrderSubscriber::new(client, channel, stream).unwrap();
        let first_client = Arc::new(AeronClient::new(&dir).expect("first desk client"));
        let second_client = Arc::new(AeronClient::new(&dir).expect("second desk client"));
        let first = DeskOrderPublisher::new(first_client.clone(), channel, stream).unwrap();
        let mut second = DeskOrderPublisher::new(second_client.clone(), channel, stream).unwrap();
        let DeskOrderPublication::Separate(first_session) = &first.publisher else {
            panic!("first desk did not register a separate session");
        };
        let DeskOrderPublication::Separate(second_session) = &second.publisher else {
            panic!("second desk did not register a separate session");
        };
        assert_ne!(first_session.session_id(), second_session.session_id());
        let connection_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !first_session.is_connected() || !second_session.is_connected() {
            assert!(
                std::time::Instant::now() < connection_deadline,
                "publishers failed to connect"
            );
            first_client.do_work();
            second_client.do_work();
            subscriber.do_work();
        }

        let request = NewOrderRequest {
            client_order_id: 42,
            participant_id: 2,
            price_ticks: 100,
            quantity_lots: 1,
            side: 0,
            time_in_force: 0,
            response_stream_id: 201,
            reduce_only: 0,
            _pad: [0; 9],
            symbol: crate::transport::pack_str16("BTC_USDT"),
        };
        let mut pending = first_session
            .try_claim(72)
            .expect("hold first desk's claim");
        let first_order = NewOrderRequest {
            client_order_id: 41,
            participant_id: 1,
            response_stream_id: 200,
            ..request
        };
        sbe::encode_new_order(&first_order, pending.as_mut_slice()).unwrap();
        second.publish_new_order(&request).unwrap();
        second
            .publish_cancel(&CancelOrderRequest {
                order_id: 42,
                participant_id: 2,
                response_stream_id: 201,
                _pad: [0; 4],
            })
            .unwrap();

        let mut receive = || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
            loop {
                subscriber.do_work();
                if let Some(command) = subscriber.poll() {
                    return Some(command);
                }
                if std::time::Instant::now() >= deadline {
                    return None;
                }
            }
        };
        let Some(InboundMsg::NewOrder(order)) = receive() else {
            pending.abort().expect("release first desk's claim");
            panic!("the first desk's uncommitted claim blocked the second desk");
        };
        let order_id = order.client_order_id;
        let response_stream = order.response_stream_id;
        assert_eq!((order_id, response_stream), (42, 201));

        let Some(InboundMsg::CancelOrder(cancel)) = receive() else {
            pending.abort().expect("release first desk's claim");
            panic!("the second desk's cancel did not follow its order");
        };
        let cancel_id = cancel.order_id;
        assert_eq!(cancel_id, 42);

        pending.commit().unwrap();
        let Some(InboundMsg::NewOrder(order)) = receive() else {
            panic!("the first desk's committed order did not arrive");
        };
        let order_id = order.client_order_id;
        assert_eq!(order_id, 41);
        assert_eq!(subscriber.dropped_messages(), 0);
    }

    #[test]
    fn order_inbound_callback_pushes_to_ring() {
        let (tx, mut rx) = RingBuffer::<InboundMsg>::new(4);
        let dropped = Arc::new(AtomicU64::new(0));
        let mut callback = OrderInboundCallback {
            tx,
            dropped: dropped.clone(),
        };

        let req = NewOrderRequest {
            client_order_id: 42,
            participant_id: 7,
            price_ticks: 10_125,      // 101.25 at tick=0.01
            quantity_lots: 3_500_000, // 3.5 at step=1e-6
            side: 0,
            time_in_force: 0,
            response_stream_id: 200,
            reduce_only: 0,
            _pad: [0; 9],
            symbol: *b"BTC_USDT\0\0\0\0\0\0\0\0",
        };
        let mut data = [0u8; 72];
        sbe::encode_new_order(&req, &mut data).unwrap();

        callback.on_data(&data);

        match rx.pop().unwrap() {
            InboundMsg::NewOrder(msg) => {
                let client_order_id = msg.client_order_id;
                let participant_id = msg.participant_id;
                assert_eq!(client_order_id, 42);
                assert_eq!(participant_id, 7);
            }
            InboundMsg::CancelOrder(_) => panic!("expected new order"),
        }
        assert_eq!(dropped.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn order_inbound_callback_counts_full_ring() {
        let (tx, mut rx) = RingBuffer::<InboundMsg>::new(1);
        let dropped = Arc::new(AtomicU64::new(0));
        let mut callback = OrderInboundCallback {
            tx,
            dropped: dropped.clone(),
        };

        let req = CancelOrderRequest {
            order_id: 9,
            participant_id: 42,
            response_stream_id: 200,
            _pad: [0; 4],
        };
        let mut data = [0u8; 32];
        sbe::encode_cancel_order(&req, &mut data).unwrap();

        callback.on_data(&data);
        callback.on_data(&data);

        assert!(matches!(rx.pop().unwrap(), InboundMsg::CancelOrder(_)));
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn order_update_callback_pushes_to_ring() {
        let (tx, mut rx) = RingBuffer::<crate::transport::OrderUpdateMsg>::new(4);
        let dropped = Arc::new(AtomicU64::new(0));
        let mut callback = OrderUpdateCallback {
            tx,
            dropped: dropped.clone(),
        };

        let msg = crate::transport::OrderUpdateMsg::accepted(11, 22, 33, 44);
        let mut data = [0u8; 80];
        sbe::encode_order_update(&msg, &mut data).unwrap();

        callback.on_data(&data);

        let got = rx.pop().unwrap();
        let order_id = got.order_id;
        let client_order_id = got.client_order_id;
        assert_eq!(order_id, 11);
        assert_eq!(client_order_id, 22);
        assert_eq!(dropped.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn trade_callback_pushes_to_ring() {
        let (tx, mut rx) = RingBuffer::<TradeNotification>::new(4);
        let dropped = Arc::new(AtomicU64::new(0));
        let mut callback = TradeNotificationCallback {
            tx,
            dropped: dropped.clone(),
        };

        let msg = TradeNotification {
            sequence: 1,
            taker_order_id: 2,
            maker_order_id: 3,
            price: 100.0,
            quantity: 0.5,
            side: 0,
            _pad: [0; 7],
            symbol: *b"BTC_USDT\0\0\0\0\0\0\0\0",
        };
        let mut data = [0u8; 72];
        sbe::encode_trade_notification(&msg, &mut data).unwrap();

        callback.on_data(&data);

        let got = rx.pop().unwrap();
        let sequence = got.sequence;
        let maker_order_id = got.maker_order_id;
        assert_eq!(sequence, 1);
        assert_eq!(maker_order_id, 3);
        assert_eq!(dropped.load(Ordering::Relaxed), 0);
    }
}
