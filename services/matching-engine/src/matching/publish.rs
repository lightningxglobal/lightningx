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

/// The boot closes still owed on each response stream (index = stream
/// index), every close on every stream: the engine cannot know which OMS
/// shard owns a stored order's user (the shard count is the OMS's), and an
/// OMS shard drops updates for users it does not own.
pub(crate) fn boot_closes_per_stream(closes: &[crate::boot::BootClose], streams: usize) -> Vec<Vec<crate::boot::BootClose>> {
    vec![closes.to_vec(); if closes.is_empty() { 0 } else { streams }]
}

/// Publishes the owed boot closes on each stream whose OMS has subscribed:
/// the engine boots before the OMS, and a frame published without a
/// subscriber is lost. A close leaves `owed` only once published, so one
/// refused by back-pressure is retried on the next call. Each is a
/// CANCELED update with reason admin_canceled for the order's stored
/// remaining quantity: all of it, so the OMS waits for no fill (and a
/// single desk owns the update even with the user offline). Returns how
/// many are still owed. No allocation.
pub(crate) fn publish_boot_closes<P: OrderUpdatePublisher>(
    publishers: &mut [P],
    sequences: &mut [u64],
    owed: &mut [Vec<crate::boot::BootClose>],
    epoch: i64,
    ts: u64,
) -> usize {
    let mut still_owed = 0;
    for ((publisher, sequence), closes) in publishers.iter_mut().zip(sequences.iter_mut()).zip(owed.iter_mut()) {
        if !closes.is_empty() && publisher.is_connected() {
            let mut sent = 0;
            for close in closes.iter() {
                let msg = OrderUpdateMsg::cancelled(close.order_id, 0, close.user_id, close.remaining_qty, ts)
                    .with_cancel_reason(OrderReason::AdminCanceled)
                    .with_sequence(lightning_infra::leader::stamp_epoch(epoch, *sequence + 1));
                if publisher.publish(&msg).is_err() {
                    break;
                }
                *sequence += 1;
                sent += 1;
            }
            closes.drain(..sent);
        }
        still_owed += closes.len();
    }
    still_owed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::boot::BootClose;
    use lightning_transport::TransportError;

    #[derive(Default)]
    struct FakePublisher {
        connected: bool,
        refuse: usize,
        sent: Vec<OrderUpdateMsg>,
    }

    impl OrderUpdatePublisher for FakePublisher {
        fn publish(&mut self, msg: &OrderUpdateMsg) -> Result<(), TransportError> {
            if self.refuse > 0 {
                self.refuse -= 1;
                return Err(TransportError::BackPressured);
            }
            self.sent.push(*msg);
            Ok(())
        }
        fn is_connected(&self) -> bool {
            self.connected
        }
        fn do_work(&mut self) {}
    }

    /// Boot closes wait for their stream's subscriber (the OMS boots after
    /// the engine), go out on every stream as CANCELED admin_canceled with
    /// the user as participant and in sequence, and one refused by
    /// back-pressure is retried, never dropped.
    #[test]
    fn boot_closes_wait_for_the_oms_and_are_never_dropped() {
        let closes = [
            BootClose { order_id: 11, user_id: 7, remaining_qty: 0.5 },
            BootClose { order_id: 12, user_id: 8, remaining_qty: 0.25 },
        ];
        let mut owed = boot_closes_per_stream(&closes, 2);
        let mut pubs = [FakePublisher::default(), FakePublisher::default()];
        let mut seqs = [0_u64; 2];

        assert_eq!(publish_boot_closes(&mut pubs, &mut seqs, &mut owed, 0, 5), 4, "no OMS yet");
        assert!(pubs.iter().all(|p| p.sent.is_empty()));

        pubs[0].connected = true;
        pubs[0].refuse = 1;
        assert_eq!(publish_boot_closes(&mut pubs, &mut seqs, &mut owed, 0, 5), 4, "back-pressured: kept");
        assert_eq!(publish_boot_closes(&mut pubs, &mut seqs, &mut owed, 0, 5), 2, "stream 0 delivered");
        pubs[1].connected = true;
        assert_eq!(publish_boot_closes(&mut pubs, &mut seqs, &mut owed, 0, 5), 0);
        assert_eq!(publish_boot_closes(&mut pubs, &mut seqs, &mut owed, 0, 5), 0, "nothing twice");

        for publisher in &pubs {
            let got: Vec<_> = publisher.sent.iter().map(|m| {
                (m.kind(), m.engine_cancel_reason(), m.order_id, m.participant_id, m.fill_qty, m.sequence)
            }).collect();
            let canceled = Some(lightning_model::OrderUpdateKind::Canceled);
            let admin = Some(OrderReason::AdminCanceled);
            assert_eq!(got, vec![(canceled, admin, 11, 7, 0.5, 1), (canceled, admin, 12, 8, 0.25, 2)]);
        }
        assert_eq!(seqs, [2, 2]);
        assert!(boot_closes_per_stream(&[], 2).is_empty(), "nothing owed, nothing to check");
    }
}
