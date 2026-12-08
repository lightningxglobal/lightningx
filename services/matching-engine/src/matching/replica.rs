#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequence_and_business_time_survive_the_handoff() {
        let mut header = [0; 16];
        write_stamp(&mut header, 41, 123456);
        assert_eq!(read_stamp(&header), Some((41, 123456)));
        assert_eq!(read_stamp(&header[..15]), None);
    }

    #[test]
    fn a_replica_may_only_apply_the_immediate_successor() {
        assert!(is_next(0, 1) && is_next(100, 101));
        assert!(!is_next(0, 2) && !is_next(100, 100));
    }
}

use super::*;
use aeron_wrapper::{ExclusivePublisher, NoopLifecycle, Pub};
use lightning_transport::wire::sbe;
use std::{cell::RefCell, collections::VecDeque, rc::Rc};

fn write_stamp(frame: &mut [u8], seq: u64, ts: u64) {
    frame[..8].copy_from_slice(&seq.to_le_bytes());
    frame[8..16].copy_from_slice(&ts.to_le_bytes());
}

fn read_stamp(frame: &[u8]) -> Option<(u64, u64)> {
    Some((u64::from_le_bytes(frame.get(..8)?.try_into().ok()?),
          u64::from_le_bytes(frame.get(8..16)?.try_into().ok()?)))
}

pub(super) fn is_next(last: u64, received: u64) -> bool {
    last.checked_add(1) == Some(received)
}

// One application-level claim. The wrapper handles transient Aeron ADMIN_ACTION.
pub(super) fn send(p: &ExclusivePublisher, seq: u64, ts: u64, msg: &InboundMsg) -> bool {
    p.claim_and_write(frame_len(msg), |frame| encode(frame, seq, ts, msg)).is_ok()
}

pub(super) fn frame_len(msg: &InboundMsg) -> usize {
    match msg { InboundMsg::NewOrder(_) => 88, InboundMsg::CancelOrder(_) => 48 }
}

pub(super) fn encode(frame: &mut [u8], seq: u64, ts: u64, msg: &InboundMsg) {
    write_stamp(frame, seq, ts);
    match msg {
        InboundMsg::NewOrder(req) => sbe::encode_new_order(req, &mut frame[16..]).unwrap(),
        InboundMsg::CancelOrder(req) => sbe::encode_cancel_order(req, &mut frame[16..]).unwrap(),
    };
}

pub(super) fn decode(frame: &[u8]) -> Option<(u64, u64, InboundMsg)> {
    let (seq, ts) = read_stamp(frame)?;
    let body = &frame[16..];
    let msg = match (sbe::decode_header(body)?.template_id, body.len()) {
        (sbe::TEMPLATE_NEW_ORDER, 72) => InboundMsg::NewOrder(sbe::decode_new_order(body)?),
        (sbe::TEMPLATE_CANCEL_ORDER, 32) => InboundMsg::CancelOrder(sbe::decode_cancel_order(body)?),
        _ => return None,
    };
    Some((seq, ts, msg))
}

pub(super) fn receiver(client: &AeronClient, stream: i32)
    -> impl FnMut() -> Option<(u64, u64, InboundMsg)> + use<> {
    // poll() invokes at most 256 callbacks synchronously; drain before polling again.
    let queue = Rc::new(RefCell::new(VecDeque::with_capacity(256)));
    let writer = queue.clone();
    let mut sub = client.add_subscription("aeron:ipc", stream, 256,
        move |frame: &[u8]| writer.borrow_mut().push_back(decode(frame)), NoopLifecycle)
        .expect("replica IPC subscription");
    move || {
        if queue.borrow().is_empty() { sub.poll(); }
        queue.borrow_mut().pop_front().map(|entry| entry.expect("invalid replica command"))
    }
}
