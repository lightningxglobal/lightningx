use super::*;

// Bumped to 5 M each so even sustained 100 K msg/s × 50 s pile-ups don't
// drop. Memory cost: ORDER_INBOUND × 3 engines ≈ 1.2 GB, plus others ≈ 2.3 GB
// total — fine on a modern host, prevents the silent-drop failure mode
// where the engine inbound ring full triggers a recv-spin stall → engine
// ou_pub spin → conductor timeout → entire Aeron client death.
pub(super) const ORDER_INBOUND_RING: usize = 1 << 22; // 4_194_304

// ============================================================================
// 入站订阅者 - 接收委托
// ============================================================================

pub(super) struct OrderInboundCallback {
    pub(super) tx: Producer<InboundMsg>,
    pub(super) dropped: Arc<AtomicU64>,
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
                if let Some(req) = crate::wire::sbe::decode_new_order(data) {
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
                if let Some(req) = crate::wire::sbe::decode_cancel_order(data) {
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
    pub(super) subscriber: Arc<Mutex<Box<aeron_wrapper::Subscriber<OrderInboundCallback, ImageTracker>>>>,
    pub(super) rx: Consumer<InboundMsg>,
    pub(super) dropped: Arc<AtomicU64>,
    pub(super) last_reported_dropped: u64,
    pub(super) client: Arc<AeronClient>,
    pub(super) image_live: Arc<std::sync::atomic::AtomicI64>,
    pub(super) image_ever: Arc<AtomicU64>,
    pub(super) image_joins: Arc<Mutex<Vec<(i32, i64)>>>,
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

    pub(super) fn with_fragment_limit(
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
    pub(super) client: Arc<AeronClient>,
    pub(super) publisher: aeron_wrapper::Publisher,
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

    fn is_connected(&self) -> bool {
        self.publisher.is_connected()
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
    pub(super) client: Arc<AeronClient>,
    pub(super) publisher: aeron_wrapper::Publisher,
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
