use super::*;

pub(super) const COUNTER_FORWARD_RING: usize = 65_536;

// ============================================================================
// 柜台 ↔ 柜台 - 转发 wrong-owner 私有请求/响应
// ============================================================================

pub struct CounterForwardPublisher {
    pub(super) client: Arc<AeronClient>,
    pub(super) publisher: aeron_wrapper::Publisher,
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

pub(super) struct CounterForwardCallback {
    pub(super) tx: Producer<CounterForwardMsg>,
    pub(super) dropped: Arc<AtomicU64>,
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
    pub(super) subscriber: Arc<Mutex<Box<aeron_wrapper::Subscriber<CounterForwardCallback>>>>,
    pub(super) rx: Consumer<CounterForwardMsg>,
    pub(super) dropped: Arc<AtomicU64>,
    pub(super) last_reported_dropped: u64,
    pub(super) client: Arc<AeronClient>,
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

    /// The Aeron client this subscriber's `do_work` drives.
    pub fn client(&self) -> &Arc<AeronClient> {
        &self.client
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
