use super::*;

pub(crate) fn publish_trade_side_pnl(
    persist: &impl PersistSink,
    taker_id: i64,
    maker_id: i64,
    taker_side: u8,
    order_id: i64,
    atoms: i64,
) {
    use lightning_transport::wire::persist_event::TradeSidePnlPayload;
    let (buy_order_id, sell_order_id) = if taker_side == 0 {
        (taker_id, maker_id)
    } else {
        (maker_id, taker_id)
    };
    publish_frame(persist, &PersistFrame::trade_side_pnl(TradeSidePnlPayload {
        buy_order_id, sell_order_id, order_id, realized_pnl_atoms: atoms,
    }));
}

// ── process_db_cmd: now sync, called directly from the recv-spin thread ──────
pub(crate) trait PersistSink {
    fn enqueue(&self, frame: PersistFrame);
}

impl PersistSink for Arc<crossbeam_queue::ArrayQueue<PersistFrame>> {
    fn enqueue(&self, frame: PersistFrame) {
        static PERSIST_DROPPED: AtomicU64 = AtomicU64::new(0);
        if self.push(frame).is_err() {
            let n = PERSIST_DROPPED.fetch_add(1, Ordering::Relaxed) + 1;
            if n % 100_000 == 0 {
                tracing::warn!("persist queue full — dropped {n} frames");
            }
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
pub(crate) fn push_spinning(queue: &crossbeam_queue::ArrayQueue<PersistFrame>, mut frame: PersistFrame) {
    while let Err(pending) = queue.push(frame) {
        frame = pending;
        std::hint::spin_loop();
    }
}

/// A sink that never drops a frame. Only for frames whose loss would lose
/// money (`TransferApplied`); everything else uses the dropping queue sink.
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
    kind: u8,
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
    let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(symbol);
    let event_kind = match kind {
        lightning_transport::order_update_kind::ACCEPTED => matching_event_kind::ACCEPTED,
        lightning_transport::order_update_kind::FILLED => matching_event_kind::FILLED,
        lightning_transport::order_update_kind::PARTIAL_FILL => {
            matching_event_kind::PARTIAL_FILL
        }
        lightning_transport::order_update_kind::CANCELLED => {
            matching_event_kind::CANCELLED
        }
        lightning_transport::order_update_kind::REJECTED => matching_event_kind::REJECTED,
        _ => return,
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
    } else if event_kind == matching_event_kind::ACCEPTED {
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
            event_kind,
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

pub(crate) fn account_set_payload(
    user_id: i64,
    asset: &str,
    balance: f64,
    frozen: f64,
) -> anyhow::Result<AccountSetPayload> {
    let balance_atoms = lightning_domain::money::AmountAtoms::from_f64_round(balance)?.atoms();
    let frozen_atoms = lightning_domain::money::AmountAtoms::from_f64_round(frozen)?.atoms();
    Ok(AccountSetPayload {
        user_id,
        asset: pack_str(asset),
        balance,
        frozen,
        balance_atoms,
        frozen_atoms,
    })
}

pub(crate) fn publish_matching_trade_event(persist: &impl PersistSink, trade: &SettleTradeEntry) {
    let symbol = unpack_str16(&trade.symbol).unwrap_or("BTC_USDT");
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
            event_kind: matching_event_kind::TRADE,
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
