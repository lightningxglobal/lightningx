use super::*;

pub(crate) fn publish_order_update(
    publishers: &mut [AeronOrderUpdatePublisher],
    sequences: &mut [u64],
    stream_id: i32,
    msg: &OrderUpdateMsg,
    live: bool,
    epoch: i64,
    capture: &mut Option<Vec<ExecutionEvent>>,
) {
    let _ = try_publish_order_update(publishers, sequences, stream_id, msg, live, epoch, capture);
}

/// [`publish_order_update`], returning the error when Aeron refused the
/// frame.
pub(crate) fn try_publish_order_update(
    publishers: &mut [AeronOrderUpdatePublisher],
    sequences: &mut [u64],
    stream_id: i32,
    msg: &OrderUpdateMsg,
    live: bool,
    epoch: i64,
    capture: &mut Option<Vec<ExecutionEvent>>,
) -> Result<(), lightning_transport::TransportError> {
    // Journal-replay / standby mode: state is being rebuilt or shadowed,
    // nothing leaves the process — and the per-stream sequence must not
    // advance for messages that were never sent.
    if !live && capture.is_none() {
        return Ok(());
    }
    let idx = response_stream_index(stream_id, publishers.len());
    let mut sequenced = *msg;
    if let Some(seq) = sequences.get_mut(idx) {
        *seq += 1;
        // Fencing: epoch in the high 16 bits — consumers drop output from
        // any epoch lower than the highest they have seen (zombie leader).
        sequenced.sequence = lightning_infra::leader::stamp_epoch(epoch, *seq);
    }
    if let Some(events) = capture {
        events.push(ExecutionEvent::OrderUpdate(stream_id, sequenced));
        Ok(())
    } else {
        publishers[idx].publish(&sequenced)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::boot::BootClose;

    #[test]
    fn boot_close_is_an_admin_canceled_cancel_of_the_remaining_quantity() {
        let msg = boot_close_update(&BootClose { order_id: 11, user_id: 7, remaining_qty: 0.5 }, 5);
        let got = (msg.kind(), msg.engine_cancel_reason(), msg.order_id, msg.participant_id, msg.fill_qty, msg.timestamp);
        let canceled = Some(lightning_model::OrderUpdateKind::Canceled);
        assert_eq!(got, (canceled, Some(OrderReason::AdminCanceled), 11, 7, 0.5, 5));
    }
}
