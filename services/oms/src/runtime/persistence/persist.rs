use super::*;

pub(crate) fn publish_trade_side_pnl(
    persist: &impl PersistSink,
    taker_id: i64,
    maker_id: i64,
    taker_side: Side,
    order_id: i64,
    atoms: i64,
    fee_atoms: i64,
) {
    use lightning_transport::wire::persist_event::TradeSidePnlPayload;
    let (buy_order_id, sell_order_id) = match taker_side {
        Side::Buy => (taker_id, maker_id),
        Side::Sell => (maker_id, taker_id),
    };
    publish_frame(persist, &PersistFrame::trade_side_pnl(TradeSidePnlPayload {
        buy_order_id, sell_order_id, order_id, realized_pnl_atoms: atoms, fee_atoms,
    }));
}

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
            let dropped = persist_frames_dropped();
            dropped.inc();
            let n = dropped.get();
            if n % 100_000 == 0 {
                tracing::warn!("persist queue full — dropped {n} frames");
            }
        }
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

#[derive(Default)]
pub(crate) struct StagedPersistFrames(std::cell::RefCell<smallvec::SmallVec<[PersistFrame; 8]>>);

impl PersistSink for StagedPersistFrames {
    fn enqueue(&self, frame: PersistFrame) {
        self.0.borrow_mut().push(frame);
    }
}

impl StagedPersistFrames {
    pub(crate) fn flush(&self, queue: &crossbeam_queue::ArrayQueue<PersistFrame>) {
        for frame in self.0.borrow_mut().drain(..) {
            push_spinning(queue, frame);
        }
    }
}

/// Pushes `frame`, spinning while the queue is full: the frame is never dropped.
/// A pure spin (no yield, no sleep): dedicated threads make no syscalls.
/// If pg-writer stops draining for long, every thread publishing order
/// frames stalls here until it drains again (counted once per wait).
pub(crate) fn push_spinning(queue: &crossbeam_queue::ArrayQueue<PersistFrame>, mut frame: PersistFrame) {
    let mut waited = false;
    while let Err(pending) = queue.push(frame) {
        if !waited {
            waited = true;
            let waits = persist_lossless_waits();
            waits.inc();
            let n = waits.get();
            if n == 1 || n % 100_000 == 0 {
                tracing::warn!("persist queue full — lossless frame waiting for room (waits: {n})");
            }
        }
        frame = pending;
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

pub(crate) enum ReturnPersist<'a> {
    Desk(&'a Arc<crossbeam_queue::ArrayQueue<PersistFrame>>),
    Oms(&'a StagedPersistFrames),
}

impl PersistSink for ReturnPersist<'_> {
    fn enqueue(&self, frame: PersistFrame) {
        match self {
            Self::Desk(queue) => queue.enqueue(frame),
            Self::Oms(staged) => staged.enqueue(frame),
        }
    }
}

pub(crate) fn publish_frame(tx: &impl PersistSink, frame: &PersistFrame) {
    tx.enqueue(*frame);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn publish_matching_order_event(
    tx: &impl PersistSink,
    sequence: u64,
    response_stream_id: i32,
    kind: OrderUpdateKind,
    order_id: u64,
    client_order_id: u64,
    participant_id: u64,
    fill_price: f64,
    fill_qty: f64,
    remaining_qty: f64,
    timestamp_ns: u64,
    meta: &OrderRuntimeMeta,
) {
    let symbol = unpack_str16(&meta.symbol).unwrap_or("BTC_USDT");
    // Listed: an order's symbol (entry rejects unlisted symbols; the boot preload refuses stored ones).
    let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(symbol);
    let event_kind = match kind {
        OrderUpdateKind::Accepted => MatchingEventKind::Accepted,
        OrderUpdateKind::Filled => MatchingEventKind::Filled,
        OrderUpdateKind::PartialFill => MatchingEventKind::PartialFill,
        OrderUpdateKind::Canceled => MatchingEventKind::Canceled,
        OrderUpdateKind::Rejected => MatchingEventKind::Rejected,
        OrderUpdateKind::TakerExecution => return,
    };
    let event_order_id = if order_id == 0 {
        client_order_id
    } else {
        order_id
    };
    let price = if fill_price > 0.0 {
        fill_price
    } else {
        meta.freeze_price
    };
    let qty = if fill_qty > 0.0 { fill_qty } else { meta.quantity };
    let remaining = if remaining_qty > 0.0 {
        remaining_qty
    } else if event_kind == MatchingEventKind::Accepted {
        meta.quantity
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
            _pad: [0; 3],
            order_id: event_order_id as i64,
            client_order_id: client_order_id as i64,
            participant_id: participant_id as i64,
            counterparty_order_id: 0,
            symbol: pack_str(symbol),
            price_ticks,
            quantity_lots,
            remaining_lots,
            ts_ns: timestamp_ns,
        }),
    );
}

pub(crate) fn publish_matching_trade_event(persist: &impl PersistSink, trade: &SettleTradeEntry) {
    let symbol = unpack_str16(&trade.symbol).unwrap_or("BTC_USDT");
    // Listed: sent by an engine, which runs only SYMBOLS entries (checked at its boot).
    let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(symbol);
    let price_ticks = rules.price_to_ticks(trade.price)
        .unwrap_or_else(|_| (trade.price / rules.price_tick).round() as i64);
    let quantity_lots = rules.quantity_to_lots(trade.qty)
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
            _pad: [0; 3],
            order_id: trade.taker_id,
            client_order_id: 0,
            participant_id: trade.taker_uid,
            counterparty_order_id: trade.maker_id,
            symbol: pack_str(symbol),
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
        PersistFrame::order_fill_v2(OrderFillV2Payload { id, filled_atoms: 1, status: 3, reason: 0, _pad: [0; 6] })
    }

    fn lossy_frame() -> PersistFrame {
        PersistFrame::matching_event(MatchingEventPayload {
            sequence: 1, response_stream_id: 0, event_kind: MatchingEventKind::Accepted.code(), _pad: [0; 3],
            order_id: 1, client_order_id: 1, participant_id: 1, counterparty_order_id: 0,
            symbol: pack_str("BTC_USDT"), price_ticks: 1, quantity_lots: 1, remaining_lots: 1, ts_ns: 1,
        })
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
        assert!(!publisher.is_finished(), "the publisher waits while the queue is full");
        let first = queue.pop().unwrap().as_order_fill_v2().unwrap();
        publisher.join().unwrap();
        let second = queue.pop().expect("the waiting frame landed").as_order_fill_v2().unwrap();
        assert_eq!(({ first.id }, { second.id }), (1, 2));
        assert!(persist_lossless_waits().get() > waits, "the wait is counted");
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
    fn missing_persist_stream_publishes_nothing() {
        let none: Option<Arc<crossbeam_queue::ArrayQueue<PersistFrame>>> = None;
        none.enqueue(fill_frame(1));
        let some = Some(Arc::new(crossbeam_queue::ArrayQueue::new(1)));
        some.enqueue(fill_frame(2));
        assert_eq!({ some.as_ref().unwrap().pop().unwrap().as_order_fill_v2().unwrap().id }, 2);
    }
}
