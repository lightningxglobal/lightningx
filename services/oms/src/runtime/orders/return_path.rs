use super::*;

pub(crate) struct OrderUpdateFence {
    pub(crate) last_order_update_epoch: u16,
    pub(crate) last_order_update_seq: u64,
    pub(crate) fenced_drop_count: u64,
    pub(crate) order_update_gap_count: u64,
    pub(crate) m_fenced: Arc<lightning_infra::metrics::Counter>,
    pub(crate) m_gaps: Arc<lightning_infra::metrics::Counter>,
}

impl OrderUpdateFence {
    pub(crate) fn new() -> Self {
        Self {
            last_order_update_epoch: 0,
            last_order_update_seq: 0,
            fenced_drop_count: 0,
            order_update_gap_count: 0,
            m_fenced: lightning_infra::metrics::counter("desk_fenced_drops_total"),
            m_gaps: lightning_infra::metrics::counter("desk_order_update_gaps_total"),
        }
    }

    pub(crate) fn observe(&mut self, sequence: u64, desk_id: u64) -> bool {
        if sequence != 0 {
            // Fencing: high 16 bits carry the leader epoch.
            // Output from an epoch BELOW the highest seen is
            // a zombie ex-leader — drop the message entirely.
            let (epoch, seq) = lightning_infra::leader::split_epoch(sequence);
            if epoch < self.last_order_update_epoch {
                self.fenced_drop_count += 1;
                self.m_fenced.inc();
                if self.fenced_drop_count == 1 || self.fenced_drop_count % 1024 == 0 {
                    tracing::warn!(
                        "FENCED: dropped order_update from stale epoch {} (current {}), total {}",
                        epoch,
                        self.last_order_update_epoch,
                        self.fenced_drop_count
                    );
                }
                return false;
            }
            if epoch > self.last_order_update_epoch {
                tracing::info!(
                    "leader epoch {} → {} (failover); sequence tracking reset",
                    self.last_order_update_epoch,
                    epoch
                );
                self.last_order_update_epoch = epoch;
                self.last_order_update_seq = 0;
            }
            let expected = self.last_order_update_seq.saturating_add(1);
            if seq != expected {
                self.order_update_gap_count += 1;
                self.m_gaps.inc();
                if self.order_update_gap_count == 1 || self.order_update_gap_count % 1024 == 0 {
                    tracing::warn!(
                        "order_update sequence gap desk={} expected={} got={} gaps={}",
                        desk_id,
                        expected,
                        seq,
                        self.order_update_gap_count
                    );
                }
            }
            self.last_order_update_seq = seq;
        }
        true
    }
}

pub(crate) enum OmsReturnEvent {
    Order(OrderUpdateMsg),
    Trade(SettleTradeEntry),
}

impl OmsReturnEvent {
    pub(crate) fn user_id(&self) -> i64 {
        match self {
            Self::Order(msg) => msg.participant_id as i64,
            Self::Trade(trade) => trade.maker_uid,
        }
    }
}

pub(crate) fn oms_cancel_waits_for_fill(
    cache: &DashMap<u64, OrderRuntimeMeta>,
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
