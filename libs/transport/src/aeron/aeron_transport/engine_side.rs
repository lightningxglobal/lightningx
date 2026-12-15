use super::*;

// Bumped to 5 M each so even sustained 100 K msg/s × 50 s pile-ups don't
// drop. Memory cost: ORDER_INBOUND × 3 engines ≈ 1.2 GB, plus others ≈ 2.3 GB
// total — fine on a modern host, prevents the silent-drop failure mode
// where the engine inbound ring full triggers a recv-spin stall → engine
// ou_pub spin → conductor timeout → entire Aeron client death.
pub(super) const ORDER_INBOUND_RING: usize = 1 << 22; // 4_194_304

const LIVE_ORDER_FRAGMENT_LIMIT: usize = 256;

// ============================================================================
// 入站订阅者 - 接收委托
// ============================================================================

/// The callback dispatches by template. Both forms own their bytes after poll returns.
pub trait InboundOrderFrame: Sized + 'static {
    const TRACK_IMAGES: bool = false;
    fn from_new_order(data: &[u8]) -> Option<Self>;
    fn from_cancel_order(data: &[u8]) -> Option<Self>;
    fn with_position(self, _session_id: i32, _end_position: i64) -> Self { self }
}

/// Retains the original OMS image position until the sequencer consumes this frame.
pub struct PositionedOrder<T> {
    pub body: T,
    pub session_id: i32,
    pub end_position: i64,
}

impl<T: InboundOrderFrame> InboundOrderFrame for PositionedOrder<T> {
    const TRACK_IMAGES: bool = true;
    fn from_new_order(data: &[u8]) -> Option<Self> {
        T::from_new_order(data).map(Self::unpositioned)
    }
    fn from_cancel_order(data: &[u8]) -> Option<Self> {
        T::from_cancel_order(data).map(Self::unpositioned)
    }
    fn with_position(mut self, session_id: i32, end_position: i64) -> Self {
        self.session_id = session_id;
        self.end_position = end_position;
        self
    }
}

impl<T> PositionedOrder<T> {
    fn unpositioned(body: T) -> Self {
        Self { body, session_id: 0, end_position: NO_POSITION }
    }
}

impl InboundOrderFrame for InboundMsg {
    fn from_new_order(data: &[u8]) -> Option<Self> {
        crate::wire::sbe::decode_new_order(data).map(Self::NewOrder)
    }
    fn from_cancel_order(data: &[u8]) -> Option<Self> {
        crate::wire::sbe::decode_cancel_order(data).map(Self::CancelOrder)
    }
}

pub(super) struct OrderInboundCallback<T = InboundMsg> {
    pub(super) tx: Producer<T>,
    pub(super) dropped: Arc<AtomicU64>,
    pub(super) marks: Arc<FrameMarks>,
}

/// How far the order stream has been delivered to the engine, and which
/// already-applied frames to drop. Shared by the subscription callback and
/// [`AeronOrderSubscriber`]; both run on the symbol thread, so the atomics
/// are only there to share the values, never contended.
///
/// Positions are Aeron stream positions at the END of a frame: the same
/// coordinates as the archive's recording of the stream, which a snapshot
/// is tagged with and a restart replays from.
#[derive(Debug)]
pub struct FrameMarks {
    session: AtomicI32,
    /// End position of the last delivered frame; `NO_POSITION` until one.
    position: AtomicI64,
    skip_session: AtomicI32,
    /// Frames of `skip_session` ending at or before this are dropped;
    /// `NO_POSITION` drops nothing.
    skip_through: AtomicI64,
}

const NO_POSITION: i64 = i64::MIN;

impl Default for FrameMarks {
    fn default() -> Self {
        Self {
            session: AtomicI32::new(0),
            position: AtomicI64::new(NO_POSITION),
            skip_session: AtomicI32::new(0),
            skip_through: AtomicI64::new(NO_POSITION),
        }
    }
}

impl FrameMarks {
    /// (session, end position) of the last frame handed to the engine.
    pub fn delivered_through(&self) -> Option<(i32, i64)> {
        let position = self.position.load(Ordering::Relaxed);
        (position != NO_POSITION).then(|| (self.session.load(Ordering::Relaxed), position))
    }

    /// Drop the frames of `session` that end at or before `position`: a
    /// restored snapshot already holds them.
    pub fn skip_through(&self, session: i32, position: i64) {
        self.skip_session.store(session, Ordering::Relaxed);
        self.skip_through.store(position, Ordering::Relaxed);
    }

    #[inline]
    fn already_applied(&self, session: i32, position: i64) -> bool {
        position <= self.skip_through.load(Ordering::Relaxed)
            && session == self.skip_session.load(Ordering::Relaxed)
    }
}

/// The last delivered frame is the last applied one only once no
/// delivered frame waits in the ring (`pending`).
pub(super) fn applied_through(pending: bool, marks: &FrameMarks) -> Option<(i32, i64)> {
    if pending {
        None
    } else {
        marks.delivered_through()
    }
}

impl<T: InboundOrderFrame> PollCallback for OrderInboundCallback<T> {
    const FRAME_POSITION: bool = true;

    fn on_frame(&mut self, data: &[u8], session_id: i32, position: i64) {
        if self.marks.already_applied(session_id, position) {
            return;
        }
        self.enqueue(data, session_id, position);
        self.marks.session.store(session_id, Ordering::Relaxed);
        self.marks.position.store(position, Ordering::Relaxed);
    }

    fn on_data(&mut self, data: &[u8]) {
        self.enqueue(data, 0, NO_POSITION);
    }
}

impl<T: InboundOrderFrame> OrderInboundCallback<T> {
    fn enqueue(&mut self, data: &[u8], session_id: i32, end_position: i64) {
        if data.len() < 8 { return; }
        let template = u16::from_le_bytes([data[2], data[3]]);
        let body = match template {
            1 => T::from_new_order(data),
            2 => T::from_cancel_order(data),
            _ => return,
        };
        if let Some(body) = body {
            if self.tx.push(body.with_position(session_id, end_position)).is_err() {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        } else if template == 1 {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            tracing::warn!("NewOrder frame failed decode: len={} head={:02x?}",
                data.len(), &data[..data.len().min(24)]);
        }
    }
}

pub struct AeronOrderSubscriber<T: InboundOrderFrame = InboundMsg> {
    tracked: Option<Arc<TrackedImages>>,
    pub(super) subscriber:
        Arc<Mutex<Box<aeron_wrapper::Subscriber<OrderInboundCallback<T>, ImageTracker>>>>,
    pub(super) rx: Consumer<T>,
    pub(super) dropped: Arc<AtomicU64>,
    pub(super) last_reported_dropped: u64,
    pub(super) client: Arc<AeronClient>,
    pub(super) image_live: Arc<std::sync::atomic::AtomicI64>,
    pub(super) image_ever: Arc<AtomicU64>,
    pub(super) image_joins: Arc<Mutex<Vec<(i32, i64)>>>,
    pub(super) marks: Arc<FrameMarks>,
}

impl AeronOrderSubscriber {
    pub fn new(client: Arc<AeronClient>, channel: &str, stream_id: i32) -> Result<Self, String> {
        // Return to matching before decoding a large ready IPC backlog.
        Self::with_limits(client, channel, stream_id, LIVE_ORDER_FRAGMENT_LIMIT, ORDER_INBOUND_RING)
    }

    pub fn new_for_replay(
        client: Arc<AeronClient>,
        channel: &str,
        stream_id: i32,
    ) -> Result<Self, String> {
        Self::with_limits(client, channel, stream_id, 10_000, ORDER_INBOUND_RING)
    }
}

impl<T: InboundOrderFrame> AeronOrderSubscriber<T> {
    pub fn for_frames(client: Arc<AeronClient>, channel: &str, stream_id: i32) -> Result<Self, String> {
        // poll_frame drains the ring before polling all Aeron images under one fragment budget.
        Self::with_limits(client, channel, stream_id, LIVE_ORDER_FRAGMENT_LIMIT, LIVE_ORDER_FRAGMENT_LIMIT)
    }

    fn with_limits(
        client: Arc<AeronClient>,
        channel: &str,
        stream_id: i32,
        fragment_limit: usize,
        capacity: usize,
    ) -> Result<Self, String> {
        let (tx, rx) = RingBuffer::<T>::new(capacity);
        let dropped = Arc::new(AtomicU64::new(0));
        let marks = Arc::new(FrameMarks::default());
        let live = Arc::new(std::sync::atomic::AtomicI64::new(0));
        let ever = Arc::new(AtomicU64::new(0));
        let joins: Arc<Mutex<Vec<(i32, i64)>>> = Arc::new(Mutex::new(Vec::new()));

        let tracked = T::TRACK_IMAGES.then(|| Arc::new(TrackedImages::default()));
        let subscriber = client
            .add_subscription(
                channel,
                stream_id,
                fragment_limit,
                OrderInboundCallback {
                    tx,
                    dropped: dropped.clone(),
                    marks: marks.clone(),
                },
                ImageTracker {
                    tracked: tracked.clone(),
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
            tracked,
            subscriber: Arc::new(Mutex::new(subscriber)),
            rx,
            dropped,
            last_reported_dropped: 0,
            client,
            image_live: live,
            image_ever: ever,
            image_joins: joins,
            marks,
        })
    }

    /// (session, end position) of the last frame the engine has applied:
    /// the last one delivered, once every delivered frame has been taken
    /// from the ring. `None` while frames wait in the ring or before any
    /// frame — a snapshot must not be tagged then.
    pub fn applied_through(&self) -> Option<(i32, i64)> {
        applied_through(self.has_pending(), &self.marks)
    }

    /// Delivered frames still waiting in the inbound ring.
    pub fn has_pending(&self) -> bool {
        !self.rx.is_empty()
    }

    /// Drop this subscription's frames of `session` ending at or before
    /// `position` (already in a restored snapshot). Set before polling.
    pub fn skip_through(&self, session: i32, position: i64) {
        self.marks.skip_through(session, position);
    }

    /// Images currently live on this subscription (one per publisher).
    pub fn live_images(&self) -> i64 {
        self.image_live.load(Ordering::Relaxed)
    }

    /// Bounded-replay completion (see PersistSubscriber::replay_image_closed).
    pub fn replay_image_closed(&self) -> bool {
        self.image_ever.load(Ordering::Relaxed) > 0 && self.image_live.load(Ordering::Relaxed) <= 0
    }

    /// (session_id, join_position) of every live image seen so far — the
    /// per-session replay upper bound (see ImageTracker docs).
    pub fn image_joins(&self) -> Vec<(i32, i64)> {
        self.image_joins.lock().clone()
    }

    pub fn poll_frame(&mut self) -> Option<T> {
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

    pub fn dropped_messages(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

impl<T: InboundOrderFrame> AeronOrderSubscriber<PositionedOrder<T>> {
    pub fn image_revision(&self) -> u64 {
        self.tracked.as_ref().unwrap().revision.load(Ordering::Acquire)
    }

    pub fn current_images(&self) -> OrderImages {
        self.tracked.as_ref().unwrap().state.lock().clone()
    }

    /// Preserve the input cut: this call never polls Aeron.
    pub fn peek_prefetched(&self) -> Option<&PositionedOrder<T>> { self.rx.peek().ok() }

    pub fn pop_prefetched(&mut self) -> Option<PositionedOrder<T>> { self.rx.pop().ok() }
}

impl OrderSubscriber for AeronOrderSubscriber {
    fn do_work(&mut self) {
        self.client.do_work();
    }

    fn poll(&mut self) -> Option<InboundMsg> { self.poll_frame() }

    fn is_connected(&self) -> bool {
        self.subscriber.lock().is_connected()
    }
}

// ============================================================================
// 出站发布者 - 发送订单更新
// ============================================================================

// Only an unclaimed frame may be retried. An ambiguous commit error stops this worker.
fn try_required(publisher: &aeron_wrapper::Publisher, size: usize, write: impl FnOnce(&mut [u8])) -> bool {
    let mut claim = match publisher.try_claim(size) {
        Ok(claim) => claim,
        Err(AeronError::BackPressured | AeronError::NotConnected) => return false,
        Err(error) => panic!("required publication unavailable: {error}"),
    };
    write(claim.as_mut_slice());
    claim.commit().expect("uncertain mandatory output publication");
    true
}

/// One attempt, never waiting. false means Aeron cannot take it now (back-pressured or no
/// subscriber yet): keep the message and try again. ADMIN_ACTION is retried inside the wrapper.
/// Any other failure means the publication is unusable, which is not something to retry silently.
fn try_required_soft(publisher: &aeron_wrapper::Publisher, size: usize, write: impl FnOnce(&mut [u8])) -> bool {
    let mut claim = match publisher.try_claim(size) {
        Ok(claim) => claim,
        Err(AeronError::BackPressured | AeronError::NotConnected) => return false,
        Err(error) => panic!("publication unusable: {error}"),
    };
    write(claim.as_mut_slice());
    claim.commit().expect("uncertain output publication");
    true
}

pub struct AeronOrderUpdatePublisher {
    pub(super) client: Arc<AeronClient>,
    required: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    source: u8,
    pending: std::collections::VecDeque<(OrderUpdateMsg, crate::trace::UpdateStamp)>,
    pub(super) publisher: aeron_wrapper::Publisher,
}

impl AeronOrderUpdatePublisher {
    pub fn for_symbol(mut self, symbol: &str) -> Self {
        self.source = crate::order_update_source(symbol).expect("listed matcher response source");
        self
    }
    pub fn require_delivery(&mut self, pending: std::sync::Arc<std::sync::atomic::AtomicBool>) { self.required = Some(pending); }
    pub fn flush_pending(&mut self) -> bool {
        while let Some((msg, stamp)) = self.pending.front() {
            if !try_required(&self.publisher, 80, |buf| { sbe::encode_order_update(msg, buf).unwrap(); }) { return false; }
            stamp.committed();
            self.pending.pop_front();
        }
        true
    }
    pub fn delivery_required(&self) -> bool { self.required.is_some() }
    /// Retry the answers that Aeron could not take, oldest first, without waiting.
    pub fn flush_backlog(&mut self) {
        while let Some((msg, stamp)) = self.pending.front() {
            if !try_required_soft(&self.publisher, 80, |buf| { sbe::encode_order_update(msg, buf).unwrap(); }) { return; }
            stamp.committed();
            self.pending.pop_front();
        }
    }
    /// One non-blocking attempt: false when Aeron is back-pressured or not connected. For
    /// answers the sender would rather drop than wait for.
    pub fn try_publish(&mut self, msg: &OrderUpdateMsg) -> bool {
        let tagged = msg.with_source(self.source);
        try_required_soft(&self.publisher, 80, |buf| { sbe::encode_order_update(&tagged, buf).unwrap(); })
    }
    pub fn stream_session(&self) -> (i32, i32) { (self.publisher.stream_id(), self.publisher.session_id()) }
    pub fn new(client: Arc<AeronClient>, channel: &str, stream_id: i32) -> Result<Self, String> {
        let publisher = client
            .add_publication(channel, stream_id)
            .map_err(|e| format!("Failed to add publication: {:?}", e))?;

        // 立即返回，不等待连接（官方pattern）
        use tracing::info;
        info!("✓ Order update publisher created on stream {}", stream_id);

        Ok(Self { client, publisher, source: 0, required: None, pending: Default::default() })
    }
}

impl OrderUpdatePublisher for AeronOrderUpdatePublisher {
    fn do_work(&mut self) {
        self.client.do_work();
    }

    fn publish(&mut self, msg: &OrderUpdateMsg) -> Result<(), TransportError> {
        self.publish_traced(msg, &mut crate::trace::UpdateTrace::new(0))
    }
}

impl AeronOrderUpdatePublisher {
    pub fn publish_traced(&mut self, msg: &OrderUpdateMsg, trace: &mut crate::trace::UpdateTrace) -> Result<(), TransportError> {
        use tracing::info;
        // Stamp at delivery so captures and deterministic journal replay retain
        // the same bytes as historical logs. Buffered retries keep this source.
        let stamp = trace.take(msg);
        let tagged = msg.with_source(self.source);
        let msg = &tagged;
        if let Some(blocked) = &self.required {
            if !self.pending.is_empty() || !try_required(&self.publisher, 80, |buf| { sbe::encode_order_update(msg, buf).unwrap(); }) {
                self.pending.push_back((*msg, stamp));
                blocked.store(true, std::sync::atomic::Ordering::Relaxed);
            } else {
                stamp.committed();
            }
            return Ok(());
        }
        // Never spin on back-pressure: keep the answer, in order, and retry on the next call.
        self.flush_backlog();
        if !self.pending.is_empty() || !try_required_soft(&self.publisher, 80, |buf| { sbe::encode_order_update(msg, buf).unwrap(); }) {
            self.pending.push_back((*msg, stamp));
            if self.pending.len() == 65_536 { info!("[AeronOrderUpdatePublisher] {} answers are waiting for the consumer", self.pending.len()); }
        } else {
            stamp.committed();
        }
        Ok(())
    }
}

// ============================================================================
// 出站发布者 - 发送成交通知
// ============================================================================

pub struct AeronTradePublisher {
    pub(super) client: Arc<AeronClient>,
    required: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    pending: std::collections::VecDeque<TradeNotification>,
    pub(super) publisher: aeron_wrapper::Publisher,
}

impl AeronTradePublisher {
    pub fn require_delivery(&mut self, pending: std::sync::Arc<std::sync::atomic::AtomicBool>) { self.required = Some(pending); }
    pub fn flush_pending(&mut self) -> bool {
        while let Some(msg) = self.pending.front() {
            if !try_required(&self.publisher, 72, |buf| { sbe::encode_trade_notification(msg, buf).unwrap(); }) { return false; }
            self.pending.pop_front();
        }
        true
    }
    /// Retry the notifications that Aeron could not take, oldest first, without waiting.
    pub fn flush_backlog(&mut self) {
        while let Some(msg) = self.pending.front() {
            if !try_required_soft(&self.publisher, 72, |buf| { sbe::encode_trade_notification(msg, buf).unwrap(); }) { return; }
            self.pending.pop_front();
        }
    }
    pub fn delivery_required(&self) -> bool { self.required.is_some() }
    pub fn stream_session(&self) -> (i32, i32) { (self.publisher.stream_id(), self.publisher.session_id()) }
    pub fn new(client: Arc<AeronClient>, channel: &str, stream_id: i32) -> Result<Self, String> {
        let publisher = client
            .add_publication(channel, stream_id)
            .map_err(|e| format!("Failed to add publication: {:?}", e))?;

        // 立即返回，不等待连接（官方pattern）
        use tracing::info;
        info!("✓ Trade publisher created on stream {}", stream_id);

        Ok(Self { client, publisher, required: None, pending: Default::default() })
    }
}

impl TradePublisher for AeronTradePublisher {
    fn do_work(&mut self) {
        self.client.do_work();
    }

    fn publish(&mut self, msg: &TradeNotification) -> Result<(), TransportError> {
        if let Some(blocked) = &self.required {
            if !self.pending.is_empty() || !try_required(&self.publisher, 72, |buf| { sbe::encode_trade_notification(msg, buf).unwrap(); }) {
                self.pending.push_back(*msg);
                blocked.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            return Ok(());
        }
        self.flush_backlog();
        if !self.pending.is_empty() || !try_required_soft(&self.publisher, 72, |buf| { sbe::encode_trade_notification(msg, buf).unwrap(); }) {
            self.pending.push_back(*msg);
        }
        Ok(())
    }
}

// ============================================================================
// 出站发布者 - 发送行情数据
// ============================================================================

pub struct AeronMarketDataPublisher {
    pub(super) client: Arc<AeronClient>,
    pub(super) depth_publisher: aeron_wrapper::Publisher,
    pub(super) depth50_publisher: aeron_wrapper::Publisher,
    pub(super) level2_publisher: aeron_wrapper::Publisher,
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
