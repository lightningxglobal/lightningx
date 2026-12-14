use super::*;

// ── process_db_cmd: now sync, called directly from the recv-spin thread ──────
pub(crate) trait PersistSink {
    fn enqueue(&self, frame: PersistFrame);
}

/// Frames of lossy kinds dropped because the persist queue was full.
fn persist_frames_dropped() -> &'static lightning_infra::metrics::Counter {
    static COUNTER: OnceLock<Arc<lightning_infra::metrics::Counter>> = OnceLock::new();
    COUNTER.get_or_init(|| lightning_infra::metrics::counter("persist_frames_dropped_total"))
}

/// Times a lossless frame found the persist queue full and spun until it
/// had room (D12 backpressure on the publishing thread).
fn persist_lossless_waits() -> &'static lightning_infra::metrics::Counter {
    static COUNTER: OnceLock<Arc<lightning_infra::metrics::Counter>> = OnceLock::new();
    COUNTER.get_or_init(|| lightning_infra::metrics::counter("persist_lossless_waits_total"))
}

/// D12: order, fill and transfer frames are never dropped — the publisher
/// spins until the queue has room. Every other kind is dropped (and
/// counted) when the queue is full.
impl PersistSink for Arc<crossbeam_queue::ArrayQueue<PersistFrame>> {
    fn enqueue(&self, frame: PersistFrame) {
        if frame.kind().is_some_and(PersistKind::is_lossless) {
            push_spinning(self, frame);
        } else if self.push(frame).is_err() {
            count_dropped_frame();
        }
    }
}

/// A sink behind a reference is the sink.
impl<T: PersistSink + ?Sized> PersistSink for &T {
    fn enqueue(&self, frame: PersistFrame) {
        (**self).enqueue(frame);
    }
}

/// No persist stream (standalone engine mode): nothing to publish.
impl<T: PersistSink> PersistSink for Option<T> {
    fn enqueue(&self, frame: PersistFrame) {
        if let Some(sink) = self {
            sink.enqueue(frame);
        }
    }
}

/// Frames staged under a lock, published after it. `A` is the inline
/// array: frames past it spill to the heap.
pub(crate) struct StagedFrames<A: smallvec::Array<Item = PersistFrame>>(
    std::cell::RefCell<smallvec::SmallVec<A>>,
);

/// Entry paths (tokio tasks, OMS order workers): 8 inline frames. Many of
/// these are held across an `.await`, so the inline array is part of the
/// task's future (8 × 152 B ≈ 1.2 KB).
pub(crate) type StagedPersistFrames = StagedFrames<[PersistFrame; 8]>;

/// Fill settlement on the dedicated return / market threads: 32 inline
/// frames (≈ 4.9 KB in that thread's frame, never in a future) keep a
/// normal taker sweep off the heap — per execution a fill, a trade row and
/// the margin frames; a longer burst spills.
pub(crate) type SettlementStagedFrames = StagedFrames<[PersistFrame; 32]>;

impl<A: smallvec::Array<Item = PersistFrame>> Default for StagedFrames<A> {
    fn default() -> Self {
        Self(std::cell::RefCell::new(smallvec::SmallVec::new()))
    }
}

impl<A: smallvec::Array<Item = PersistFrame>> PersistSink for StagedFrames<A> {
    fn enqueue(&self, frame: PersistFrame) {
        self.0.borrow_mut().push(frame);
    }
}

impl<A: smallvec::Array<Item = PersistFrame>> StagedFrames<A> {
    pub(crate) fn flush(&self, queue: &crossbeam_queue::ArrayQueue<PersistFrame>) {
        for frame in self.0.borrow_mut().drain(..) {
            push_spinning(queue, frame);
        }
    }

    /// Hands the staged frames to `sink`, in order. Called once the locks
    /// held while staging are released (D12: never publish under a lock).
    pub(crate) fn forward_to(&self, sink: &impl PersistSink) {
        for frame in self.0.borrow_mut().drain(..) {
            sink.enqueue(frame);
        }
    }
}

// ── D12 on tokio threads: admission gate + publishing that yields ────────────

/// Queue slots the admission gate keeps free (`persist_admits`), so frames
/// owed by orders already admitted find room without waiting:
///
/// * an entry enqueues at most 2 frames per order between its gate check and
///   its last enqueue (the row, and its rejected close on a refusal), a WS
///   batch at most 40 orders → 80 frames. Every entry checks the gate after
///   its last `.await` before the enqueue (the WS single order after
///   reserving its reply slot), and the only `.await` inside a window is
///   `publish_owed`, reached once the queue is already full; so at most one
///   window per tokio worker or OMS order worker is open at a time:
///   64 threads × 80 = 5,120 frames;
/// * the rest (3,072) covers the return path of the orders just admitted
///   (accepted row, account snapshot, terminal fill: 3 frames each).
///
/// A queue smaller than twice this keeps half of itself free instead.
pub(crate) const ADMISSION_HEADROOM_FRAMES: usize = 8_192;

pub(crate) fn admission_headroom(capacity: usize) -> usize {
    ADMISSION_HEADROOM_FRAMES.min(capacity / 2)
}

pub(crate) fn persist_has_headroom(queue: &crossbeam_queue::ArrayQueue<PersistFrame>) -> bool {
    queue.len() < queue.capacity() - admission_headroom(queue.capacity())
}

/// D12 admission gate, checked before an order gets an id or reserves
/// margin: `false` (answer system busy; no id, no row) once the persist
/// queue holds `capacity − headroom` frames or more.
pub(crate) fn persist_admits(queue: Option<&crossbeam_queue::ArrayQueue<PersistFrame>>) -> bool {
    let Some(queue) = queue else {
        return true;
    };
    let admits = persist_has_headroom(queue);
    if !admits {
        static COUNTER: OnceLock<Arc<lightning_infra::metrics::Counter>> = OnceLock::new();
        let refused = COUNTER
            .get_or_init(|| lightning_infra::metrics::counter("persist_admission_refusals_total"));
        refused.inc();
        let n = refused.get();
        if n == 1 || n % 10_000 == 0 {
            tracing::warn!(
                n,
                "persist queue near full: new orders refused as system busy"
            );
        }
    }
    admits
}

/// Yields `publish_owed` makes on a full queue before it sleeps between tries.
const OWED_YIELDS_BEFORE_SLEEP: u32 = 8;

/// Publishes frames staged on a tokio thread (or an OMS order worker's
/// `block_on`). A lossless frame that finds the queue full yields to the
/// runtime and retries, then sleeps 1 ms between tries once the stall
/// lasts — it is never dropped and never spins a worker;
/// other kinds drop and are counted, like [`PersistSink`] for the queue.
pub(crate) async fn publish_owed(
    queue: Option<&crossbeam_queue::ArrayQueue<PersistFrame>>,
    frames: StagedPersistFrames,
) {
    let Some(queue) = queue else {
        return;
    };
    for mut frame in frames.0.into_inner() {
        if !frame.kind().is_some_and(PersistKind::is_lossless) {
            if queue.push(frame).is_err() {
                count_dropped_frame();
            }
            continue;
        }
        let mut retries = 0u32;
        while let Err(pending) = queue.push(frame) {
            if retries == 0 {
                count_lossless_wait();
            }
            frame = pending;
            // A few yields ride out a burst; a longer writer stall sleeps,
            // so parked tasks do not pin every worker.
            if retries < OWED_YIELDS_BEFORE_SLEEP {
                tokio::task::yield_now().await;
            } else {
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            retries = retries.saturating_add(1);
        }
    }
}

// ── D12 on dedicated threads: spin, but keep the thread's conductors driven ──

thread_local! {
    /// Aeron clients this thread drives (conductor-invoker mode). A thread
    /// spinning in `push_spinning` keeps driving them, so a long wait never
    /// starves their conductors into a client liveness timeout.
    static SPIN_CONDUCTORS: std::cell::RefCell<smallvec::SmallVec<[Arc<aeron_wrapper::AeronClient>; 4]>> =
        std::cell::RefCell::new(smallvec::SmallVec::new());
}

/// Registers a client the calling (dedicated) thread drives, so its spins
/// on a full persist queue keep calling `do_work` on it. Each thread only
/// ever drives its own clients: no new concurrent driver.
pub(crate) fn drive_conductor_while_spinning(client: &Arc<aeron_wrapper::AeronClient>) {
    SPIN_CONDUCTORS.with(|clients| {
        let mut clients = clients.borrow_mut();
        if !clients.iter().any(|known| Arc::ptr_eq(known, client)) {
            clients.push(client.clone());
        }
    });
}

fn drive_spin_conductors() {
    SPIN_CONDUCTORS.with(|clients| {
        for client in clients.borrow().iter() {
            client.do_work();
        }
    });
}

fn count_dropped_frame() {
    let dropped = persist_frames_dropped();
    dropped.inc();
    let n = dropped.get();
    if n % 100_000 == 0 {
        tracing::warn!("persist queue full — dropped {n} frames");
    }
}

fn count_lossless_wait() {
    let waits = persist_lossless_waits();
    waits.inc();
    let n = waits.get();
    if n == 1 || n % 100_000 == 0 {
        tracing::warn!("persist queue full — lossless frame waiting for room (waits: {n})");
    }
}

/// Pushes `frame`, spinning while the queue is full: the frame is never
/// dropped. For dedicated threads only (tokio code uses `publish_owed`),
/// never under a lock. No yield, no sleep; the conductors the thread
/// registered (`drive_conductor_while_spinning`) are driven each turn. If
/// pg-writer stops draining for long, the thread stalls here until it
/// drains again (counted once per wait).
pub(crate) fn push_spinning(
    queue: &crossbeam_queue::ArrayQueue<PersistFrame>,
    mut frame: PersistFrame,
) {
    let mut waited = false;
    while let Err(pending) = queue.push(frame) {
        if !waited {
            waited = true;
            count_lossless_wait();
        }
        frame = pending;
        drive_spin_conductors();
        std::hint::spin_loop();
    }
}

/// A sink that never drops a frame, whatever its kind (the queue sink
/// already never drops a lossless kind).
pub(crate) struct SpinningQueue<'a>(pub(crate) &'a crossbeam_queue::ArrayQueue<PersistFrame>);

impl PersistSink for SpinningQueue<'_> {
    fn enqueue(&self, frame: PersistFrame) {
        push_spinning(self.0, frame);
    }
}

pub(crate) fn publish_frame(tx: &impl PersistSink, frame: &PersistFrame) {
    tx.enqueue(*frame);
}

pub(crate) fn publish_matching_order_event(
    tx: &impl PersistSink,
    response_stream_id: i32,
    msg: &OrderUpdateMsg,
    kind: OrderUpdateKind,
    meta: Option<&OrderRuntimeMeta>,
) {
    let OrderUpdateMsg { sequence, order_id, client_order_id, participant_id, fill_price,
        fill_qty, remaining_qty, timestamp: timestamp_ns, .. } = *msg;
    let source_symbol = lightning_transport::order_update_source_symbol(msg.source());
    let Some(symbol) = source_symbol.or_else(|| meta.and_then(|m| unpack_str16(&m.symbol)).filter(|s| !s.is_empty())) else {
        return;
    };
    // Listed: an order's symbol (entry rejects unlisted symbols; the boot preload refuses stored ones).
    let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(symbol);
    let event_kind = match kind {
        OrderUpdateKind::Accepted => MatchingEventKind::Accepted,
        OrderUpdateKind::Filled => MatchingEventKind::Filled,
        OrderUpdateKind::PartialFill => MatchingEventKind::PartialFill,
        OrderUpdateKind::Canceled => MatchingEventKind::Canceled,
        OrderUpdateKind::Rejected => MatchingEventKind::Rejected,
        OrderUpdateKind::TakerExecution | OrderUpdateKind::CancelRejected => return,
    };
    let event_order_id = if order_id == 0 {
        client_order_id
    } else {
        order_id
    };
    let price = if fill_price > 0.0 {
        fill_price
    } else {
        meta.map_or(0.0, |m| m.freeze_price)
    };
    let qty = if fill_qty > 0.0 {
        fill_qty
    } else {
        meta.map_or(0.0, |m| m.quantity)
    };
    let remaining = if remaining_qty > 0.0 {
        remaining_qty
    } else if event_kind == MatchingEventKind::Accepted {
        meta.map_or(0.0, |m| m.quantity)
    } else {
        0.0
    };
    let price_ticks = if price > 0.0 {
        rules
            .price_to_ticks(price)
            .unwrap_or_else(|_| (price / rules.price_tick).round() as i64)
    } else {
        0
    };
    let quantity_lots = rules
        .quantity_to_lots(qty)
        .unwrap_or_else(|_| (qty / rules.quantity_step).round() as i64);
    let remaining_lots = rules
        .quantity_to_lots(remaining)
        .unwrap_or_else(|_| (remaining / rules.quantity_step).round() as i64);
    publish_frame(
        tx,
        &PersistFrame::matching_event(MatchingEventPayload {
            sequence,
            response_stream_id,
            event_kind: event_kind.code(),
            order_id: event_order_id as i64,
            client_order_id: client_order_id as i64,
            participant_id: participant_id as i64,
            counterparty_order_id: 0,
            instrument_id: lightning_transport::wire::instruments::id_of(&pack_str(symbol)),
            price_ticks,
            quantity_lots,
            remaining_lots,
            ts_ns: timestamp_ns,
        }),
    );
}

// The split OMS dispatcher has already checked that the participant belongs to
// this shard. An untracked rejection can be audited without applying it to an
// account or pretending its unknown order terms are known.
pub(crate) fn audit_untracked_rejection(
    tx: &impl PersistSink, dispatched_to_owner: bool, stream: i32, msg: &OrderUpdateMsg,
) {
    if dispatched_to_owner && msg.kind() == Some(OrderUpdateKind::Rejected) {
        publish_matching_order_event(tx, stream, msg, OrderUpdateKind::Rejected, None);
    }
}

pub(crate) fn publish_matching_trade_event(persist: &impl PersistSink, trade: &SettleTradeEntry) {
    let symbol = unpack_str16(&trade.symbol).unwrap_or("BTC_USDT");
    // Listed: sent by an engine, which runs only SYMBOLS entries (checked at its boot).
    let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(symbol);
    let price_ticks = rules
        .price_to_ticks(trade.price)
        .unwrap_or_else(|_| (trade.price / rules.price_tick).round() as i64);
    let quantity_lots = rules
        .quantity_to_lots(trade.qty)
        .unwrap_or_else(|_| (trade.qty / rules.quantity_step).round() as i64);
    let ts_ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as u64 * 1_000)
        .unwrap_or(0);
    publish_frame(
        persist,
        &PersistFrame::matching_event(MatchingEventPayload {
            sequence: trade.sequence,
            response_stream_id: TRADE_STREAM,
            event_kind: MatchingEventKind::Trade.code(),
            order_id: trade.taker_id,
            client_order_id: 0,
            participant_id: trade.taker_uid,
            counterparty_order_id: trade.maker_id,
            instrument_id: lightning_transport::wire::instruments::id_of(&pack_str(symbol)),
            price_ticks,
            quantity_lots,
            remaining_lots: 0,
            ts_ns,
        }),
    );
}

pub(crate) fn publish_matching_command(
    oms_mode: bool,
    publisher: &mut DeskOrderPublisher,
    mut publish: impl FnMut(&mut DeskOrderPublisher) -> Result<(), lightning_transport::TransportError>,
) -> Result<(), lightning_transport::TransportError> {
    use lightning_transport::TransportError;
    loop {
        match publish(publisher) {
            Err(TransportError::BackPressured | TransportError::Disconnected) if oms_mode => {
                publisher.do_work();
                std::hint::spin_loop();
            }
            Err(TransportError::Closed) if oms_mode => {
                tracing::error!("OMS publication to matching closed");
                std::process::exit(1);
            }
            result => return result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_transport::wire::persist_event::OrderFillV2Payload;

    fn fill_frame(id: i64) -> PersistFrame {
        PersistFrame::order_fill_v2(OrderFillV2Payload {
            id,
            filled_atoms: 1,
            status: 3,
            reason: 0,
            _pad: [0; 6],
        })
    }

    fn lossy_frame() -> PersistFrame {
        PersistFrame::matching_event(MatchingEventPayload {
            sequence: 1,
            response_stream_id: 0,
            event_kind: MatchingEventKind::Accepted.code(),
            order_id: 1,
            client_order_id: 1,
            participant_id: 1,
            counterparty_order_id: 0,
            instrument_id: lightning_transport::wire::instruments::ensure(&pack_str("BTC_USDT")),
            price_ticks: 1,
            quantity_lots: 1,
            remaining_lots: 1,
            ts_ns: 1,
        })
    }

    #[test]
    fn owed_frames_back_off_with_a_sleep_during_a_long_stall() {
        // Paused time advances only while every task sleeps: a publisher
        // that only yielded would keep the drainer's timer from firing.
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .start_paused(true)
                .build()
                .unwrap();
            let queue = Arc::new(crossbeam_queue::ArrayQueue::new(1));
            assert!(queue.push(fill_frame(1)).is_ok());
            let staged = StagedPersistFrames::default();
            staged.enqueue(fill_frame(2));
            runtime.block_on(async {
                let publisher = tokio::spawn({
                    let queue = queue.clone();
                    async move { publish_owed(Some(&queue), staged).await }
                });
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                assert!(queue.pop().is_some());
                publisher.await.unwrap();
            });
            let _ = done_tx.send(queue.pop().and_then(|f| f.as_order_fill_v2()).map(|p| p.id));
        });
        let published = done_rx.recv_timeout(std::time::Duration::from_secs(10));
        assert_eq!(published, Ok(Some(2)), "the publisher must sleep, not spin");
    }

    /// D12 on tokio: an owed frame that finds the queue full yields to the
    /// runtime instead of spinning — on a one-thread runtime the task that
    /// drains the queue still runs — and the frame is published, not dropped.
    #[test]
    fn owed_frames_yield_while_the_queue_is_full() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let queue = Arc::new(crossbeam_queue::ArrayQueue::new(1));
        assert!(queue.push(fill_frame(1)).is_ok());
        let staged = StagedPersistFrames::default();
        staged.enqueue(fill_frame(2));
        staged.enqueue(lossy_frame());
        let dropped = persist_frames_dropped().get();
        let popped = runtime.block_on(async {
            let publisher = tokio::spawn({
                let queue = queue.clone();
                async move { publish_owed(Some(&queue), staged).await }
            });
            let drainer = tokio::spawn({
                let queue = queue.clone();
                async move {
                    loop {
                        if let Some(frame) = queue.pop() {
                            return frame;
                        }
                        tokio::task::yield_now().await;
                    }
                }
            });
            let popped = drainer.await.unwrap();
            publisher.await.unwrap();
            popped
        });
        assert_eq!(popped.as_order_fill_v2().map(|p| p.id), Some(1));
        assert_eq!(
            queue.pop().and_then(|f| f.as_order_fill_v2()).map(|p| p.id),
            Some(2)
        );
        assert!(
            queue.pop().is_none(),
            "the lossy frame found the queue full"
        );
        assert!(persist_frames_dropped().get() > dropped);
    }

    /// The admission gate closes at capacity − headroom.
    #[test]
    fn admission_gate_closes_at_capacity_minus_headroom() {
        assert_eq!(admission_headroom(1 << 20), ADMISSION_HEADROOM_FRAMES);
        assert_eq!(admission_headroom(64), 32);
        let queue = crossbeam_queue::ArrayQueue::new(64);
        for _ in 0..31 {
            assert!(queue.push(lossy_frame()).is_ok());
        }
        assert!(persist_admits(Some(&queue)));
        assert!(queue.push(lossy_frame()).is_ok());
        assert!(!persist_admits(Some(&queue)));
        assert!(
            persist_admits(None),
            "standalone: no persist stream, no gate"
        );
    }

    /// D12: a full queue holds an order frame back, never drops it.
    #[test]
    fn lossless_frames_wait_for_queue_space() {
        let queue = Arc::new(crossbeam_queue::ArrayQueue::new(1));
        assert!(queue.push(fill_frame(1)).is_ok());
        let waits = persist_lossless_waits().get();
        let publisher = {
            let queue = queue.clone();
            std::thread::spawn(move || queue.enqueue(fill_frame(2)))
        };
        std::thread::sleep(std::time::Duration::from_millis(10));
        assert!(
            !publisher.is_finished(),
            "the publisher waits while the queue is full"
        );
        let first = queue.pop().unwrap().as_order_fill_v2().unwrap();
        publisher.join().unwrap();
        let second = queue
            .pop()
            .expect("the waiting frame landed")
            .as_order_fill_v2()
            .unwrap();
        assert_eq!(({ first.id }, { second.id }), (1, 2));
        assert!(
            persist_lossless_waits().get() > waits,
            "the wait is counted"
        );
    }

    #[test]
    fn lossy_frames_drop_when_full() {
        let queue = Arc::new(crossbeam_queue::ArrayQueue::new(1));
        assert!(queue.push(fill_frame(1)).is_ok());
        let dropped = persist_frames_dropped().get();
        queue.enqueue(lossy_frame());
        assert!(persist_frames_dropped().get() > dropped, "drop counted");
        assert_eq!({ queue.pop().unwrap().as_order_fill_v2().unwrap().id }, 1);
        assert!(queue.pop().is_none(), "the lossy frame was dropped");
    }

    #[test]
    fn rejected_matching_event_uses_source_even_without_order_metadata() {
        lightning_transport::wire::instruments::ensure(&pack_str("ETH_USDT"));
        let queue = Arc::new(crossbeam_queue::ArrayQueue::new(1));
        let msg = OrderUpdateMsg::rejected(51, 9, OrderReason::InvalidSide, 1)
            .with_sequence(7).with_source(lightning_transport::order_update_source("ETH_USDT").unwrap());
        audit_untracked_rejection(&queue, false, 201, &msg);
        assert!(queue.is_empty());
        audit_untracked_rejection(&queue, true, 201, &msg);
        let event = queue.pop().unwrap().as_matching_event().unwrap();
        assert_eq!(lightning_transport::wire::instruments::symbol_of(event.instrument_id).as_ref().and_then(unpack_str16), Some("ETH_USDT"));
        assert_eq!(({ event.order_id }, { event.sequence }), (51, 7));
    }

    #[test]
    fn missing_persist_stream_publishes_nothing() {
        let none: Option<Arc<crossbeam_queue::ArrayQueue<PersistFrame>>> = None;
        none.enqueue(fill_frame(1));
        let some = Some(Arc::new(crossbeam_queue::ArrayQueue::new(1)));
        some.enqueue(fill_frame(2));
        assert_eq!(
            {
                some.as_ref()
                    .unwrap()
                    .pop()
                    .unwrap()
                    .as_order_fill_v2()
                    .unwrap()
                    .id
            },
            2
        );
    }
}
