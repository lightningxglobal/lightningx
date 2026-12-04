use super::*;

pub(super) fn publish_order_update(
    publishers: &mut [AeronOrderUpdatePublisher],
    sequences: &mut [u64],
    stream_id: i32,
    msg: &OrderUpdateMsg,
    live: bool,
    epoch: i64,
    capture: &mut Option<Vec<ExecutionEvent>>,
) {
    // Journal-replay / standby mode: state is being rebuilt or shadowed,
    // nothing leaves the process — and the per-stream sequence must not
    // advance for messages that were never sent.
    if !live && capture.is_none() {
        return;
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
    } else {
        let _ = publishers[idx].publish(&sequenced);
    }
}
