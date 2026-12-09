use super::*;

pub(super) const PERSIST_RING: usize = 16 * 1024;

pub struct PersistPublisher {
    pub(super) client: Arc<AeronClient>,
    pub(super) publisher: DeskOrderPublication,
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
            client
                .add_exclusive_publication(channel, stream_id)
                .map(DeskOrderPublication::Separate)
        } else {
            client
                .add_publication(channel, stream_id)
                .map(DeskOrderPublication::Shared)
        }
        .map_err(|e| format!("Failed to add persist publication: {e:?}"))?;
        tracing::info!(
            stream_id,
            exclusive,
            frame_size = PERSIST_FRAME_SIZE,
            "persist publication ready"
        );
        Ok(Self { client, publisher })
    }

    pub fn do_work(&self) {
        self.client.do_work();
    }

    pub fn publish(&mut self, frame: &PersistFrame) -> Result<(), TransportError> {
        let bytes = frame.as_bytes();
        let write = |buf: &mut [u8]| buf.copy_from_slice(bytes);
        match &mut self.publisher {
            DeskOrderPublication::Shared(publisher) => {
                publish_with_retry_claim(publisher, bytes.len(), write)
            }
            DeskOrderPublication::Separate(publisher) => {
                publish_with_retry_claim(publisher, bytes.len(), write)
            }
        }
    }
}

pub(super) struct PersistCallback {
    pub(super) tx: Producer<PersistFrame>,
    pub(super) dropped: Arc<AtomicU64>,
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
    pub(super) subscriber:
        Arc<Mutex<Box<aeron_wrapper::Subscriber<PersistCallback, ImageTracker>>>>,
    pub(super) rx: Consumer<PersistFrame>,
    pub(super) dropped: Arc<AtomicU64>,
    pub(super) last_reported_dropped: u64,
    pub(super) client: Arc<AeronClient>,
    pub(super) image_live: Arc<std::sync::atomic::AtomicI64>,
    pub(super) image_ever: Arc<AtomicU64>,
    pub(super) image_joins: Arc<Mutex<Vec<(i32, i64)>>>,
}

/// Current raw OMS publication incarnations for one subscription.
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct OrderImages {
    // Session ID to (original publication registration ID, image join position).
    pub live: std::collections::BTreeMap<i32, (i64, i64)>,
    pub revision: u64,
    pub invalid: bool,
}

impl OrderImages {
    pub(super) fn available(&mut self, session: i32, publication: i64, join: i64) {
        if self.live.insert(session, (publication, join)).is_some() { self.invalid = true; }
        self.revision += 1;
    }

    pub(super) fn unavailable(&mut self, publication: i64) {
        self.live.retain(|_, (id, _)| *id != publication);
        self.revision += 1;
    }
}

#[derive(Default)]
pub(super) struct TrackedImages {
    pub state: Mutex<OrderImages>,
    pub revision: AtomicU64,
}

/// Lifecycle hook counting live images. A bounded archive replay closes its
/// image when the configured length has been delivered, so
/// "saw an image, now zero live" == replay complete — event-driven, no
/// quiet-period heuristic.
pub struct ImageTracker {
    pub(super) tracked: Option<Arc<TrackedImages>>,
    pub(super) live: Arc<std::sync::atomic::AtomicI64>,
    pub(super) ever: Arc<AtomicU64>,
    /// session_id → join position of every image seen on this
    /// subscription. The journal replay boundary: frames recorded BEFORE a
    /// session's join position must come from replay, frames at/after it
    /// arrive via the live image — no overlap, no gap.
    pub(super) joins: Arc<Mutex<Vec<(i32, i64)>>>,
}

impl aeron_wrapper::LifecycleCallbacks for ImageTracker {
    fn on_image_available(&mut self, image: *mut aeron_wrapper::bindings::aeron::aeron_image_t) {
        self.live.fetch_add(1, Ordering::Relaxed);
        self.ever.fetch_add(1, Ordering::Relaxed);
        unsafe {
            let mut c: aeron_wrapper::bindings::aeron::aeron_image_constants_t = std::mem::zeroed();
            if aeron_wrapper::bindings::aeron::aeron_image_constants(image, &mut c) == 0 {
                self.joins.lock().push((c.session_id, c.join_position));
                if let Some(tracked) = &self.tracked {
                    let mut state = tracked.state.lock();
                    state.available(c.session_id, c.correlation_id, c.join_position);
                    tracked.revision.store(state.revision, Ordering::Release);
                }
            } else if let Some(tracked) = &self.tracked {
                let mut state = tracked.state.lock();
                state.invalid = true;
                state.revision += 1;
                tracked.revision.store(state.revision, Ordering::Release);
            }
        }
    }
    fn on_image_unavailable(&mut self, image: *mut aeron_wrapper::bindings::aeron::aeron_image_t) {
        self.live.fetch_sub(1, Ordering::Relaxed);
        if let Some(tracked) = &self.tracked {
            let mut state = tracked.state.lock();
            unsafe {
                let mut c = std::mem::zeroed();
                if aeron_wrapper::bindings::aeron::aeron_image_constants(image, &mut c) == 0 {
                    state.unavailable(c.correlation_id);
                } else {
                    state.invalid = true;
                    state.revision += 1;
                }
            }
            tracked.revision.store(state.revision, Ordering::Release);
        }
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
                    tracked: None,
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
        self.image_ever.load(Ordering::Relaxed) > 0 && self.image_live.load(Ordering::Relaxed) <= 0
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
