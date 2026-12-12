#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_input_applies_in_order_skips_repeats_and_stops_on_a_gap() {
        use lightning_transport::wire::sbe::CancelOrderRequest;
        let record = |seq: u64, order: u64| (seq, 10 + seq, InboundMsg::CancelOrder(CancelOrderRequest {
            order_id: order, participant_id: 1, response_stream_id: 2, _pad: [0; 4] }));
        let mut feed = std::collections::VecDeque::from([record(4, 4), record(5, 5), record(5, 5), record(6, 6), record(8, 8)]);
        let mut input = RecoveringInput::remote(move || feed.pop_front());
        assert_eq!(input.poll(5).unwrap().unwrap().0, 6); // 4 and 5 were applied before; repeats are skipped
        assert!(input.poll(6).is_err()); // 8 after 6 is a gap

        let mut conflict = RecoveringInput::remote({
            let mut feed = std::collections::VecDeque::from([record(1, 1), record(1, 99)]);
            move || feed.pop_front()
        });
        let first = conflict.poll(0).unwrap().unwrap();
        conflict.recent.record(wal::Frame::new(first.0, first.1, &first.2));
        assert!(conflict.poll(1).is_err()); // same sequence, different command
    }

    #[test]
    fn recent_frames_keep_only_the_newest_window() {
        use lightning_transport::wire::sbe::CancelOrderRequest;
        let frame = |seq: u64| wal::Frame::new(seq, 10 + seq, &InboundMsg::CancelOrder(CancelOrderRequest {
            order_id: seq, participant_id: 1, response_stream_id: 2, _pad: [0; 4] }));
        let mut ring = RecentFrames::with_bytes(4 * std::mem::size_of::<wal::Frame>());
        assert!(ring.get(1).is_none());
        for seq in 1..=6 { ring.record(frame(seq)); }
        assert!(ring.get(2).is_none(), "overwritten");
        assert_eq!(read_stamp(ring.get(3).unwrap().body()), Some((3, 13)));
        assert_eq!(read_stamp(ring.get(6).unwrap().body()), Some((6, 16)));
        assert!(ring.get(7).is_none());
    }

    #[test]
    fn sequence_and_business_time_survive_the_handoff() {
        let mut header = [0; 16];
        write_stamp(&mut header, 41, 123456);
        assert_eq!(read_stamp(&header), Some((41, 123456)));
        assert_eq!(read_stamp(&header[..15]), None);
    }

    #[test]
    fn overlapping_input_must_match_the_wal_in_both_arrival_orders() {
        use lightning_transport::wire::sbe::CancelOrderRequest;
        let msg = || InboundMsg::CancelOrder(CancelOrderRequest {
            order_id: 7, participant_id: 8, response_stream_id: 201, _pad: [0; 4],
        });
        let fixture = wal::TestWal::new();
        let path = &fixture.0;
        let mut log = wal::InputWal::create(&path, "BTC_USDT", 4, 1, 8, 0).unwrap();
        log.append(1, 70, &msg()).unwrap();
        log.finish().unwrap();
        let reader = || wal::WalReader::open(&path, "BTC_USDT", 4, 1).unwrap();
        let mut early = RecoveringInput::new(|| Some((1, 71, msg())), reader(), reader());
        let mut records = vec![None, Some((1, 71, msg()))].into_iter();
        let mut late = RecoveringInput::new(move || records.next().flatten(), reader(), reader());
        assert!(early.poll(0).is_err());
        assert_eq!(late.poll(0).unwrap().unwrap().1, 70);
        assert!(late.poll(1).is_err());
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

pub(super) fn write_stamp(frame: &mut [u8], seq: u64, ts: u64) {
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
pub(super) fn send(p: &ExclusivePublisher, history: u64, record: &wal::Frame) -> bool {
    p.claim_and_write(8 + record.body().len(), |frame| {
        frame[..8].copy_from_slice(&history.to_le_bytes());
        frame[8..].copy_from_slice(record.body());
    }).is_ok()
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

pub(super) fn receiver(client: &AeronClient, stream: i32, history: Option<u64>, session: Option<i32>)
    -> impl FnMut() -> Option<(u64, u64, InboundMsg)> + use<> {
    // poll() invokes at most 256 callbacks synchronously; drain before polling again.
    let queue = Rc::new(RefCell::new(VecDeque::with_capacity(256)));
    let writer = queue.clone();
    let channel = session.map(|s| format!("aeron:ipc?session-id={s}")).unwrap_or_else(|| "aeron:ipc".into());
    let mut sub = client.add_subscription(&channel, stream, 256,
        move |frame: &[u8]| {
            let decoded = frame.split_at_checked(8).and_then(|(tag, body)| {
                let source = u64::from_le_bytes(tag.try_into().ok()?);
                if history.is_some_and(|expected| expected != source) { return None; }
                decode(body)
            });
            writer.borrow_mut().push_back(decoded);
        }, NoopLifecycle)
        .expect("replica IPC subscription");
    move || {
        if queue.borrow().is_empty() { sub.poll(); }
        queue.borrow_mut().pop_front().map(|entry| entry.expect("invalid replica command"))
    }
}

pub(super) fn slot_stream(orders: i32, slot: usize) -> i32 { -2 * orders - slot as i32 }

type NextInput = Box<dyn FnMut() -> Option<(u64, u64, InboundMsg)>>;

pub(super) fn session_path(dir: &std::path::Path, orders: i32, target: usize) -> PathBuf {
    dir.join(format!("{orders}.{target}.source.json"))
}

/// Refresh the peer subscription only on idle. Each promotion creates an exclusive
/// publication and publishes its session under the writer lock before accepting.
pub(super) fn managed_receiver(client: Arc<AeronClient>, dir: PathBuf, orders: i32,
    target: usize, history: u64) -> NextInput {
    let path = session_path(&dir, orders, target);
    let mut subscription: Option<NextInput> = None;
    let mut epoch = 0;
    let mut next_check = std::time::Instant::now();
    Box::new(move || {
        if let Some(record) = subscription.as_mut().and_then(|poll| poll()) { return Some(record); }
        if std::time::Instant::now() < next_check { return None; }
        next_check = std::time::Instant::now() + std::time::Duration::from_millis(100);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(e) => panic!("replication session manifest: {e}"),
        };
        let record: (u64, u64, i32) = serde_json::from_slice(&bytes).expect("replication session manifest");
        assert_eq!(history, record.0, "foreign replication history");
        assert!(record.1 >= epoch, "replication epoch rollback");
        if record.1 > epoch {
            subscription = Some(Box::new(receiver(&client, slot_stream(orders, target), Some(history), Some(record.2))));
            epoch = record.1;
        }
        None
    })
}

/// Keep one out-of-order live input while the local log supplies its missing prefix.
/// An idle primary may never send another input, so also inspect the log on idle.
/// The most recent frames the standby executed, kept so a takeover can persist
/// what the dead primary's WAL writer had not yet written. Sized once at start.
pub(super) struct RecentFrames {
    slots: Box<[wal::Frame]>,
}

pub(super) const DEFAULT_TAKEOVER_BUFFER_BYTES: usize = 32 << 20;

impl RecentFrames {
    pub(super) fn with_bytes(bytes: usize) -> Self {
        let count = (bytes / std::mem::size_of::<wal::Frame>()).max(1);
        let slots = vec![wal::Frame::empty(); count].into_boxed_slice();
        Self { slots }
    }

    pub(super) fn from_env() -> Self {
        Self::with_bytes(std::env::var("MATCHER_TAKEOVER_BUFFER_BYTES").ok()
            .and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_TAKEOVER_BUFFER_BYTES))
    }

    pub(super) fn record(&mut self, frame: wal::Frame) {
        if let Some((seq, _)) = read_stamp(frame.body()) {
            let index = seq as usize % self.slots.len();
            self.slots[index] = frame;
        }
    }

    pub(super) fn get(&self, seq: u64) -> Option<wal::Frame> {
        let frame = self.slots[seq as usize % self.slots.len()];
        (read_stamp(frame.body())?.0 == seq).then_some(frame)
    }
}

pub(super) struct RecoveringInput<F> {
    receive: F,
    recent: RecentFrames,
    pending: Option<(u64, u64, InboundMsg)>,
    reader: Option<wal::WalReader>,
    overlap: Option<wal::WalReader>,
    next_idle_check: std::time::Instant,
    joining: bool,
}

impl<F: FnMut() -> Option<(u64, u64, InboundMsg)>> RecoveringInput<F> {
    pub(super) fn new(receive: F, reader: wal::WalReader, overlap: wal::WalReader) -> Self {
        Self { receive, recent: RecentFrames::from_env(), pending: None, reader: Some(reader), overlap: Some(overlap), next_idle_check: std::time::Instant::now(), joining: true }
    }

    /// A secondary on another machine has no WAL file: its only source is the feed.
    pub(super) fn remote(receive: F) -> Self {
        Self { receive, recent: RecentFrames::from_env(), pending: None, reader: None, overlap: None,
            next_idle_check: std::time::Instant::now(), joining: false }
    }

    pub(super) fn sync_through(&mut self, seq: u64) -> std::io::Result<()> {
        match &mut self.reader { Some(reader) => reader.sync_through(seq), None => Ok(()) }
    }

    /// Same cursor rule as the file path: apply the next sequence, skip repeats after
    /// checking them against what was applied, stop on a gap.
    fn poll_remote(&mut self, last: u64) -> std::io::Result<Option<(u64, u64, InboundMsg)>> {
        loop {
            let Some(record) = (self.receive)() else { return Ok(None) };
            if record.0 > last {
                if !is_next(last, record.0) {
                    return Err(std::io::Error::other(format!("secondary input gap: after {last} received {}", record.0)));
                }
                return Ok(Some(record));
            }
            if let Some(known) = self.recent.get(record.0) {
                let mut again = [0; 88];
                let n = frame_len(&record.2);
                encode(&mut again[..n], record.0, record.1, &record.2);
                if known.body() != &again[..n] { return Err(std::io::Error::other("conflicting repeated input")); }
            }
        }
    }

    pub(super) fn recent(&self, seq: u64) -> Option<wal::Frame> { self.recent.get(seq) }

    pub(super) fn poll(&mut self, last: u64) -> std::io::Result<Option<(u64, u64, InboundMsg)>> {
        let record = self.poll_next(last)?;
        if let Some((seq, ts, msg)) = &record { self.recent.record(wal::Frame::new(*seq, *ts, msg)); }
        Ok(record)
    }

    fn poll_next(&mut self, last: u64) -> std::io::Result<Option<(u64, u64, InboundMsg)>> {
        if self.reader.is_none() { return self.poll_remote(last); }
        if self.pending.is_none() { self.pending = (self.receive)(); }
        if let Some((seq, _, _)) = &self.pending {
            if *seq <= last {
                let live = self.pending.as_ref().unwrap();
                let wal = self.overlap.as_mut().unwrap().read_through(live.0)?;
                if let Some(wal) = wal {
                    compare_overlap(live, &wal)?;
                    self.pending.take();
                }
                return Ok(None);
            }
            if !self.joining && is_next(last, *seq) { return Ok(self.pending.take()); }
            self.joining = true;
        } else if std::time::Instant::now() < self.next_idle_check {
            return Ok(None);
        }
        for _ in 0..4096 {
            match self.reader.as_mut().unwrap().next(true)? {
                Some(record) if record.0 > last => {
                    if !is_next(last, record.0) { return Err(std::io::Error::other("WAL recovery gap")); }
                    if let Some(live) = &self.pending
                        && live.0 == record.0 {
                        compare_overlap(live, &record)?;
                        self.pending.take();
                        self.joining = false;
                    } else {
                        self.joining = true;
                    }
                    return Ok(Some(record));
                }
                Some(_) => continue,
                None => {
                    self.next_idle_check = std::time::Instant::now() + std::time::Duration::from_millis(10);
                    break;
                }
            }
        }
        Ok(None)
    }
}

fn compare_overlap(a: &(u64, u64, InboundMsg), b: &(u64, u64, InboundMsg)) -> std::io::Result<()> {
    let mut left = [0; 88];
    let mut right = [0; 88];
    encode(&mut left[..frame_len(&a.2)], a.0, a.1, &a.2);
    encode(&mut right[..frame_len(&b.2)], b.0, b.1, &b.2);
    if left != right { return Err(std::io::Error::other("conflicting WAL and live input")); }
    Ok(())
}
