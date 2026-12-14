use super::*;

pub(super) const ORDER_UPDATE_RING: usize = 1 << 22; // 4_194_304
pub(super) const TRADE_RING: usize = 1 << 22; // 4_194_304
// Depth events are periodic (every 10-50 ms from the engine), not burst-driven.
// DeskDepthMsg enum is ~12.9 KB (dominated by Level2SnapshotEvent with 400 levels).
// 5M entries × 12.9 KB × 3 rings ≈ 193 GB — was causing 10 GB RSS.
// 1024 is plenty: at 100 snapshots/s the public recv drains faster than they arrive.
pub(super) const DEPTH_RING: usize = 1_024;

// ============================================================================
// 柜台侧 - 发送委托到引擎 (Stream 1)
// ============================================================================

pub struct DeskOrderPublisher {
    pub(super) client: Arc<AeronClient>,
    pub(super) publisher: DeskOrderPublication,
}

pub(super) enum DeskOrderPublication {
    Shared(aeron_wrapper::Publisher),
    Separate(aeron_wrapper::ExclusivePublisher),
}

/// Whether this deployment uses one native order publication per desk and symbol.
pub fn separate_ipc_order_sessions_enabled(channel: &str) -> bool {
    channel == "aeron:ipc" && std::env::var("AERON_IPC_ORDER_SESSIONS").as_deref() == Ok("separate")
}

impl DeskOrderPublisher {
    pub fn new(client: Arc<AeronClient>, channel: &str, stream_id: i32) -> Result<Self, String> {
        let separate = separate_ipc_order_sessions_enabled(channel);
        // Archive replay relies on one total input order per symbol.
        if separate && super::super::journal::archive_config_from_env().is_some() {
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

    pub(super) fn publish_frame(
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
        req: &crate::wire::sbe::NewOrderRequest,
    ) -> Result<(), crate::TransportError> {
        self.publish_frame(72, |buf| {
            let _ = crate::wire::sbe::encode_new_order(req, buf);
        })
    }

    /// Try one claim so the caller can keep a backpressured order and service
    /// its other queues before retrying the same request.
    pub fn try_publish_new_order(&mut self, req: &NewOrderRequest) -> Result<(), TransportError> {
        self.try_publish_frame(72, |buf| {
            let _ = sbe::encode_new_order(req, buf);
        })
    }

    pub fn try_publish_cancel(&mut self, req: &sbe::CancelOrderRequest) -> Result<(), TransportError> {
        self.try_publish_frame(32, |buf| {
            let _ = sbe::encode_cancel_order(req, buf);
        })
    }

    fn try_publish_frame(&self, len: usize, encode: impl FnOnce(&mut [u8])) -> Result<(), TransportError> {
        let result = match &self.publisher {
            DeskOrderPublication::Shared(publisher) => publisher.claim_and_write(len, encode),
            DeskOrderPublication::Separate(publisher) => publisher.claim_and_write(len, encode),
        };
        result.map_err(|error| match error {
            AeronError::NotConnected => TransportError::Disconnected,
            AeronError::BackPressured => TransportError::BackPressured,
            _ => TransportError::Closed,
        })
    }

    pub fn publish_cancel(
        &mut self,
        req: &crate::wire::sbe::CancelOrderRequest,
    ) -> Result<(), crate::TransportError> {
        self.publish_frame(32, |buf| {
            let _ = crate::wire::sbe::encode_cancel_order(req, buf);
        })
    }
}

// ============================================================================
// 柜台侧 - 接收订单更新 (Stream 2)
// ============================================================================

pub(super) struct OrderUpdateCallback {
    pub(super) tx: Producer<crate::OrderUpdateMsg>,
    pub(super) dropped: Arc<AtomicU64>,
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
    pub(super) subscriber: Arc<Mutex<Box<aeron_wrapper::Subscriber<OrderUpdateCallback>>>>,
    pub(super) rx: Consumer<crate::OrderUpdateMsg>,
    pub(super) dropped: Arc<AtomicU64>,
    pub(super) last_reported_dropped: u64,
    pub(super) client: Arc<AeronClient>,
}

impl DeskOrderUpdateSubscriber {
    pub fn new(client: Arc<AeronClient>, channel: &str, stream_id: i32) -> Result<Self, String> {
        let (tx, rx) = RingBuffer::<crate::OrderUpdateMsg>::new(ORDER_UPDATE_RING);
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

    /// The Aeron client this subscriber's `do_work` drives.
    pub fn client(&self) -> &Arc<AeronClient> {
        &self.client
    }

    pub fn poll(&mut self) -> Option<crate::OrderUpdateMsg> {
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

pub(super) struct TradeNotificationCallback {
    pub(super) tx: Producer<TradeNotification>,
    pub(super) dropped: Arc<AtomicU64>,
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
    pub(super) subscriber: Arc<Mutex<Box<aeron_wrapper::Subscriber<TradeNotificationCallback>>>>,
    pub(super) rx: Consumer<TradeNotification>,
    pub(super) dropped: Arc<AtomicU64>,
    pub(super) last_reported_dropped: u64,
    pub(super) client: Arc<AeronClient>,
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

    /// The Aeron client this subscriber's `do_work` drives.
    pub fn client(&self) -> &Arc<AeronClient> {
        &self.client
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

pub(super) struct DepthCallback {
    pub(super) tx: Producer<DeskDepthMsg>,
    pub(super) dropped: Arc<AtomicU64>,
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
    pub(super) depth_sub: Arc<Mutex<Box<aeron_wrapper::Subscriber<DepthCallback>>>>,
    pub(super) depth50_sub: Arc<Mutex<Box<aeron_wrapper::Subscriber<DepthCallback>>>>,
    pub(super) level2_sub: Arc<Mutex<Box<aeron_wrapper::Subscriber<DepthCallback>>>>,
    pub(super) depth_rx: Consumer<DeskDepthMsg>,
    pub(super) depth50_rx: Consumer<DeskDepthMsg>,
    pub(super) level2_rx: Consumer<DeskDepthMsg>,
    pub(super) dropped: Arc<AtomicU64>,
    pub(super) client: Arc<AeronClient>,
    pub(super) poll_counter: u64,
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

    /// The Aeron client this subscriber's `do_work` drives.
    pub fn client(&self) -> &Arc<AeronClient> {
        &self.client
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
