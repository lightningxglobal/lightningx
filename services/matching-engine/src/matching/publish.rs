use super::*;
pub(crate) use lightning_transport::trace::UpdateTrace;

pub(crate) fn publish_order_update(
    publishers: &mut [AeronOrderUpdatePublisher],
    sequences: &mut [u64],
    stream_id: i32,
    msg: &OrderUpdateMsg,
    live: bool,
    epoch: i64,
    capture: &mut Option<Vec<ExecutionEvent>>,
    trace: &mut UpdateTrace,
) {
    // Journal-replay / standby mode: state is being rebuilt or shadowed,
    // nothing leaves the process — and the per-stream sequence must not
    // advance for messages that were never sent.
    if !live && capture.is_none() && publishers.first().is_some_and(|p| !p.delivery_required()) {
        return;
    }
    let idx = response_stream_index(stream_id, sequences.len());
    let mut sequenced = *msg;
    if let Some(seq) = sequences.get_mut(idx) {
        *seq += 1;
        // Fencing: epoch in the high 16 bits — consumers drop output from
        // any epoch lower than the highest they have seen (zombie leader).
        sequenced.sequence = lightning_infra::leader::stamp_epoch(epoch, *seq);
    }
    if let Some(events) = capture {
        events.push(ExecutionEvent::OrderUpdate(stream_id, sequenced));
    } else if live {
        let _ = publishers[idx].publish_traced(&sequenced, trace);
    }
}

/// The CANCELED update that closes a stored order at boot: reason
/// admin_canceled, for the order's stored remaining quantity (all of it, so
/// the OMS waits for no fill, and a single desk owns the update even with
/// the user offline).
pub(crate) fn boot_close_update(close: &crate::boot::BootClose, ts: u64) -> OrderUpdateMsg {
    OrderUpdateMsg::cancelled(close.order_id, 0, close.user_id, close.remaining_qty, ts)
        .with_cancel_reason(OrderReason::AdminCanceled)
}

/// A halted symbol's answer to an input (crossed book at boot): a new
/// order is rejected `instrument_not_trading` on the request's response
/// stream; a cancel gets no answer. Neither touches the book.
pub(crate) fn halted_reply(msg: &InboundMsg, ts: u64) -> Option<(i32, OrderUpdateMsg)> {
    match msg {
        InboundMsg::NewOrder(req) => Some((
            req.response_stream_id,
            OrderUpdateMsg::rejected(
                req.client_order_id,
                req.participant_id,
                OrderReason::InstrumentNotTrading,
                ts,
            ),
        )),
        InboundMsg::CancelOrder(_) => None,
    }
}

/// The answer to a command refused under overload (the matcher or its WAL is behind), before it
/// is sequenced: a new order is rejected `system_busy`, a cancel is rejected without touching
/// the order. It carries no output sequence and never enters the log.
pub(crate) fn overload_reply(msg: &InboundMsg, ts: u64) -> (i32, OrderUpdateMsg) {
    match msg {
        InboundMsg::NewOrder(req) => (
            req.response_stream_id,
            OrderUpdateMsg::rejected(req.client_order_id, req.participant_id, OrderReason::SystemBusy, ts),
        ),
        InboundMsg::CancelOrder(req) => (
            req.response_stream_id,
            OrderUpdateMsg::cancel_rejected(req.order_id, req.participant_id, OrderReason::SystemBusy, ts),
        ),
    }
}

/// How long after its thread starts a symbol thread keeps retrying the
/// boot closes Aeron refused (typically: the publication to a running OMS
/// is not linked yet on the first loop, e.g. UDP setup). An OMS that starts
/// later is to catch up from the engine's future Redpanda copy instead.
pub(crate) const BOOT_CLOSE_RETRY: Duration = Duration::from_secs(5);

/// Publishes the boot close `close` on response stream index `idx`. The
/// stream's sequence advances only when Aeron takes the frame, so a refused
/// attempt (retried on a later loop) leaves no sequence gap. Returns whether
/// it was published. No allocation.
pub(crate) fn publish_boot_close<P: OrderUpdatePublisher>(
    publishers: &mut [P],
    sequences: &mut [u64],
    idx: usize,
    close: &crate::boot::BootClose,
    epoch: i64,
    ts: u64,
) -> bool {
    let msg = boot_close_update(close, ts).with_sequence(lightning_infra::leader::stamp_epoch(
        epoch,
        sequences[idx] + 1,
    ));
    let published = publishers[idx].publish(&msg).is_ok();
    if published {
        sequences[idx] += 1;
    }
    published
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::boot::BootClose;
    use lightning_transport::TransportError;

    struct FakePublisher {
        connected: bool,
        sent: Vec<OrderUpdateMsg>,
    }

    impl OrderUpdatePublisher for FakePublisher {
        fn publish(&mut self, msg: &OrderUpdateMsg) -> Result<(), TransportError> {
            if !self.connected {
                return Err(TransportError::Disconnected);
            }
            self.sent.push(*msg);
            Ok(())
        }
        fn do_work(&mut self) {}
    }

    #[test]
    fn a_halted_symbol_rejects_a_new_order_on_its_stream_and_ignores_a_cancel() {
        let order = lightning_transport::wire::sbe::NewOrderRequest {
            client_order_id: 31,
            participant_id: 7,
            price_ticks: 100,
            quantity_lots: 1,
            side: 1,
            time_in_force: 1,
            response_stream_id: 202,
            reduce_only: 0,
            _pad: [0; 9],
            symbol: *b"SOL_USDT\0\0\0\0\0\0\0\0",
        };
        let (stream, msg) =
            halted_reply(&InboundMsg::NewOrder(order), 9).expect("a new order is answered");
        let rejected = Some(lightning_model::OrderUpdateKind::Rejected);
        let got = (
            stream,
            msg.kind(),
            msg.exact_reason,
            msg.client_order_id,
            msg.participant_id,
            msg.timestamp,
        );
        assert_eq!(
            got,
            (
                202,
                rejected,
                OrderReason::InstrumentNotTrading.code(),
                31,
                7,
                9
            )
        );
        let cancel = lightning_transport::wire::sbe::CancelOrderRequest {
            order_id: 5,
            participant_id: 7,
            response_stream_id: 202,
            _pad: [0; 4],
        };
        assert!(halted_reply(&InboundMsg::CancelOrder(cancel), 9).is_none());
    }

    /// A refused boot close spends no sequence number; once the stream
    /// takes it, it goes out with the next sequence.
    #[test]
    fn a_refused_boot_close_leaves_no_sequence_gap() {
        let close = BootClose {
            order_id: 11,
            user_id: 7,
            remaining_qty: 0.5,
        };
        let mut pubs = [FakePublisher {
            connected: false,
            sent: Vec::new(),
        }];
        let mut seqs = [3_u64];
        assert!(!publish_boot_close(&mut pubs, &mut seqs, 0, &close, 0, 5));
        assert!(!publish_boot_close(&mut pubs, &mut seqs, 0, &close, 0, 5));
        assert_eq!(seqs, [3]);
        pubs[0].connected = true;
        assert!(publish_boot_close(&mut pubs, &mut seqs, 0, &close, 0, 5));
        assert_eq!(seqs, [4]);
        let sent: Vec<_> = pubs[0]
            .sent
            .iter()
            .map(|m| (m.order_id, m.sequence, m.engine_cancel_reason()))
            .collect();
        assert_eq!(sent, vec![(11, 4, Some(OrderReason::AdminCanceled))]);
    }

    #[test]
    fn boot_close_is_an_admin_canceled_cancel_of_the_remaining_quantity() {
        let msg = boot_close_update(
            &BootClose {
                order_id: 11,
                user_id: 7,
                remaining_qty: 0.5,
            },
            5,
        );
        let got = (
            msg.kind(),
            msg.engine_cancel_reason(),
            msg.order_id,
            msg.participant_id,
            msg.fill_qty,
            msg.timestamp,
        );
        let canceled = Some(lightning_model::OrderUpdateKind::Canceled);
        assert_eq!(
            got,
            (canceled, Some(OrderReason::AdminCanceled), 11, 7, 0.5, 5)
        );
    }
}
