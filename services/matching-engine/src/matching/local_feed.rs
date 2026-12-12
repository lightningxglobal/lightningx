#[cfg(test)]
mod tests {
    use super::*;
    use lightning_transport::wire::sbe::CancelOrderRequest;

    fn frame(seq: u64) -> Frame {
        let msg = InboundMsg::CancelOrder(CancelOrderRequest {
            order_id: seq + 100, participant_id: 82, response_stream_id: 201, _pad: [0; 4],
        });
        Frame::new(seq, 1000, &msg)
    }

    #[test]
    fn full_ring_blocks_admission_until_fenced_commands_are_applied() {
        let (mut tx, mut rx) = LocalSender::new(1);
        assert!(tx.ready().unwrap());
        tx.push(frame(1)).unwrap();
        assert!(!tx.ready().unwrap());
        let generation = tx.request_cut(1).unwrap();
        assert!(!tx.flush_cut().unwrap());
        let (seq, ts, InboundMsg::CancelOrder(cancel)) = rx.poll(0).unwrap().unwrap() else { panic!() };
        assert_eq!((seq, ts, cancel.order_id, cancel.participant_id), (1, 1000, 101, 82));
        assert!(!tx.ready().unwrap());
        assert!(tx.flush_cut().unwrap());
        assert!(rx.poll(1).unwrap().is_none());
        assert_eq!(rx.last_cut(), Some((generation, 1)));
        assert!(tx.ready().unwrap());
    }

    #[test]
    fn cancelled_hold_at_same_sequence_cannot_ack_new_generation() {
        let (mut tx, mut rx) = LocalSender::new(1);
        let first = tx.request_cut(0).unwrap();
        tx.flush_cut().unwrap();
        tx.cancel_cut();
        let second = tx.request_cut(0).unwrap();
        assert_ne!(first, second);
        assert!(rx.poll(0).unwrap().is_none());
        assert_eq!(rx.last_cut(), Some((first, 0)));
        assert!(tx.flush_cut().unwrap());
        assert!(rx.poll(0).unwrap().is_none());
        assert_eq!(rx.last_cut(), Some((second, 0)));
    }

    #[test]
    fn disconnected_consumer_and_wrong_execution_position_stop_admission() {
        let (mut tx, mut rx) = LocalSender::new(2);
        tx.request_cut(3).unwrap();
        tx.flush_cut().unwrap();
        assert!(rx.poll(2).is_err());
        drop(rx);
        assert!(tx.ready().is_err());
        assert!(tx.flush_cut().is_err());
    }

    #[test]
    fn consumer_drains_queued_input_before_observing_sender_exit() {
        let (mut tx, mut rx) = LocalSender::new(2);
        tx.push(frame(1)).unwrap();
        let generation = tx.request_cut(1).unwrap();
        tx.flush_cut().unwrap();
        drop(tx);
        assert_eq!(rx.poll(0).unwrap().unwrap().0, 1);
        assert!(rx.poll(1).unwrap().is_none());
        assert_eq!(rx.last_cut(), Some((generation, 1)));
        assert!(rx.poll(1).is_err());
    }
}

use super::{InboundMsg, replica, wal::Frame};
use anyhow::{Context, Result, bail, ensure};
use rtrb::{Consumer, Producer, RingBuffer};

enum Entry {
    Command(Frame),
    Cut { generation: u64, seq: u64 },
}

pub(super) struct LocalSender {
    ring: Producer<Entry>,
    generation: u64,
    pending_cut: Option<u64>,
}

pub(super) struct LocalReceiver {
    ring: Consumer<Entry>,
    last_cut: Option<(u64, u64)>,
}

impl LocalSender {
    pub(super) fn new(capacity: usize) -> (Self, LocalReceiver) {
        assert!(capacity > 0, "local matching ring must have positive capacity");
        let (mut tx, mut rx) = RingBuffer::new(capacity);
        // Touch each page before enabling the sequencer on this process.
        for _ in 0..capacity {
            assert!(tx.push(Entry::Cut { generation: 0, seq: 0 }).is_ok());
        }
        for _ in 0..capacity {
            assert!(rx.pop().is_ok());
        }
        (Self { ring: tx, generation: 0, pending_cut: None },
         LocalReceiver { ring: rx, last_cut: None })
    }

    /// The sole producer checks space before consuming OMS input or assigning a sequence.
    pub(super) fn ready(&self) -> Result<bool> {
        ensure!(!self.ring.is_abandoned(), "local matching worker stopped");
        Ok(self.pending_cut.is_none() && !self.ring.is_full())
    }

    /// The ring is full because the matching thread is not keeping up (not because a cut is
    /// pending): the sequencer refuses new commands rather than wait.
    pub(super) fn overloaded(&self) -> bool { self.ring.is_full() }

    pub(super) fn push(&mut self, frame: Frame) -> Result<()> {
        ensure!(self.pending_cut.is_none(), "local cut still awaits publication");
        self.ring.push(Entry::Command(frame)).map_err(|_| anyhow::anyhow!("local matching ring is full"))
    }

    pub(super) fn request_cut(&mut self, seq: u64) -> Result<u64> {
        self.generation = self.generation.checked_add(1).context("local cut generation exhausted")?;
        self.pending_cut = Some(seq);
        Ok(self.generation)
    }

    pub(super) fn cancel_cut(&mut self) { self.pending_cut = None; }

    pub(super) fn flush_cut(&mut self) -> Result<bool> {
        ensure!(!self.ring.is_abandoned(), "local matching worker stopped");
        let Some(seq) = self.pending_cut else { return Ok(true); };
        if self.ring.push(Entry::Cut { generation: self.generation, seq }).is_err() {
            return Ok(false);
        }
        self.pending_cut = None;
        Ok(true)
    }
}

impl LocalReceiver {
    pub(super) fn last_cut(&self) -> Option<(u64, u64)> { self.last_cut }

    pub(super) fn poll(&mut self, applied: u64) -> Result<Option<(u64, u64, InboundMsg)>> {
        let entry = match self.ring.pop() {
            Ok(entry) => entry,
            Err(_) if self.ring.is_abandoned() => {
                // Pair with the final producer drop before declaring the queue drained.
                std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
                let Ok(entry) = self.ring.pop() else { bail!("local sequencer stopped"); };
                entry
            }
            Err(_) => return Ok(None),
        };
        match entry {
            Entry::Command(frame) => {
                let (seq, ts, msg) = replica::decode(frame.body()).context("invalid local command")?;
                ensure!(applied.checked_add(1) == Some(seq), "local command sequence gap");
                Ok(Some((seq, ts, msg)))
            }
            Entry::Cut { generation, seq } => {
                ensure!(applied == seq, "local cut preceded execution");
                self.last_cut = Some((generation, seq));
                Ok(None)
            }
        }
    }
}
