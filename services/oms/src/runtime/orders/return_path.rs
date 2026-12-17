use super::*;

#[derive(Clone, Copy, Default)]
struct OutputCursor {
    epoch: u16,
    sequence: u64,
}

pub(crate) struct OrderUpdateFence {
    cursors: [OutputCursor; 256],
    legacy_source: u8,
    pub(crate) fenced_drop_count: u64,
    pub(crate) order_update_gap_count: u64,
    pub(crate) m_fenced: Arc<lightning_infra::metrics::Counter>,
    pub(crate) m_gaps: Arc<lightning_infra::metrics::Counter>,
}

impl OrderUpdateFence {
    pub(crate) fn new() -> Self {
        let legacy_source = std::env::var("SYMBOLS").ok().and_then(|v| {
            let mut symbols = v.split(',').map(str::trim).filter(|s| !s.is_empty());
            let first = symbols.next()?;
            if symbols.next().is_none() { lightning_transport::order_update_source(first) } else { None }
        }).unwrap_or(0);
        Self::new_with_legacy_source(legacy_source)
    }

    fn new_with_legacy_source(legacy_source: u8) -> Self {
        Self {
            cursors: [OutputCursor::default(); 256],
            legacy_source,
            fenced_drop_count: 0,
            order_update_gap_count: 0,
            m_fenced: lightning_infra::metrics::counter("desk_fenced_drops_total"),
            m_gaps: lightning_infra::metrics::counter("desk_order_update_gaps_total"),
        }
    }

    pub(crate) fn observe(&mut self, source: u8, sequence: u64, desk_id: u64) -> bool {
        if sequence != 0 {
            let source = if source == 0 { self.legacy_source } else { source };
            let cursor = &mut self.cursors[usize::from(source)];
            // Fencing: high 16 bits carry the leader epoch.
            // Output from an epoch BELOW the highest seen is
            // a zombie ex-leader — drop the message entirely.
            let (epoch, seq) = lightning_infra::leader::split_epoch(sequence);
            if epoch < cursor.epoch {
                self.fenced_drop_count += 1;
                self.m_fenced.inc();
                if self.fenced_drop_count == 1 || self.fenced_drop_count % 1024 == 0 {
                    tracing::warn!(
                        "FENCED: dropped order_update from stale epoch {} (current {}), total {}",
                        epoch,
                        cursor.epoch,
                        self.fenced_drop_count
                    );
                }
                return false;
            }
            if epoch > cursor.epoch {
                tracing::info!(
                    "leader epoch {} → {} (failover); sequence tracking reset",
                    cursor.epoch,
                    epoch
                );
                cursor.epoch = epoch;
                cursor.sequence = 0;
            }
            let expected = cursor.sequence.saturating_add(1);
            if seq != expected {
                self.order_update_gap_count += 1;
                self.m_gaps.inc();
                if self.order_update_gap_count == 1 || self.order_update_gap_count % 1024 == 0 {
                    tracing::warn!(
                        "order_update sequence gap desk={} source={source} expected={} got={} gaps={}",
                        desk_id,
                        expected,
                        seq,
                        self.order_update_gap_count
                    );
                }
            }
            cursor.sequence = seq;
        }
        true
    }
}

pub(crate) enum OmsReturnEvent {
    Order(OrderUpdateMsg, i64),
    Trade(SettleTradeEntry),
}

impl OmsReturnEvent {
    #[cfg(test)]
    pub(crate) fn order(msg: OrderUpdateMsg) -> Self {
        Self::Order(msg, 0)
    }

    pub(crate) fn user_id(&self) -> i64 {
        match self {
            Self::Order(msg, _) => msg.participant_id as i64,
            Self::Trade(trade) => trade.maker_uid,
        }
    }
}

pub(crate) fn oms_cancel_waits_for_fill(
    cache: &crate::runtime::OrderIndex<OrderRuntimeMeta>,
    msg: &OrderUpdateMsg,
) -> bool {
    let order_id = msg.order_id;
    if msg.kind() != Some(OrderUpdateKind::Canceled) || msg.fill_qty <= 0.0 {
        return false;
    }
    let Some(meta) = runtime_meta(cache, order_id) else {
        return false;
    };
    if meta.user_id != msg.participant_id as i64 {
        return false;
    }
    let symbol = unpack_str16(&meta.symbol).unwrap_or("BTC_USDT");
    // Listed: an order's symbol (entry rejects unlisted symbols; the boot preload refuses stored ones).
    let rules = lightning_domain::symbol_rules::SymbolRules::for_symbol(symbol);
    let (Ok(total), Ok(filled), Ok(cancelled)) = (
        rules.quantity_to_lots(meta.quantity),
        if meta.filled > 0.0 {
            rules.quantity_to_lots(meta.filled)
        } else {
            Ok(0)
        },
        rules.quantity_to_lots(msg.fill_qty),
    ) else {
        return false;
    };
    filled < total.saturating_sub(cancelled)
}

/// The matcher also returns zero for an absent order; a maker fill can be
/// on its way on a separate stream. Actual cancel commands get client id
/// zero. Keep explicit terminal updates and the pending-trigger recovery cancel.
pub(crate) fn oms_ignores_unconfirmed_cancel(
    cache: &crate::runtime::OrderIndex<OrderRuntimeMeta>,
    engine: &lightning_domain::risk::RiskEngine,
    msg: &OrderUpdateMsg,
) -> bool {
    msg.kind() == Some(OrderUpdateKind::Canceled)
        && msg.fill_qty == 0.0
        && msg.client_order_id == 0
        && msg.engine_cancel_reason().is_none()
        && !runtime_meta(cache, msg.order_id).is_some_and(|meta|
            meta.user_id == msg.participant_id as i64
            && meta.recovered_pending_trigger
            && meta.filled == 0.0
            && meta.cancel_reason != Some(OrderReason::LiquidationCanceled)
            && !engine.accounts.get(&meta.user_id).is_some_and(|account| account.liquidation_blocked))
}

/// The model reason of an engine REJECTED update: the exact byte when set,
/// else the coarse wire code (older engines). The coarse "not filled" code
/// is narrowed by the order's own time-in-force (`fok_not_filled`,
/// `post_only_would_take`, else `ioc_remainder`). A reject with neither (0,
/// the retired 6, a corrupt frame) reads as `engine_unavailable` and is
/// counted.
pub(crate) fn engine_reject_reason(
    msg: &lightning_transport::OrderUpdateMsg,
    time_in_force: TimeInForce,
) -> OrderReason {
    if let Some(exact) = OrderReason::from_code(msg.exact_reason) {
        return exact;
    }
    match lightning_transport::reject_reason_from_wire(msg.reject_reason) {
        Some(OrderReason::IocRemainder) => match time_in_force {
            TimeInForce::FOK => OrderReason::FokNotFilled,
            TimeInForce::PostOnly => OrderReason::PostOnlyWouldTake,
            TimeInForce::GTC | TimeInForce::IOC => OrderReason::IocRemainder,
        },
        Some(reason) => reason,
        None => {
            static WITHOUT_REASON: OnceLock<Arc<lightning_infra::metrics::Counter>> =
                OnceLock::new();
            WITHOUT_REASON
                .get_or_init(|| lightning_infra::metrics::counter("engine_reject_without_reason"))
                .inc();
            OrderReason::EngineUnavailable
        }
    }
}

/// A trade notification whose taker side byte is not a wire side code is
/// dropped (settling it on a guessed side would corrupt positions); counted.
pub(crate) fn count_unknown_side_trade(sequence: u64, side_byte: u8) {
    static DROPPED: OnceLock<Arc<lightning_infra::metrics::Counter>> = OnceLock::new();
    let counter =
        DROPPED.get_or_init(|| lightning_infra::metrics::counter("trade_unknown_side_dropped"));
    counter.inc();
    let n = counter.get();
    if n == 1 || n % 10_000 == 0 {
        tracing::error!("trade {sequence} with unknown side byte {side_byte} dropped (total {n})");
    }
}

pub(crate) fn send_oms_return<T>(sender: &crossbeam_channel::Sender<T>, mut event: T) {
    loop {
        match sender.try_send(event) {
            Ok(()) => return,
            Err(crossbeam_channel::TrySendError::Full(pending)) => {
                event = pending;
                std::hint::spin_loop();
            }
            Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
                panic!("OMS matching return consumer disconnected");
            }
        }
    }
}

#[cfg(test)]
mod engine_reject_reason_tests {
    use super::*;

    #[test]
    fn matching_authorities_fence_only_their_own_symbol() {
        let mut f = OrderUpdateFence::new_with_legacy_source(1);
        let seq = lightning_infra::leader::stamp_epoch;
        assert!(f.observe(0, seq(1, 1), 0));
        assert!(f.observe(1, seq(1, 2), 0));
        assert!(f.observe(2, seq(1, 1), 0));
        assert!(f.observe(1, seq(2, 1), 0));
        assert!(f.observe(2, seq(1, 2), 0));
        assert!(!f.observe(0, seq(1, 3), 0));
        assert!(!f.observe(1, seq(1, 3), 0));
        assert!(f.observe(2, seq(1, 4), 0));
        assert_eq!(f.order_update_gap_count, 1);
        assert_eq!(f.fenced_drop_count, 2);
    }

    #[test]
    fn engine_reject_reason_maps_codes() {
        use lightning_transport::OrderUpdateMsg;
        let coarse = |code: u8| {
            // A frame from an engine that predates the exact byte.
            let mut msg = OrderUpdateMsg::rejected(1, 2, OrderReason::SystemBusy, 3);
            msg.reject_reason = code;
            msg.exact_reason = 0;
            engine_reject_reason(&msg, TimeInForce::GTC)
        };
        let unknown = lightning_infra::metrics::counter("engine_reject_without_reason");
        let before = unknown.get();
        // Old engine wire codes (unchanged on the wire).
        assert_eq!(
            coarse(2),
            OrderReason::SystemBusy,
            "neutral, not invalid_quantity"
        );
        assert_eq!(coarse(3), OrderReason::IocRemainder);
        assert_eq!(coarse(4), OrderReason::EngineSymbolMismatch);
        assert_eq!(coarse(7), OrderReason::PriceOutOfBand);
        assert_eq!(coarse(8), OrderReason::AboveMaxOrderQty);
        assert_eq!(coarse(9), OrderReason::TooManyOpenOrders);
        assert_eq!(coarse(10), OrderReason::CircuitBreaker);
        // New engines: the exact byte wins over the shared coarse code.
        for reason in [
            OrderReason::InvalidQuantity,
            OrderReason::InvalidSide,
            OrderReason::FokNotFilled,
        ] {
            assert_eq!(
                engine_reject_reason(&OrderUpdateMsg::rejected(1, 2, reason, 3), TimeInForce::IOC),
                reason
            );
        }
        assert_eq!(unknown.get(), before, "known codes are not counted");
        assert_eq!(coarse(0), OrderReason::EngineUnavailable);
        assert_eq!(coarse(6), OrderReason::EngineUnavailable);
        assert_eq!(coarse(200), OrderReason::EngineUnavailable);
        assert!(
            unknown.get() >= before + 3,
            "reasonless rejects are counted"
        );
    }
}
