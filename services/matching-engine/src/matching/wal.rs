#[cfg(test)]
mod tests {
    use super::*;
    use lightning_transport::wire::sbe::CancelOrderRequest;
    use std::io::{Seek, SeekFrom};

    #[test]
    fn raw_order_frames_preserve_legacy_wal_bytes() {
        use lightning_transport::aeron::aeron_transport::InboundOrderFrame;
        use lightning_transport::wire::sbe;
        for (template, size) in [(sbe::TEMPLATE_NEW_ORDER, 72), (sbe::TEMPLATE_CANCEL_ORDER, 32)] {
            let copy = if template == sbe::TEMPLATE_NEW_ORDER { OrderBody::from_new_order } else { OrderBody::from_cancel_order };
            for canonical in [true, false] {
                let mut wire: Vec<u8> = (0..size + 7).map(|n| (n * 17) as u8).collect();
                wire[2..4].copy_from_slice(&template.to_le_bytes());
                if canonical {
                    wire[..8].copy_from_slice(&sbe::encode_header(template, (size - 8) as u16));
                    wire.truncate(size);
                }
                assert!(copy(&wire[..size - 1]).is_none());
                let msg = if template == sbe::TEMPLATE_NEW_ORDER {
                    InboundMsg::NewOrder(sbe::decode_new_order(&wire).unwrap())
                } else {
                    InboundMsg::CancelOrder(sbe::decode_cancel_order(&wire).unwrap())
                };
                let raw = copy(&wire).unwrap();
                wire.fill(0); // The subscription callback no longer owns the Aeron bytes.
                assert_eq!(raw.sequenced(71, 923).body(), Frame::new(71, 923, &msg).body());
            }
        }
    }

    #[test]
    fn catalog_refusal_survives_replication_and_wal_replay() {
        let fixture = TestWal::new();
        let mut wal = InputWal::create(&fixture.0, "BTC_USDT", 33, 1, 16, 0).unwrap();
        let mut body = [0u8; 64];
        body[std::mem::offset_of!(lightning_transport::NewOrderRequest, time_in_force)] = 0x81;
        let frame = OrderBody::New(body).sequenced(1, 99);
        let verify = |msg: InboundMsg| {
            let InboundMsg::NewOrder(req) = msg else { panic!("expected new order") };
            assert_eq!(super::super::decode_new_order(&req), Err(lightning_model::OrderReason::InstrumentNotTrading));
        };
        verify(replica::decode(frame.body()).unwrap().2);
        wal.append_frame(1, frame).unwrap();
        assert_eq!(wal.finish().unwrap(), 1);
        assert_eq!(replay(&fixture.0, "BTC_USDT", 33, 1, |_,_,msg| {
            verify(msg);
            Ok(())
        }).unwrap(), 1);
    }

    #[test]
    fn durable_segment_reopens_in_sequence_and_rejects_corruption() {
        let fixture = TestWal::new();
        let path = &fixture.0;
        let mut wal = InputWal::create(&path, "BTC_USDT", 33, 18, 16, 0).unwrap();
        for seq in 18..31 {
            let msg = InboundMsg::CancelOrder(CancelOrderRequest {
                order_id: seq + 12, participant_id: 4, response_stream_id: 200, _pad: [0; 4],
            });
            assert!(wal.has_capacity().unwrap());
            wal.append(seq, 1234 + seq, &msg).unwrap();
        }
        assert_eq!(wal.finish().unwrap(), 30);
        let mut recovered = Vec::new();
        replay(&path, "BTC_USDT", 33, 18, |seq, ts, msg| {
            let InboundMsg::CancelOrder(req) = msg else { panic!("wrong command") };
            recovered.push((seq,ts,req.order_id));
            Ok(())
        }).unwrap();
        assert_eq!(recovered,(18..31).map(|n| (n,1234+n,n+12)).collect::<Vec<_>>());
        assert!(replay(&path,"BTC_USDT",34,18,|_,_,_| Ok(())).is_err());
        let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.seek(SeekFrom::End(-1)).unwrap();
        file.write_all(&[0xff]).unwrap();
        assert!(replay(&path,"BTC_USDT",33,18,|_,_,_| Ok(())).is_err());
    }
    #[test]
    fn handoff_resumes_at_verified_eof_with_one_writer() {
        use lightning_transport::aeron::aeron_transport::InboundOrderFrame;
        use lightning_transport::wire::sbe;
        let fixture = TestWal::new();
        let path = &fixture.0;
        let resume = |cut| InputWal::resume(path, "BTC_USDT", 33, cut, 16, 0);
        let mut writer = InputWal::create(path, "BTC_USDT", 33, 1, 16, 0).unwrap();
        assert!(resume(0).is_err());
        let mut raw = [0u8; 72];
        raw[..8].copy_from_slice(&sbe::encode_header(sbe::TEMPLATE_NEW_ORDER, 64));
        let new_order = OrderBody::from_new_order(&raw).unwrap();
        let cancel = InboundMsg::CancelOrder(CancelOrderRequest {
            order_id: 91, participant_id: 7, response_stream_id: 200, _pad: [0; 4],
        });
        writer.append_frame(1, new_order.sequenced(1, 77)).unwrap();
        writer.append(2, 78, &cancel).unwrap();
        assert_eq!(writer.finish().unwrap(), 2);
        let prefix = std::fs::read(path).unwrap();
        assert!(resume(1).is_err());
        assert!(InputWal::resume(path, "BTC_USDT", 34, 2, 16, 0).is_err());
        assert_eq!(std::fs::read(path).unwrap(), prefix);
        let mut next = resume(2).unwrap();
        assert!(resume(2).is_err());
        next.append(3, 79, &cancel).unwrap();
        assert_eq!(next.finish().unwrap(), 3);
        assert!(std::fs::read(path).unwrap().starts_with(&prefix));
        assert_eq!(replay(path, "BTC_USDT", 33, 1, |_,_,_| Ok(())).unwrap(), 3);
        let marker = wal_position::path_for(path);
        let saved = std::fs::read(&marker).unwrap();
        std::fs::remove_file(&marker).unwrap();
        assert!(resume(3).is_err());
        assert_eq!(replay(path, "BTC_USDT", 33, 1, |_,_,_| Ok(())).unwrap(), 3);
        std::fs::write(marker, saved).unwrap();
        std::fs::OpenOptions::new().append(true).open(path).unwrap().write_all(&[48]).unwrap();
        let broken = std::fs::read(path).unwrap();
        assert!(resume(3).is_err());
        assert_eq!(std::fs::read(path).unwrap(), broken);
    }

    #[test]
    fn reader_waits_for_the_remainder_of_a_live_append() {
        let fixture = TestWal::new();
        let path = &fixture.0;
        let mut file = File::create_new(&path).unwrap();
        let mut reader = {
            file.write_all(&header("BTC_USDT", 1, 1).unwrap()).unwrap();
            WalReader::open(&path, "BTC_USDT", 1, 1).unwrap()
        };
        let msg = InboundMsg::CancelOrder(CancelOrderRequest {
            order_id: 7, participant_id: 4, response_stream_id: 200, _pad: [0; 4],
        });
        let mut frame = [0; 48];
        replica::encode(&mut frame, 1, 501, &msg);
        file.write_all(&[48]).unwrap();
        file.write_all(&frame[..12]).unwrap();
        assert!(reader.next(true).unwrap().is_none());
        file.write_all(&frame[12..]).unwrap();
        file.write_all(&crc32c::crc32c(&frame).to_le_bytes()).unwrap();
        let (seq, ts, _) = reader.next(true).unwrap().unwrap();
        assert_eq!((seq, ts), (1, 501));
        assert!(reader.next(true).unwrap().is_none());
    }

    #[test]
    fn snapshot_cannot_cross_a_missing_record_even_if_the_next_crc_is_valid() {
        let fixture = TestWal::new();
        let path = &fixture.0;
        let mut file = File::create_new(&path).unwrap();
        file.write_all(&header("BTC_USDT", 7, 1).unwrap()).unwrap();
        let mut reader = WalReader::open(&path, "BTC_USDT", 7, 1).unwrap();
        let command = InboundMsg::CancelOrder(CancelOrderRequest {
            order_id: 12, participant_id: 3, response_stream_id: 200, _pad: [0; 4],
        });
        for seq in [1, 3] {
            let record = Frame::new(seq, 10, &command);
            file.write_all(&[record.len]).unwrap();
            file.write_all(record.body()).unwrap();
            file.write_all(&crc32c::crc32c(record.body()).to_le_bytes()).unwrap();
        }
        assert_eq!(reader.advance_to(3).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn checkpoint_waits_for_a_delayed_wal_append() {
        let fixture = TestWal::new();
        let path = &fixture.0;
        let mut log = InputWal::create(&path, "BTC_USDT", 1, 1, 4, 0).unwrap();
        let mut reader = WalReader::open(&path, "BTC_USDT", 1, 1).unwrap();
        let (ready, completed) = std::sync::mpsc::channel();
        let checkpoint = thread::spawn(move || {
            reader.sync_through(1).unwrap();
            ready.send(reader.last).unwrap();
        });
        assert!(completed.recv_timeout(Duration::from_millis(20)).is_err());
        let msg = InboundMsg::CancelOrder(CancelOrderRequest {
            order_id: 7, participant_id: 4, response_stream_id: 200, _pad: [0; 4],
        });
        log.append(1, 77, &msg).unwrap();
        assert_eq!(log.finish().unwrap(), 1);
        assert_eq!(completed.recv_timeout(Duration::from_secs(1)).unwrap(), 1);
        checkpoint.join().unwrap();
    }

    #[test]
    fn checkpoint_waits_for_writer_even_when_the_full_record_is_already_readable() {
        let fixture = TestWal::new();
        let path = &fixture.0;
        let identity = header("BTC_USDT", 7, 1).unwrap();
        let position = Position::create(path, &identity, 0).unwrap();
        let mut file = File::create_new(path).unwrap();
        file.write_all(&identity).unwrap();
        let command = InboundMsg::CancelOrder(CancelOrderRequest {
            order_id: 9, participant_id: 3, response_stream_id: 200, _pad: [0; 4],
        });
        let frame = Frame::new(1, 18, &command);
        file.write_all(&[frame.len]).unwrap();
        file.write_all(frame.body()).unwrap();
        file.write_all(&crc32c::crc32c(frame.body()).to_le_bytes()).unwrap();
        let mut reader = WalReader::open(path, "BTC_USDT", 7, 1).unwrap();
        reader.advance_to(1).unwrap();
        let (done, result) = std::sync::mpsc::channel();
        let checkpoint = thread::spawn(move || done.send(reader.sync_through(1)).unwrap());
        assert!(result.recv_timeout(Duration::from_millis(20)).is_err());
        file.sync_data().unwrap();
        position.publish(1).unwrap();
        result.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
        checkpoint.join().unwrap();
        assert!(Position::open(path, &header("BTC_USDT", 8, 1).unwrap()).is_err());
        // Older writers used the same WAL format without the position file.
        std::fs::remove_file(wal_position::path_for(path)).unwrap();
        WalReader::open(path, "BTC_USDT", 7, 1).unwrap().sync_through(1).unwrap();
    }

    #[test]
    fn corrupt_durable_position_fails_the_checkpoint() {
        use std::os::unix::fs::FileExt;
        let fixture = TestWal::new();
        let path = &fixture.0;
        InputWal::create(path, "BTC_USDT", 9, 1, 4, 0).unwrap().finish().unwrap();
        let marker = std::fs::OpenOptions::new().write(true).open(wal_position::path_for(path)).unwrap();
        marker.write_all_at(&[0], 48).unwrap();
        let mut reader = WalReader::open(path, "BTC_USDT", 9, 1).unwrap();
        assert_eq!(reader.sync_through(0).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn full_queue_and_sequence_gap_leave_input_unconsumed() {
        let (queue, mut reader) = RingBuffer::new(1);
        let mut wal = InputWal {
            queue: Some(queue), worker: None, next: 8,
            durable: Arc::new(AtomicU64::new(7)), stalled: Arc::new(AtomicU8::new(0)),
            base: std::path::PathBuf::new(), symbol: String::new(), history: 0, capacity: 1, core_index: 0,
            segment_limit: u64::MAX, segment_bytes: 0, upcoming: None, ready: None, prepared: 0, waiting_since: None,
        };
        let msg = InboundMsg::NewOrder(lightning_transport::wire::sbe::NewOrderRequest {
            client_order_id: 31, participant_id: 7, price_ticks: 100, quantity_lots: 3,
            side: 1, time_in_force: 1, response_stream_id: 202, reduce_only: 1,
            _pad: [0; 9], symbol: *b"BTC_USDT\0\0\0\0\0\0\0\0",
        });
        assert!(wal.append(9, 200, &msg).is_err());
        wal.append(8, 200, &msg).unwrap();
        // The ring is full: the sequencer must see it and refuse, never wait.
        assert!(wal.ring_full());
        assert!(wal.append(9, 201, &msg).is_err());
        let frame = reader.pop().unwrap();
        let (seq, ts, InboundMsg::NewOrder(order)) = replica::decode(&frame.bytes[..frame.len as usize]).unwrap()
            else { panic!("expected new order") };
        assert_eq!((seq, ts, order.client_order_id, order.participant_id, order.price_ticks,
            order.quantity_lots, order.side, order.time_in_force, order.response_stream_id,
            order.reduce_only, order.symbol), (8,200,31,7,100,3,1,1,202,1,*b"BTC_USDT\0\0\0\0\0\0\0\0"));
        assert!(!wal.ring_full());
        wal.append(9, 201, &msg).unwrap();
    }

    #[test]
    fn refused_commands_answer_on_their_own_stream_without_a_sequence() {
        use lightning_model::{OrderReason, OrderUpdateKind};
        use lightning_transport::wire::sbe::{CancelOrderRequest, NewOrderRequest};
        let (stream, reply) = super::super::publish::overload_reply(&InboundMsg::NewOrder(NewOrderRequest {
            client_order_id: 31, participant_id: 7, price_ticks: 100, quantity_lots: 3,
            side: 1, time_in_force: 1, response_stream_id: 202, reduce_only: 0,
            _pad: [0; 9], symbol: *b"BTC_USDT\0\0\0\0\0\0\0\0",
        }), 9);
        assert_eq!((stream, reply.kind(), { reply.sequence }, { reply.client_order_id }, reply.exact_reason),
            (202, Some(OrderUpdateKind::Rejected), 0, 31, OrderReason::SystemBusy.code()));
        let (stream, reply) = super::super::publish::overload_reply(&InboundMsg::CancelOrder(CancelOrderRequest {
            order_id: 77, participant_id: 7, response_stream_id: 203, _pad: [0; 4],
        }), 9);
        assert_eq!((stream, reply.kind(), { reply.sequence }, { reply.order_id }),
            (203, Some(OrderUpdateKind::CancelRejected), 0, 77));
    }

    #[test]
    fn slow_sync_allows_further_appends_and_failed_sync_repairs_the_whole_prefix() {
        use std::sync::mpsc;
        let (mut queue, reader) = RingBuffer::new(4);
        let durable = AtomicU64::new(0);
        let stalled = AtomicU8::new(0);
        let (written, writes) = mpsc::channel();
        let (entered, syncing) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let mut first = true;
                drive_pipeline(reader, 40, &durable, &stalled, |offset, bytes| {
                    written.send((offset, bytes.to_vec())).unwrap();
                    Ok(())
                }, move || {
                    if first {
                        first = false;
                        entered.send(()).unwrap();
                        wait.recv_timeout(Duration::from_secs(2)).expect("test did not release sync");
                        return Err(io::Error::other("injected sync failure"));
                    }
                    Ok(())
                }, |_| Ok(())).unwrap();
            });
            queue.push(Frame { len: 1, bytes: [1; MAX_FRAME] }).ok().unwrap();
            syncing.recv_timeout(Duration::from_secs(2)).unwrap();
            let a = writes.recv_timeout(Duration::from_secs(2)).unwrap();
            queue.push(Frame { len: 1, bytes: [2; MAX_FRAME] }).ok().unwrap();
            let b = writes.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!((a.0, b.0), (40, 46));
            assert_eq!(durable.load(Ordering::Acquire), 0);
            drop(queue);
            resume.send(()).unwrap();
            worker.join().unwrap();
            assert_eq!(writes.try_iter().collect::<Vec<_>>(), [a, b]);
        });
        assert_eq!(durable.load(Ordering::Acquire), 2);
    }

    #[test]
    fn a_blocked_disk_never_holds_back_the_producer_until_the_backlog_is_spent() {
        use std::sync::atomic::AtomicBool;
        let (mut queue, reader) = RingBuffer::new(4);
        let durable = AtomicU64::new(0);
        let stalled = AtomicU8::new(0);
        let released = AtomicBool::new(false);
        thread::scope(|scope| {
            let worker = scope.spawn(|| {
                drive_pipeline(reader, 40, &durable, &stalled, |_, _| {
                    // Writes wait as a stalled disk would.
                    let until = Instant::now() + Duration::from_secs(10);
                    while !released.load(Ordering::Acquire) {
                        assert!(Instant::now() < until, "test did not release the disk");
                        thread::sleep(Duration::from_millis(1));
                    }
                    Ok(())
                }, || Ok(()), |_| Ok(())).unwrap();
            });
            let started = Instant::now();
            // Far more frames than the ring holds: every push must succeed while the write is stuck.
            for _ in 0..5000 {
                let frame = Frame { len: 1, bytes: [7; MAX_FRAME] };
                while queue.push(frame).is_err() {
                    assert!(started.elapsed() < Duration::from_secs(5), "producer was held back by a stalled disk");
                    thread::sleep(Duration::from_micros(50));
                }
            }
            assert_eq!(durable.load(Ordering::Acquire), 0);
            drop(queue);
            released.store(true, Ordering::Release);
            worker.join().unwrap();
        });
        assert_eq!(durable.load(Ordering::Acquire), 5000);
    }

    #[test]
    fn a_stalled_disk_fills_the_ring_once_the_backlog_limit_is_reached() {
        use std::sync::atomic::AtomicBool;
        let (mut queue, reader) = RingBuffer::new(8);
        let durable = AtomicU64::new(0);
        let stalled = AtomicU8::new(0);
        let released = AtomicBool::new(false);
        thread::scope(|scope| {
            let worker = scope.spawn(|| {
                drive_pipeline_limited(reader, 40, &durable, &stalled, 1, |_, _| {
                    let until = Instant::now() + Duration::from_secs(10);
                    while !released.load(Ordering::Acquire) {
                        assert!(Instant::now() < until, "test did not release the disk");
                        thread::sleep(Duration::from_millis(1));
                    }
                    Ok(())
                }, || Ok(()), |_| Ok(())).unwrap();
            });
            let mut accepted = 0u64;
            let until = Instant::now() + Duration::from_secs(5);
            // The first batch is taken (the limit is one byte); everything after it stays in the ring.
            while Instant::now() < until {
                if queue.push(Frame { len: 1, bytes: [7; MAX_FRAME] }).is_ok() { accepted += 1; } else { break; }
                thread::sleep(Duration::from_micros(300));
            }
            assert!(queue.is_full(), "ring never filled after {accepted} frames");
            assert!(accepted < 100);
            drop(queue);
            released.store(true, Ordering::Release);
            worker.join().unwrap();
        });
    }

    #[test]
    fn marker_failure_retries_the_synced_sequence_before_advancing() {
        let (mut queue, reader) = RingBuffer::new(1);
        queue.push(Frame { len: 1, bytes: [1; MAX_FRAME] }).ok().unwrap();
        drop(queue);
        let durable = AtomicU64::new(0);
        let stalled = AtomicU8::new(0);
        let mut attempts = 0;
        drive_pipeline(reader, 40, &durable, &stalled, |_, _| Ok(()), || Ok(()), |last| {
            assert_eq!(last, 1);
            assert_eq!(durable.load(Ordering::Acquire), 0);
            attempts += 1;
            if attempts == 1 { Err(io::Error::other("injected marker failure")) } else { Ok(()) }
        }).unwrap();
        assert_eq!(attempts, 2);
        assert_eq!(durable.load(Ordering::Acquire), 1);
    }

    #[test]
    fn disk_failure_retains_unsynced_bytes_and_retries_same_offset() {
        let (mut queue, reader) = RingBuffer::new(2);
        for seq in 1u8..=2 {
            queue.push(Frame { len: 1, bytes: [seq; MAX_FRAME] }).ok().unwrap();
        }
        drop(queue);
        let stalled = AtomicU8::new(0);
        let durable = AtomicU64::new(0);
        let attempts = std::sync::Mutex::new((0, Vec::new()));
        drive_pipeline(reader, 40, &durable, &stalled, |offset, bytes| {
            assert_eq!(offset, 40);
            assert_eq!(durable.load(Ordering::Acquire), 0);
            let mut state = attempts.lock().unwrap();
            state.0 += 1;
            if state.0 == 1 {
                state.1 = bytes.to_vec();
                Err(io::Error::other("injected disk failure"))
            } else {
                assert_ne!(stalled.load(Ordering::Acquire), 0);
                assert_eq!(bytes, state.1);
                Ok(())
            }
        }, || Ok(()), |_| Ok(())).unwrap();
        assert_eq!(attempts.lock().unwrap().0, 2);
        assert_eq!(durable.load(Ordering::Acquire), 2);
        assert_eq!(stalled.load(Ordering::Acquire), 0);
    }

}

#[cfg(test)]
pub(super) struct TestWal(pub(super) std::path::PathBuf);

#[cfg(test)]
impl TestWal {
    pub(super) fn new() -> Self {
        Self(std::env::temp_dir().join(format!("matcher-{}.wal", uuid::Uuid::new_v4())))
    }
}

#[cfg(test)]
impl Drop for TestWal {
    fn drop(&mut self) {
        for (_, path) in list_segments(&self.0).unwrap_or_default() {
            let _ = std::fs::remove_file(wal_position::path_for(&path));
            let _ = std::fs::remove_file(path);
        }
    }
}

#[path = "wal_position.rs"]
mod wal_position;
use wal_position::Position;
use super::{replica, InboundMsg};
use rtrb::{Consumer, Producer, RingBuffer};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::{Arc, atomic::{AtomicU8, AtomicU64, Ordering}};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const MAGIC: &[u8; 8] = b"MATCHW01";
const MAX_FRAME: usize = 88;
const MAX_BATCH_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy)]
pub(super) struct Frame {
    len: u8,
    bytes: [u8; MAX_FRAME],
}

/// Only the OMS body lives in the callback ring. The sequencer owns the stamp.
pub(super) enum OrderBody {
    New([u8; 64]),
    Cancel([u8; 24]),
}

impl lightning_transport::aeron::aeron_transport::InboundOrderFrame for OrderBody {
    fn from_new_order(data: &[u8]) -> Option<Self> {
        Some(Self::New(data.get(8..72)?.try_into().ok()?))
    }
    fn from_cancel_order(data: &[u8]) -> Option<Self> {
        Some(Self::Cancel(data.get(8..32)?.try_into().ok()?))
    }
}

impl OrderBody {
    pub(super) fn is_liquidation_ioc(&self) -> bool {
        use lightning_transport::wire::sbe::NewOrderRequest;
        matches!(self, Self::New(body) if NewOrderRequest::body_is_liquidation_ioc(body))
    }

    /// The answer to a command refused before sequencing, on its response stream: a new order
    /// is rejected and a cancel is rejected without touching the order. Neither carries an
    /// output sequence.
    pub(super) fn refusal(&self, ts: u64) -> (i32, lightning_transport::OrderUpdateMsg) {
        use lightning_transport::wire::sbe;
        let msg = match self {
            Self::New(body) => {
                let mut wire = [0u8; 72];
                wire[..8].copy_from_slice(&sbe::encode_header(sbe::TEMPLATE_NEW_ORDER, 64));
                wire[8..].copy_from_slice(body);
                InboundMsg::NewOrder(sbe::decode_new_order(&wire).expect("canonical new order"))
            }
            Self::Cancel(body) => {
                let mut wire = [0u8; 32];
                wire[..8].copy_from_slice(&sbe::encode_header(sbe::TEMPLATE_CANCEL_ORDER, 24));
                wire[8..].copy_from_slice(body);
                InboundMsg::CancelOrder(sbe::decode_cancel_order(&wire).expect("canonical cancel"))
            }
        };
        super::publish::overload_reply(&msg, ts)
    }

    pub(super) fn sequenced(&self, seq: u64, ts: u64) -> Frame {
        use lightning_transport::wire::sbe;
        match self {
            Self::New(body) => Frame::from_body(seq, ts, sbe::TEMPLATE_NEW_ORDER, body),
            Self::Cancel(body) => Frame::from_body(seq, ts, sbe::TEMPLATE_CANCEL_ORDER, body),
        }
    }
}

impl Frame {
    fn from_body<const N: usize>(seq: u64, ts: u64, template: u16, body: &[u8; N]) -> Self {
        let mut frame = Self { len: (24 + N) as u8, bytes: [0; MAX_FRAME] };
        replica::write_stamp(&mut frame.bytes[..16], seq, ts);
        // Preserve the canonical header formerly emitted by the OMS decode/encode path.
        frame.bytes[16..24].copy_from_slice(&lightning_transport::wire::sbe::encode_header(template, N as u16));
        frame.bytes[24..24 + N].copy_from_slice(body);
        frame
    }

    pub(super) fn new(seq: u64, ts: u64, msg: &InboundMsg) -> Self {
        let len = replica::frame_len(msg);
        let mut frame = Self { len: len as u8, bytes: [0; MAX_FRAME] };
        replica::encode(&mut frame.bytes[..len], seq, ts, msg);
        frame
    }
    pub(super) fn body(&self) -> &[u8] { &self.bytes[..usize::from(self.len)] }
    /// The record exactly as it is stored in the WAL file.
    pub(super) fn append_record(&self, out: &mut Vec<u8>) {
        out.push(self.len);
        out.extend_from_slice(self.body());
        out.extend_from_slice(&crc32c::crc32c(self.body()).to_le_bytes());
    }
    pub(super) fn empty() -> Self { Self { len: 0, bytes: [0; MAX_FRAME] } }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn header(symbol: &str, history: u64, first: u64) -> io::Result<[u8; 40]> {
    if history == 0 || first == 0 || symbol.is_empty() || symbol.len() > 16 || symbol.contains('\0') {
        return Err(invalid("invalid WAL identity or first sequence"));
    }
    let mut data = [0; 40];
    data[..8].copy_from_slice(MAGIC);
    data[8..16].copy_from_slice(&history.to_le_bytes());
    data[16..24].copy_from_slice(&first.to_le_bytes());
    data[24..24 + symbol.len()].copy_from_slice(symbol.as_bytes());
    Ok(data)
}

const DEFAULT_SEGMENT_BYTES: u64 = 1 << 30;

/// First sequence recorded in the header of the base file, if it exists.
fn base_first(base: &Path) -> Option<u64> {
    use std::os::unix::fs::FileExt;
    let mut bytes = [0; 8];
    File::open(base).ok()?.read_exact_at(&mut bytes, 16).ok()?;
    Some(u64::from_le_bytes(bytes))
}

/// The first segment of a history is the base path itself; every later segment
/// is `<base>.<first>`. Each segment is a complete WAL file with its own header
/// and position file, so rolling never rewrites an existing file.
fn seg_path(base: &Path, first: u64) -> std::path::PathBuf {
    match list_segments(base) {
        Ok(found) if found.is_empty() => base.to_path_buf(),
        Ok(found) => found.into_iter().find(|(f, _)| *f == first).map(|(_, p)| p)
            .unwrap_or_else(|| base.with_added_extension(first.to_string())),
        Err(_) => base.to_path_buf(),
    }
}

/// Segments of one WAL, oldest first, as (first sequence, path).
fn list_segments(base: &Path) -> io::Result<Vec<(u64, std::path::PathBuf)>> {
    let dir = base.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = base.file_name().and_then(|n| n.to_str()).ok_or_else(|| invalid("invalid WAL path"))?;
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let file = entry.file_name();
        let Some(file) = file.to_str() else { continue };
        if file == name {
            if let Some(first) = base_first(&entry.path()) { found.push((first, entry.path())); }
        } else if let Some(first) = file.strip_prefix(name).and_then(|rest| rest.strip_prefix('.')).and_then(|n| n.parse::<u64>().ok()) {
            found.push((first, entry.path()));
        }
    }
    found.sort_unstable_by_key(|(first, _)| *first);
    Ok(found)
}

/// Whether any segment of this WAL exists. The base file itself disappears once retention
/// has trimmed the first segment, so its absence does not mean the history is missing.
pub(crate) fn exists(base: &Path) -> io::Result<bool> {
    Ok(base.try_exists()? || !list_segments(base)?.is_empty())
}

/// First sequence still held by the oldest segment.
pub(crate) fn oldest_first(base: &Path) -> io::Result<u64> {
    list_segments(base)?.first().map(|s| s.0).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no WAL segment"))
}

/// Delete segments whose records are all at or below `covered` (a snapshot
/// sequence every consumer already has). The newest segment is never removed.
/// Returns how many were deleted.
pub(crate) fn trim(base: &Path, covered: u64) -> io::Result<usize> {
    let segments = list_segments(base)?;
    let mut removed = 0;
    for pair in segments.windows(2) {
        // Segment i holds [first_i, first_{i+1} - 1].
        if pair[1].0 - 1 > covered { break; }
        std::fs::remove_file(wal_position::path_for(&pair[0].1)).or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) })?;
        std::fs::remove_file(&pair[0].1)?;
        removed += 1;
    }
    if removed > 0 {
        File::open(base.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")))?.sync_all()?;
    }
    Ok(removed)
}

/// The newest segment, ignoring one whose header was never completely written
/// (a crash while rolling). The incomplete file is removed.
fn newest_segment(base: &Path, discard_torn: bool) -> io::Result<(u64, std::path::PathBuf)> {
    let mut segments = list_segments(base)?;
    if discard_torn {
        while segments.len() > 1 && std::fs::metadata(&segments.last().unwrap().1)?.len() < 40 {
            let (_, torn) = segments.pop().unwrap();
            let _ = std::fs::remove_file(wal_position::path_for(&torn));
            std::fs::remove_file(torn)?;
        }
    }
    segments.pop().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no WAL segment"))
}

pub(super) struct InputWal {
    queue: Option<Producer<Frame>>,
    worker: Option<JoinHandle<io::Result<()>>>,
    durable: Arc<AtomicU64>,
    stalled: Arc<AtomicU8>,
    next: u64,
    base: std::path::PathBuf,
    symbol: String,
    history: u64,
    capacity: usize,
    core_index: usize,
    segment_limit: u64,
    segment_bytes: u64,
    /// The next segment, being prepared on a helper thread once this one is 90% full.
    upcoming: Option<std::sync::mpsc::Receiver<io::Result<Prepared>>>,
    ready: Option<Prepared>,
    prepared: u64,
    waiting_since: Option<Instant>,
}

/// A segment file, queue and writer thread built ahead of the roll. Its file is
/// invisible to readers (`<base>.next`) and its writer does nothing until the
/// sequencer hands it the old writer: only after the old segment is complete and
/// durable does it get its header and its final name.
struct Prepared {
    queue: Producer<Frame>,
    worker: JoinHandle<io::Result<()>>,
    durable: Arc<AtomicU64>,
    stalled: Arc<AtomicU8>,
    handoff: std::sync::mpsc::Sender<Handoff>,
}

struct Handoff {
    old: Option<JoinHandle<io::Result<()>>>,
    first: u64,
}

fn prefaulted_ring(capacity: usize) -> (Producer<Frame>, Consumer<Frame>) {
    // Fault in the queue before taking customer orders. The allocator reserves
    // address space, but the first producer write otherwise faults each page.
    let (mut queue, mut reader) = RingBuffer::new(capacity);
    for _ in 0..capacity {
        queue.push(Frame { len: 0, bytes: [0; MAX_FRAME] }).ok().unwrap();
    }
    std::hint::black_box(&mut reader);
    for _ in 0..capacity { std::hint::black_box(reader.pop().unwrap()); }
    (queue, reader)
}

/// Delete segment files an earlier process prepared but never used.
fn remove_pending(base: &Path) {
    let dir = base.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let Some(name) = base.file_name().and_then(|n| n.to_str()) else { return };
    let prefix = format!("{name}.next-");
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if entry.file_name().to_str().is_some_and(|file| file.starts_with(&prefix)) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn prepare_next(base: &Path, serial: u64, symbol: &str, history: u64, capacity: usize, core_index: usize) -> io::Result<Prepared> {
    let pending = base.with_added_extension(format!("next-{serial}"));
    let file = File::create_new(&pending)?;
    file.try_lock()?;
    let (queue, reader) = prefaulted_ring(capacity);
    let durable = Arc::new(AtomicU64::new(0));
    let stalled = Arc::new(AtomicU8::new(0));
    let (handoff, wait) = std::sync::mpsc::channel::<Handoff>();
    let (base, symbol) = (base.to_path_buf(), symbol.to_owned());
    let (progress, disk_error) = (durable.clone(), stalled.clone());
    let worker = thread::Builder::new().name("matcher-wal".into()).spawn(move || {
        crate::restore_process_affinity()?;
        crate::pin_current_thread_to_core("ENGINE_WAL_CORES", core_index, "WAL writer");
        use std::os::unix::fs::FileExt;
        let Ok(Handoff { old, first }) = wait.recv() else {
            // The engine closed before it needed this segment.
            let _ = std::fs::remove_file(&pending);
            return Ok(());
        };
        if let Some(old) = old {
            old.join().map_err(|_| io::Error::other("WAL writer panicked"))??;
        }
        // The old segment is complete and its lock released: this one becomes visible.
        let handed = Instant::now();
        let identity = header(&symbol, history, first)?;
        file.write_all_at(&identity, 0)?;
        file.sync_all()?;
        let position = Position::create(&pending, &identity, first - 1)?;
        let named = base.with_added_extension(first.to_string());
        std::fs::rename(&pending, &named)?;
        std::fs::rename(wal_position::path_for(&pending), wal_position::path_for(&named))?;
        File::open(base.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")))?.sync_all()?;
        progress.store(first - 1, Ordering::Release);
        tracing::info!("WAL segment {first} visible {:?} after the handoff", handed.elapsed());
        let result = drive_pipeline(reader, identity.len() as u64, &progress, &disk_error,
            |offset, bytes| file.write_all_at(bytes, offset), || file.sync_data(),
            |last| position.publish(last)).and_then(|()| position.finish());
        if let Err(error) = &result { tracing::error!("matcher WAL stopped: {error}"); }
        result
    })?;
    Ok(Prepared { queue, worker, durable, stalled, handoff })
}

impl InputWal {
    pub(super) fn create(path: &Path, symbol: &str, history: u64, first: u64, capacity: usize, core_index: usize) -> io::Result<Self> {
        let identity = header(symbol, history, first)?;
        if capacity == 0 { return Err(invalid("empty WAL queue")); }
        remove_pending(path);
        let segment = seg_path(path, first);
        let mut file = File::create_new(&segment)?;
        file.try_lock()?;
        let position = Position::create(&segment, &identity, first - 1)?;
        file.write_all(&identity)?;
        file.sync_all()?;
        File::open(path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")))?.sync_all()?;
        let mut wal = Self::start(file, position, first, identity.len() as u64, capacity, core_index)?;
        wal.base = path.to_path_buf();
        wal.symbol = symbol.to_owned();
        wal.history = history;
        wal.segment_limit = std::env::var("MATCHER_WAL_SEGMENT_BYTES").ok().and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_SEGMENT_BYTES);
        Ok(wal)
    }

    #[cfg(test)]
    pub(super) fn with_segment_bytes(mut self, bytes: u64) -> Self { self.segment_limit = bytes; self }

    /// Reopen only a fully durable and contiguous history. Keep the file lock
    /// in the background writer until its last sync and position update finish.
    pub(super) fn resume(path: &Path, symbol: &str, history: u64, cut: u64,
        capacity: usize, core_index: usize) -> io::Result<Self> {
        if capacity == 0 { return Err(invalid("empty WAL queue")); }
        let next = cut.checked_add(1).ok_or_else(|| invalid("WAL sequence exhausted"))?;
        remove_pending(path);
        let (first, segment) = newest_segment(path, false)?;
        let file = File::options().read(true).write(true).open(&segment)?;
        file.try_lock()?;
        let identity = header(symbol, history, first)?;
        let position = Position::open_writer(&segment, &identity)?;
        if position.current()? != cut { return Err(invalid("WAL durable position differs from cut")); }
        let mut reader = WalReader::open_segment(path, &segment, symbol, history, first)?;
        reader.advance_to(cut)?;
        if reader.last != cut || reader.offset != file.metadata()?.len() {
            return Err(invalid("WAL cut differs from end of history"));
        }
        let mut wal = Self::start(file, position, next, reader.offset, capacity, core_index)?;
        wal.base = path.to_path_buf();
        wal.symbol = symbol.to_owned();
        wal.history = history;
        wal.segment_limit = std::env::var("MATCHER_WAL_SEGMENT_BYTES").ok().and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_SEGMENT_BYTES);
        wal.segment_bytes = reader.offset;
        Ok(wal)
    }

    fn start(file: File, position: Position, first: u64, offset: u64,
        capacity: usize, core_index: usize) -> io::Result<Self> {
        let (queue, reader) = prefaulted_ring(capacity);
        let durable = Arc::new(AtomicU64::new(first - 1));
        let progress = durable.clone();
        let stalled = Arc::new(AtomicU8::new(0));
        let disk_error = stalled.clone();
        let worker = thread::Builder::new().name("matcher-wal".into()).spawn(move || {
            crate::restore_process_affinity()?;
            crate::pin_current_thread_to_core("ENGINE_WAL_CORES", core_index, "WAL writer");
            use std::os::unix::fs::FileExt;
            let result = drive_pipeline(reader, offset, &progress, &disk_error,
                |offset, bytes| file.write_all_at(bytes, offset), || file.sync_data(),
                |last| position.publish(last)).and_then(|()| position.finish());
            if let Err(error) = &result { tracing::error!("matcher WAL stopped: {error}"); }
            result
        })?;
        Ok(Self { queue: Some(queue), worker: Some(worker), durable, stalled, next: first, base: std::path::PathBuf::new(),
            symbol: String::new(), history: 0, capacity, core_index, segment_limit: u64::MAX, segment_bytes: offset,
            upcoming: None, ready: None, prepared: 0, waiting_since: None })
    }

    fn begin_prepare(&mut self) -> io::Result<()> {
        let (base, symbol, history) = (self.base.clone(), self.symbol.clone(), self.history);
        let (capacity, core_index) = (self.capacity, self.core_index);
        self.prepared += 1;
        let serial = self.prepared;
        let (done, upcoming) = std::sync::mpsc::channel();
        thread::Builder::new().name("matcher-wal-prep".into()).spawn(move || {
            // Inherited the sequencer's CPU pin; this work must not run on that core.
            let _ = crate::restore_process_affinity();
            let started = Instant::now();
            let _ = done.send(prepare_next(&base, serial, &symbol, history, capacity, core_index));
            tracing::info!("WAL segment prepared in {:?}", started.elapsed());
        })?;
        self.upcoming = Some(upcoming);
        Ok(())
    }

    /// Move the input to the prepared segment. Nothing here touches the disk: the
    /// old writer drains and finishes on its own, and the new writer waits for it.
    fn switch_to(&mut self, next: Prepared) -> io::Result<()> {
        let waited = self.waiting_since.take().map_or(Duration::ZERO, |since| since.elapsed());
        tracing::info!("WAL rolling to a segment starting at {}; the input waited {waited:?} for it", self.next);
        let old_durable = self.durable.load(Ordering::Acquire);
        self.queue.take();
        let old = self.worker.take();
        // Until the old segment completes, nothing of the new one counts as durable.
        next.durable.store(old_durable, Ordering::Release);
        next.handoff.send(Handoff { old, first: self.next }).map_err(|_| io::Error::other("WAL writer stopped"))?;
        self.queue = Some(next.queue);
        self.worker = Some(next.worker);
        self.durable = next.durable;
        self.stalled = next.stalled;
        self.segment_bytes = 40;
        Ok(())
    }

    /// Roll to a new segment once the current one is full. The next segment is built in the
    /// background from 90% on. This never waits for the disk: when the next segment is not
    /// ready yet the current one simply keeps growing, and a slow disk only grows the backlog
    /// held by the WAL threads.
    pub(super) fn has_capacity(&mut self) -> io::Result<bool> {
        if self.upcoming.is_none() && self.ready.is_none() && self.segment_bytes >= self.segment_limit / 10 * 9 {
            self.begin_prepare()?;
        }
        if self.segment_bytes >= self.segment_limit {
            if self.ready.is_none() {
                match self.upcoming.as_ref().map(|channel| channel.try_recv()) {
                    Some(Ok(prepared)) => { self.upcoming = None; self.ready = Some(prepared?); }
                    Some(Err(std::sync::mpsc::TryRecvError::Empty)) => {
                        self.waiting_since.get_or_insert_with(Instant::now);
                        return Ok(true);
                    }
                    _ => return Err(io::Error::other("WAL segment preparation stopped")),
                }
            }
            let next = self.ready.take().unwrap();
            self.switch_to(next)?;
        }
        let queue = self.queue.as_ref().unwrap();
        if queue.is_abandoned() { return Err(io::Error::other("WAL writer stopped")); }
        Ok(true)
    }

    /// Tests want deterministic segments: wait until a full segment has really rolled.
    #[cfg(test)]
    pub(super) fn roll_if_due(&mut self) {
        loop {
            self.has_capacity().unwrap();
            if self.segment_bytes < self.segment_limit { return; }
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[cfg(test)]
    pub(super) fn append(&mut self, seq: u64, ts: u64, msg: &InboundMsg) -> io::Result<()> {
        self.append_frame(seq, Frame::new(seq, ts, msg))
    }

    /// True when the in-memory ring cannot take another frame.
    pub(super) fn ring_full(&self) -> bool { self.queue.as_ref().is_some_and(|queue| queue.is_full()) }

    pub(super) fn append_frame(&mut self, seq: u64, frame: Frame) -> io::Result<()> {
        if seq != self.next { return Err(invalid("WAL input sequence is not contiguous")); }
        let next = seq.checked_add(1).ok_or_else(|| invalid("WAL sequence exhausted"))?;
        let queue = self.queue.as_mut().unwrap();
        // The caller checks the ring first; the matcher never waits for the WAL threads.
        queue.push(frame).map_err(|_| io::Error::other("WAL ring is full"))?;
        self.next = next;
        self.segment_bytes += u64::from(frame.len) + 5;
        Ok(())
    }

    pub(super) fn durable_through(&self) -> u64 { self.durable.load(Ordering::Acquire) }

    fn close(&mut self) -> io::Result<()> {
        self.queue.take();
        // A prepared segment that was never used is deleted by its own writer.
        let unused = self.ready.take().or_else(|| self.upcoming.take().and_then(|channel| channel.recv().ok()?.ok()));
        if let Some(unused) = unused {
            drop(unused.handoff);
            let _ = unused.worker.join();
        }
        if let Some(worker) = self.worker.take() {
            worker.join().map_err(|_| io::Error::other("WAL writer panicked"))??;
        }
        Ok(())
    }

    pub(super) fn finish(mut self) -> io::Result<u64> {
        self.close()?;
        Ok(self.durable_through())
    }
}

impl Drop for InputWal {
    fn drop(&mut self) {
        if let Err(error) = self.close() { tracing::error!("closing matcher WAL: {error}"); }
    }
}

struct WrittenBatch {
    offset: u64,
    last: u64,
    bytes: Vec<u8>,
}

fn retry_disk(stalled: &AtomicU8, bit: u8, mut operation: impl FnMut() -> io::Result<()>) {
    if let Err(error) = operation() {
        stalled.fetch_or(bit, Ordering::AcqRel);
        tracing::error!("matcher WAL disk operation stalled: {error}");
        loop {
            thread::sleep(Duration::from_millis(100));
            if operation().is_ok() { break; }
        }
        stalled.fetch_and(!bit, Ordering::Release);
    }
}

pub(super) fn setting(name: &str, default: usize) -> usize {
    match std::env::var(name) {
        Ok(value) => value.parse().ok().filter(|&n| n > 0)
            .unwrap_or_else(|| panic!("{name} must be a positive integer, got {value:?}")),
        Err(_) => default,
    }
}

/// Frames the sequencer can queue before the WAL threads take them, from `MATCHER_WAL_QUEUE`
/// (89 bytes each; the default of 1,048,576 is 89 MiB, about a second at a million commands a second).
pub(super) fn queue_capacity() -> usize {
    static CAPACITY: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CAPACITY.get_or_init(|| {
        let frames = setting("MATCHER_WAL_QUEUE", 1_048_576);
        tracing::info!("matcher WAL queue: {frames} frames ({} MiB)", frames * 89 >> 20);
        frames
    })
}

/// Most bytes allowed to wait for the disk, from `MATCHER_WAL_BACKLOG_MB` (default 512). Past it
/// the ring fills and commands are refused rather than the backlog growing.
fn backlog_limit() -> usize {
    static LIMIT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        let mb = setting("MATCHER_WAL_BACKLOG_MB", 512);
        tracing::info!("matcher WAL backlog limit: {mb} MiB");
        mb << 20
    })
}

/// Frames between the sequencer and the matching thread, from `MATCHER_LOCAL_QUEUE`
/// (89 bytes each; the default of 262,144 is 22 MiB, about a quarter of a second at a million
/// commands a second).
pub(super) fn local_queue_capacity() -> usize {
    static CAPACITY: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CAPACITY.get_or_init(|| {
        let frames = setting("MATCHER_LOCAL_QUEUE", 262_144);
        tracing::info!("matcher local queue: {frames} frames ({} MiB)", frames * 89 >> 20);
        frames
    })
}

/// Three stages on three threads, so that none of them waits for another's I/O (the backlog between
/// them is capped by `MATCHER_WAL_BACKLOG_MB`; at the cap the ring fills and commands are refused):
/// the collector drains the sequencer's ring into batches, the writer thread writes them,
/// the sync thread makes them durable and publishes the durable position.
fn drive_pipeline(queue: Consumer<Frame>, offset: u64, durable: &AtomicU64, stalled: &AtomicU8,
    write: impl Fn(u64, &[u8]) -> io::Result<()> + Sync,
    sync: impl FnMut() -> io::Result<()> + Send,
    publish: impl FnMut(u64) -> io::Result<()> + Send) -> io::Result<()> {
    drive_pipeline_limited(queue, offset, durable, stalled, backlog_limit(), write, sync, publish)
}

/// `limit` is the most bytes allowed to wait for the disk; past it the collector stops draining
/// the ring, so the ring fills and the sequencer refuses commands instead of the backlog growing.
fn drive_pipeline_limited(queue: Consumer<Frame>, offset: u64, durable: &AtomicU64, stalled: &AtomicU8, limit: usize,
    write: impl Fn(u64, &[u8]) -> io::Result<()> + Sync,
    mut sync: impl FnMut() -> io::Result<()> + Send,
    mut publish: impl FnMut(u64) -> io::Result<()> + Send) -> io::Result<()> {
    use std::sync::{mpsc, Mutex};
    use std::sync::atomic::AtomicUsize;
    const WRITE_ERROR: u8 = 1;
    const SYNC_ERROR: u8 = 2;
    let first = durable.load(Ordering::Acquire);
    // Bytes handed to the writer and not yet durable.
    let backlog = AtomicUsize::new(0);
    let (free, buffers) = mpsc::channel::<Vec<u8>>();
    let (submit, submitted) = mpsc::channel::<WrittenBatch>();
    let (written, pending) = mpsc::channel::<WrittenBatch>();
    let gate = Mutex::new(());
    thread::scope(|scope| {
        let (gate_ref, write_ref, backlog_ref) = (&gate, &write, &backlog);
        let free_sync = free.clone();
        let worker = thread::Builder::new().name("matcher-wal-sync".into()).spawn_scoped(scope, move || {
            let mut group = Vec::new();
            while let Ok(batch) = pending.recv() {
                group.push(batch);
                group.extend(pending.try_iter());
                if let Err(error) = sync() {
                    stalled.fetch_or(SYNC_ERROR, Ordering::AcqRel);
                    tracing::error!("matcher WAL sync failed: {error}");
                    // Include writes made while sync was in flight in the repair.
                    let _guard = gate_ref.lock().unwrap();
                    group.extend(pending.try_iter());
                    retry_disk(stalled, SYNC_ERROR, || {
                        for batch in &group { write_ref(batch.offset, &batch.bytes)?; }
                        sync()
                    });
                    stalled.fetch_and(!SYNC_ERROR, Ordering::Release);
                }
                let last = group.last().unwrap().last;
                retry_disk(stalled, SYNC_ERROR, || publish(last));
                durable.store(last, Ordering::Release);
                for mut batch in group.drain(..) {
                    backlog_ref.fetch_sub(batch.bytes.len(), Ordering::AcqRel);
                    batch.bytes.clear();
                    let _ = free_sync.send(batch.bytes);
                }
            }
        })?;
        let writer = thread::Builder::new().name("matcher-wal-write".into()).spawn_scoped(scope, move || {
            while let Ok(batch) = submitted.recv() {
                let _guard = gate_ref.lock().unwrap();
                retry_disk(stalled, WRITE_ERROR, || write_ref(batch.offset, &batch.bytes));
                // Hand the batch over before the gate opens: a failed sync takes the gate to
                // collect every written batch, and one still on its way would be left out of
                // the repair.
                let sent = written.send(batch);
                drop(_guard);
                if sent.is_err() { break; }
            }
        })?;
        let mut behind_since: Option<Instant> = None;
        let result = collect_batches(queue, first, offset, || backlog.load(Ordering::Acquire) >= limit, |offset, last, bytes| {
            let mut buffer = buffers.try_recv().unwrap_or_default();
            if buffer.capacity() == 0 { buffer.reserve_exact(MAX_BATCH_BYTES + MAX_FRAME + 5); }
            std::mem::swap(bytes, &mut buffer);
            let size = buffer.len();
            let queued = backlog.fetch_add(size, Ordering::AcqRel) + size;
            if queued > 32 << 20 {
                if behind_since.is_none() {
                    behind_since = Some(Instant::now());
                    tracing::warn!("matcher WAL is {} MiB behind the disk", queued >> 20);
                }
            } else if let Some(since) = behind_since.take() {
                tracing::info!("matcher WAL caught up with the disk after {:?}", since.elapsed());
            }
            submit.send(WrittenBatch { offset, last, bytes: buffer })
                .map_err(|_| io::Error::other("WAL writer thread stopped"))
        });
        drop(submit);
        writer.join().map_err(|_| io::Error::other("WAL writer thread panicked"))?;
        worker.join().map_err(|_| io::Error::other("WAL sync thread panicked"))?;
        result
    })
}

fn collect_batches(mut queue: Consumer<Frame>, mut last: u64, mut offset: u64,
    held: impl Fn() -> bool,
    mut store: impl FnMut(u64, u64, &mut Vec<u8>) -> io::Result<()>) -> io::Result<()> {
    let mut bytes = Vec::with_capacity(MAX_BATCH_BYTES + MAX_FRAME + 5);
    let sync_interval = Duration::from_millis(10);
    let mut sync_time = Instant::now();
    loop {
        let closed = queue.is_abandoned();
        if closed {
            // rtrb observes the last producer drop through a relaxed Arc count.
            std::sync::atomic::fence(Ordering::Acquire);
        }
        let held_back = held();
        while bytes.len() < MAX_BATCH_BYTES && !held_back {
            let Ok(frame) = queue.pop() else { break };
            let body = &frame.bytes[..frame.len as usize];
            bytes.push(frame.len);
            bytes.extend_from_slice(body);
            bytes.extend_from_slice(&crc32c::crc32c(body).to_le_bytes());
            last += 1;
        }
        let drained = bytes.len() < MAX_BATCH_BYTES;
        if !bytes.is_empty() && (!drained || closed || sync_time.elapsed() >= sync_interval) {
            let size = bytes.len();
            store(offset, last, &mut bytes)?;
            offset += size as u64;
            sync_time = Instant::now();
        }
        if closed && drained && !held_back { return Ok(()); }
        if drained { thread::sleep(Duration::from_micros(100)); }
    }
}

type Record = (u64, u64, InboundMsg);

pub(super) struct WalReader {
    base: std::path::PathBuf,
    symbol: String,
    history: u64,
    /// First sequence of the segment being read.
    first: u64,
    position: Option<Position>,
    input: BufReader<File>,
    offset: u64,
    last: u64,
}

impl WalReader {
    pub(super) fn open(base: &Path, symbol: &str, history: u64, first: u64) -> io::Result<Self> {
        Self::open_segment(base, &seg_path(base, first), symbol, history, first)
    }

    /// Open the segment that holds record `after + 1`; the caller then skips to `after`.
    /// Fails when retention already removed it.
    pub(super) fn open_from(base: &Path, symbol: &str, history: u64, after: u64) -> io::Result<Self> {
        let (first, _) = list_segments(base)?.into_iter().rev().find(|(first, _)| *first <= after + 1)
            .ok_or_else(|| invalid("WAL no longer holds the requested sequence"))?;
        Self::open(base, symbol, history, first)
    }

    fn open_segment(base: &Path, segment: &Path, symbol: &str, history: u64, first: u64) -> io::Result<Self> {
        let mut input = BufReader::new(File::open(segment)?);
        let mut identity = [0; 40];
        input.read_exact(&mut identity)?;
        if identity != header(symbol, history, first)? { return Err(invalid("WAL segment identity mismatch")); }
        Ok(Self { base: base.to_path_buf(), symbol: symbol.to_owned(), history, first,
            position: Position::open(segment, &identity)?, input, offset: 40, last: first - 1 })
    }

    /// At a clean end of segment, continue in the next one once every record of
    /// this segment has been read.
    fn enter_next_segment(&mut self) -> io::Result<bool> {
        let next = self.last + 1;
        // A segment with no records yet has nothing after it; never mistake it for its own successor.
        if next <= self.first { return Ok(false); }
        let path = self.base.with_added_extension(next.to_string());
        if !path.exists() { return Ok(false); }
        let mut reader = Self::open_segment(&self.base, &path, &self.symbol, self.history, next)?;
        reader.last = self.last;
        *self = reader;
        Ok(true)
    }

    pub(super) fn read_through(&mut self, seq: u64) -> io::Result<Option<Record>> {
        if seq <= self.last { return Err(invalid("live overlap out of order")); }
        for _ in 0..4096 {
            match self.next(true)? {
                Some(record) if record.0 == seq => return Ok(Some(record)),
                Some(_) => {},
                None => break,
            }
        }
        Ok(None)
    }

    /// Highest sequence the writer has published as synced, in the current segment.
    pub(super) fn durable(&self) -> io::Result<u64> {
        self.position.as_ref().ok_or_else(|| invalid("WAL has no position file"))?.current()
    }

    pub(super) fn last(&self) -> u64 { self.last }

    /// Move on once the current segment is completely read and a later one exists.
    pub(super) fn try_next_segment(&mut self) -> io::Result<bool> { self.enter_next_segment() }

    pub(super) fn sync_through(&mut self, seq: u64) -> io::Result<()> {
        while self.last < seq {
            if self.next(true)?.is_none() { thread::sleep(Duration::from_millis(1)); }
        }
        match &self.position {
            Some(position) => {
                while position.current()? < seq {
                    thread::sleep(Duration::from_millis(1));
                }
                Ok(())
            }
            None => self.input.get_ref().sync_data(),
        }
    }

    pub(super) fn advance_to(&mut self, sequence: u64) -> io::Result<()> {
        while self.last < sequence {
            if self.next(false)?.is_none() { return Err(invalid("snapshot ahead of WAL")); }
        }
        Ok(())
    }

    /// A live append can stop inside a frame while the writer is in pwrite.
    /// Leave the cursor at its first byte so the next poll reads it whole.
    pub(super) fn next(&mut self, live: bool) -> io::Result<Option<Record>> {
        use std::io::{Seek, SeekFrom};
        let Some(&len) = self.input.fill_buf()?.first() else {
            return if self.enter_next_segment()? { self.next(live) } else { Ok(None) };
        };
        self.input.consume(1);
        let mut bytes = [0; MAX_FRAME + 4];
        if !matches!(len, 48 | 88) { return Err(invalid("invalid WAL frame size")); }
        let n = len as usize;
        if let Err(error) = self.input.read_exact(&mut bytes[..n+4]) {
            if live && error.kind() == io::ErrorKind::UnexpectedEof {
                self.input.seek(SeekFrom::Start(self.offset))?;
                return Ok(None);
            }
            return Err(error);
        }
        let body = &bytes[..n];
        if crc32c::crc32c(body).to_le_bytes() != bytes[n..n+4] {
            return Err(invalid("invalid WAL checksum"));
        }
        let record = replica::decode(body).ok_or_else(|| invalid("invalid WAL command"))?;
        if !replica::is_next(self.last, record.0) { return Err(invalid("noncontiguous WAL sequence")); }
        self.last = record.0;
        self.offset += n as u64 + 5;
        Ok(Some(record))
    }
}

pub(crate) fn replay(path: &Path, symbol: &str, history: u64, first: u64,
    mut apply: impl FnMut(u64, u64, InboundMsg) -> io::Result<()>) -> io::Result<u64> {
    let mut reader = WalReader::open(path, symbol, history, first)?;
    while let Some((seq, ts, msg)) = reader.next(false)? { apply(seq, ts, msg)?; }
    Ok(reader.last)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TailRepair {
    /// Last sequence that is complete and contiguous in the file.
    pub last: u64,
    /// Sequence the position file promised was synced.
    pub durable: u64,
    pub kept_bytes: u64,
    pub discarded_bytes: u64,
    /// Frames added from the standby's buffer (backfill only).
    pub appended: u64,
}

/// Cut the unusable tail off a WAL whose writer is gone, as after a power cut.
///
/// The position file bounds what the writer promised was synced. Everything up
/// to it must be intact, otherwise durable data was lost and the repair is
/// refused. Past it, complete contiguous records are kept and published; the
/// first incomplete, damaged or out-of-order record ends the log, because the
/// sequence cannot continue across a hole. Only the owner may call this: it
/// fails while another process holds the writer lock, since a live writer's
/// half-written record looks the same as a torn one. With `apply` false it only
/// reports what it would cut.
pub(crate) fn repair_tail(base: &Path, symbol: &str, history: u64, apply: bool) -> io::Result<TailRepair> {
    let (first, path) = newest_segment(base, apply)?;
    let path = path.as_path();
    let file = File::options().read(true).write(true).open(path)?;
    file.try_lock()?;
    let identity = header(symbol, history, first)?;
    // A log without a position file cannot tell a torn tail from damage.
    let position = Position::open_writer(path, &identity)?;
    let durable = position.current()?;
    let mut reader = WalReader::open_segment(base, path, symbol, history, first)?;
    loop {
        match reader.next(false) {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(error) if matches!(error.kind(), io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof) => break,
            Err(error) => return Err(error),
        }
    }
    if reader.last < durable {
        return Err(io::Error::new(io::ErrorKind::InvalidData,
            format!("WAL is intact only through {} but sequence {durable} was published as durable", reader.last)));
    }
    let report = TailRepair { last: reader.last, durable, kept_bytes: reader.offset,
        discarded_bytes: file.metadata()?.len() - reader.offset, appended: 0 };
    if apply {
        if report.discarded_bytes > 0 { file.set_len(reader.offset)?; }
        file.sync_all()?;
        if reader.last > durable { position.publish(reader.last)?; }
        position.finish()?;
    }
    Ok(report)
}

/// After the writer died, bring the file up to `through` using frames the
/// standby already executed but the writer had not yet persisted. The standby
/// must be at or ahead of the file, and `frame_at` must cover every missing
/// sequence; otherwise nothing is appended. Owner only, like `repair_tail`.
pub(crate) fn backfill(base: &Path, symbol: &str, history: u64, through: u64,
    frame_at: impl Fn(u64) -> Option<Frame>) -> io::Result<TailRepair> {
    let repair = repair_tail(base, symbol, history, true)?;
    let (first, path) = newest_segment(base, false)?;
    let path = path.as_path();
    if repair.last > through {
        return Err(io::Error::other(format!("WAL holds {} but the standby is only at {through}", repair.last)));
    }
    for seq in repair.last + 1..=through {
        if frame_at(seq).is_none() {
            return Err(io::Error::other(format!("standby buffer no longer holds sequence {seq}")));
        }
    }
    if repair.last == through { return Ok(repair); }
    use std::os::unix::fs::FileExt;
    let file = File::options().read(true).write(true).open(path)?;
    file.try_lock()?;
    let position = Position::open_writer(path, &header(symbol, history, first)?)?;
    let mut offset = repair.kept_bytes;
    for seq in repair.last + 1..=through {
        let frame = frame_at(seq).expect("checked above");
        let body = frame.body();
        let mut record = [0u8; MAX_FRAME + 5];
        record[0] = frame.len;
        record[1..1 + body.len()].copy_from_slice(body);
        record[1 + body.len()..5 + body.len()].copy_from_slice(&crc32c::crc32c(body).to_le_bytes());
        let size = body.len() + 5;
        file.write_all_at(&record[..size], offset)?;
        offset += size as u64;
    }
    file.sync_all()?;
    position.publish(through)?;
    position.finish()?;
    Ok(TailRepair { last: through, durable: through, kept_bytes: offset, discarded_bytes: repair.discarded_bytes,
        appended: through - repair.last })
}

#[cfg(test)]
mod tail_tests {
    use super::*;
    use lightning_transport::wire::sbe::CancelOrderRequest;

    fn cancel(seq: u64) -> InboundMsg {
        InboundMsg::CancelOrder(CancelOrderRequest {
            order_id: seq + 100, participant_id: 4, response_stream_id: 200, _pad: [0; 4],
        })
    }

    /// A WAL with `durable` records, all synced and published, writer closed.
    fn durable_wal(durable: u64) -> TestWal {
        let fixture = TestWal::new();
        let mut wal = InputWal::create(&fixture.0, "BTC_USDT", 7, 1, 16, 0).unwrap();
        for seq in 1..=durable { wal.append(seq, 1000 + seq, &cancel(seq)).unwrap(); }
        assert_eq!(wal.finish().unwrap(), durable);
        fixture
    }

    /// Append a complete record without touching the position file, as a crash
    /// leaves it when the sync finished but the position update did not.
    fn append_unpublished(path: &Path, seq: u64) {
        let frame = Frame::new(seq, 1000 + seq, &cancel(seq));
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        file.write_all(&[frame.len]).unwrap();
        file.write_all(frame.body()).unwrap();
        file.write_all(&crc32c::crc32c(frame.body()).to_le_bytes()).unwrap();
    }

    fn append_raw(path: &Path, bytes: &[u8]) {
        std::fs::OpenOptions::new().append(true).open(path).unwrap().write_all(bytes).unwrap();
    }

    fn repair(path: &Path, apply: bool) -> io::Result<TailRepair> {
        repair_tail(path, "BTC_USDT", 7, apply)
    }

    fn recovers_to(path: &Path, last: u64) {
        assert_eq!(replay(path, "BTC_USDT", 7, 1, |_, _, _| Ok(())).unwrap(), last);
        InputWal::resume(path, "BTC_USDT", 7, last, 16, 0).unwrap().finish().unwrap();
    }

    #[test]
    fn half_written_record_after_the_durable_prefix_is_cut_off() {
        let fixture = durable_wal(5);
        let path = &fixture.0;
        let clean = std::fs::read(path).unwrap();
        append_raw(path, &[48, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
        assert!(replay(path, "BTC_USDT", 7, 1, |_, _, _| Ok(())).is_err());
        let report = repair(path, true).unwrap();
        assert_eq!((report.last, report.durable, report.discarded_bytes), (5, 5, 12));
        assert_eq!(std::fs::read(path).unwrap(), clean);
        recovers_to(path, 5);
    }

    #[test]
    fn zero_filled_tail_from_a_power_cut_is_cut_off() {
        let fixture = durable_wal(3);
        let path = &fixture.0;
        let clean = std::fs::read(path).unwrap();
        append_raw(path, &[0; 4096]);
        let report = repair(path, true).unwrap();
        assert_eq!((report.last, report.discarded_bytes), (3, 4096));
        assert_eq!(std::fs::read(path).unwrap(), clean);
        recovers_to(path, 3);
    }

    #[test]
    fn complete_records_past_the_published_position_are_kept_and_published() {
        let fixture = durable_wal(5);
        let path = &fixture.0;
        append_unpublished(path, 6);
        append_unpublished(path, 7);
        let before = std::fs::read(path).unwrap();
        append_raw(path, &[88, 9, 9, 9]);
        let report = repair(path, true).unwrap();
        assert_eq!((report.last, report.durable, report.discarded_bytes), (7, 5, 4));
        assert_eq!(std::fs::read(path).unwrap(), before);
        let position = Position::open(path, &header("BTC_USDT", 7, 1).unwrap()).unwrap().unwrap();
        assert_eq!(position.current().unwrap(), 7);
        recovers_to(path, 7);
    }

    #[test]
    fn a_damaged_record_past_the_durable_prefix_ends_the_log_there() {
        let fixture = durable_wal(2);
        let path = &fixture.0;
        append_unpublished(path, 3);
        let good = std::fs::read(path).unwrap();
        append_unpublished(path, 4);
        let mut bytes = std::fs::read(path).unwrap();
        let last = bytes.len() - 3;
        bytes[last] ^= 0xff;
        append_unpublished(path, 5); // valid, but unreachable behind the damaged record
        let mut tail = std::fs::read(path).unwrap();
        tail[..bytes.len()].copy_from_slice(&bytes);
        std::fs::write(path, &tail).unwrap();
        let report = repair(path, true).unwrap();
        assert_eq!(report.last, 3);
        assert_eq!(std::fs::read(path).unwrap(), good);
    }

    #[test]
    fn damage_inside_the_durable_prefix_is_refused_and_the_file_is_untouched() {
        let fixture = durable_wal(5);
        let path = &fixture.0;
        let mut bytes = std::fs::read(path).unwrap();
        bytes[40 + 53 * 2 + 10] ^= 0xff; // inside the third record
        std::fs::write(path, &bytes).unwrap();
        assert!(repair(path, true).is_err());
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }

    #[test]
    fn position_beyond_what_the_file_holds_is_refused() {
        let fixture = durable_wal(5);
        let path = &fixture.0;
        let mut bytes = std::fs::read(path).unwrap();
        bytes.truncate(bytes.len() - 53); // the fifth record was lost although published
        std::fs::write(path, &bytes).unwrap();
        assert!(repair(path, true).is_err());
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }

    #[test]
    fn a_log_without_a_position_file_is_refused() {
        let fixture = durable_wal(2);
        let path = &fixture.0;
        append_raw(path, &[48, 1]);
        std::fs::remove_file(wal_position::path_for(path)).unwrap();
        assert!(repair(path, true).is_err());
    }

    #[test]
    fn a_live_writer_blocks_the_repair() {
        let fixture = TestWal::new();
        let path = &fixture.0;
        let _writer = InputWal::create(path, "BTC_USDT", 7, 1, 4, 0).unwrap();
        assert!(repair(path, true).is_err());
    }

    #[test]
    fn dry_run_reports_without_changing_anything() {
        let fixture = durable_wal(4);
        let path = &fixture.0;
        append_raw(path, &[0; 10]);
        let before = std::fs::read(path).unwrap();
        let report = repair(path, false).unwrap();
        assert_eq!((report.last, report.discarded_bytes), (4, 10));
        assert_eq!(std::fs::read(path).unwrap(), before);
    }

    #[test]
    fn an_intact_log_reports_nothing_to_cut() {
        let fixture = durable_wal(4);
        let report = repair(&fixture.0, true).unwrap();
        assert_eq!((report.last, report.discarded_bytes), (4, 0));
    }

    fn ring(from: u64, to: u64) -> std::collections::HashMap<u64, Frame> {
        (from..=to).map(|seq| (seq, Frame::new(seq, 1000 + seq, &cancel(seq)))).collect()
    }

    #[test]
    fn backfill_appends_frames_the_dead_writer_never_persisted() {
        let fixture = durable_wal(5);
        let path = &fixture.0;
        append_raw(path, &[48, 1, 2]); // torn tail as well
        let frames = ring(1, 9);
        let report = backfill(path, "BTC_USDT", 7, 9, |s| frames.get(&s).copied()).unwrap();
        assert_eq!((report.last, report.durable, report.appended), (9, 9, 4));
        recovers_to(path, 9);
        let reference = durable_wal(9);
        assert_eq!(std::fs::read(path).unwrap(), std::fs::read(&reference.0).unwrap());
    }

    #[test]
    fn backfill_refuses_when_the_buffer_has_lost_the_gap() {
        let fixture = durable_wal(5);
        let before = std::fs::read(&fixture.0).unwrap();
        let frames = ring(8, 9);
        assert!(backfill(&fixture.0, "BTC_USDT", 7, 9, |s| frames.get(&s).copied()).is_err());
        assert_eq!(std::fs::read(&fixture.0).unwrap(), before);
    }

    #[test]
    fn backfill_refuses_when_the_standby_is_behind_the_file() {
        let fixture = durable_wal(5);
        let frames = ring(1, 9);
        assert!(backfill(&fixture.0, "BTC_USDT", 7, 4, |s| frames.get(&s).copied()).is_err());
    }

    #[test]
    fn backfill_is_a_no_op_when_the_file_already_matches() {
        let fixture = durable_wal(5);
        let before = std::fs::read(&fixture.0).unwrap();
        assert_eq!(backfill(&fixture.0, "BTC_USDT", 7, 5, |_| None).unwrap().last, 5);
        assert_eq!(std::fs::read(&fixture.0).unwrap(), before);
    }
}

#[cfg(test)]
mod segment_tests {
    use super::*;
    use lightning_transport::wire::sbe::CancelOrderRequest;

    fn cancel(seq: u64) -> InboundMsg {
        InboundMsg::CancelOrder(CancelOrderRequest { order_id: seq, participant_id: 1, response_stream_id: 2, _pad: [0; 4] })
    }

    /// Write `count` records, rolling every ~5 records, then close the writer.
    fn rolled(count: u64) -> TestWal {
        let fixture = TestWal::new();
        let mut wal = InputWal::create(&fixture.0, "BTC_USDT", 7, 1, 16, 0).unwrap().with_segment_bytes(5 * 53);
        for seq in 1..=count {
            wal.roll_if_due();
            wal.append(seq, 1000 + seq, &cancel(seq)).unwrap();
        }
        assert_eq!(wal.finish().unwrap(), count);
        fixture
    }

    fn replayed(base: &Path) -> Vec<u64> {
        let mut seen = Vec::new();
        replay(base, "BTC_USDT", 7, 1, |seq, _, _| { seen.push(seq); Ok(()) }).unwrap();
        seen
    }

    #[test]
    fn reading_an_empty_or_fully_read_segment_ends_instead_of_looping() {
        let fixture = TestWal::new();
        InputWal::create(&fixture.0, "BTC_USDT", 7, 1, 16, 0).unwrap().finish().unwrap();
        let mut reader = WalReader::open(&fixture.0, "BTC_USDT", 7, 1).unwrap();
        assert!(reader.next(true).unwrap().is_none());
        assert!(reader.next(false).unwrap().is_none());
        let rolled = rolled(7);
        let mut reader = WalReader::open(&rolled.0, "BTC_USDT", 7, 1).unwrap();
        let mut count = 0;
        while reader.next(true).unwrap().is_some() { count += 1; }
        assert_eq!(count, 7);
        assert!(reader.next(true).unwrap().is_none());
    }

    #[test]
    fn a_trimmed_history_still_exists_and_starts_at_its_oldest_segment() {
        let fixture = rolled(12);
        assert!(exists(&fixture.0).unwrap());
        trim(&fixture.0, 7).unwrap();
        assert!(!fixture.0.exists());
        assert!(exists(&fixture.0).unwrap());
        assert_eq!(oldest_first(&fixture.0).unwrap(), 6);
        let mut seen = Vec::new();
        replay(&fixture.0, "BTC_USDT", 7, 6, |seq, _, _| { seen.push(seq); Ok(()) }).unwrap();
        assert_eq!(seen, (6..=12).collect::<Vec<_>>());
        assert!(!exists(&TestWal::new().0).unwrap());
    }

    #[test]
    fn the_writer_rolls_to_new_segments_and_replay_reads_across_them() {
        let fixture = rolled(12);
        let segments = list_segments(&fixture.0).unwrap();
        assert_eq!(segments.iter().map(|s| s.0).collect::<Vec<_>>(), vec![1, 6, 11]);
        assert_eq!(replayed(&fixture.0), (1..=12).collect::<Vec<_>>());
    }

    #[test]
    fn the_durable_position_never_runs_ahead_of_the_files_across_rolls() {
        let fixture = TestWal::new();
        let mut wal = InputWal::create(&fixture.0, "BTC_USDT", 7, 1, 16, 0).unwrap().with_segment_bytes(5 * 53);
        for seq in 1..=40 {
            wal.roll_if_due();
            let claimed = wal.durable_through();
            wal.append(seq, 1000 + seq, &cancel(seq)).unwrap();
            // Whatever is claimed durable must be readable from the files already.
            let on_disk = replayed(&fixture.0).len() as u64;
            assert!(claimed <= on_disk, "durable {claimed} but the files hold {on_disk}");
        }
        assert_eq!(wal.finish().unwrap(), 40);
        assert_eq!(replayed(&fixture.0), (1..=40).collect::<Vec<_>>());
    }

    #[test]
    fn a_prepared_segment_that_was_never_used_leaves_no_file_behind() {
        let fixture = TestWal::new();
        let mut wal = InputWal::create(&fixture.0, "BTC_USDT", 7, 1, 16, 0).unwrap().with_segment_bytes(5 * 53);
        for seq in 1..=4 {
            assert!(wal.has_capacity().unwrap());
            wal.append(seq, 1000 + seq, &cancel(seq)).unwrap();
        }
        assert!(wal.has_capacity().unwrap()); // 90% full: the next segment is being prepared
        assert_eq!(wal.finish().unwrap(), 4);
        let dir = fixture.0.parent().unwrap();
        let prefix = format!("{}.next-", fixture.0.file_name().unwrap().to_str().unwrap());
        let left: Vec<_> = std::fs::read_dir(dir).unwrap().flatten()
            .filter(|e| e.file_name().to_str().unwrap().starts_with(&prefix)).collect();
        assert!(left.is_empty(), "left behind: {left:?}");
        assert_eq!(list_segments(&fixture.0).unwrap().len(), 1);
    }

    #[test]
    fn open_from_starts_in_the_segment_holding_the_next_record() {
        let fixture = rolled(12);
        let mut reader = WalReader::open_from(&fixture.0, "BTC_USDT", 7, 7).unwrap();
        reader.advance_to(7).unwrap();
        assert_eq!(reader.next(false).unwrap().unwrap().0, 8);
    }

    #[test]
    fn trim_removes_only_segments_entirely_covered_and_never_the_newest() {
        let fixture = rolled(12);
        assert_eq!(trim(&fixture.0, 7).unwrap(), 1); // segment 1..=5 only; 6..=10 still holds 8
        assert_eq!(list_segments(&fixture.0).unwrap().iter().map(|s| s.0).collect::<Vec<_>>(), vec![6, 11]);
        assert!(!wal_position::path_for(&fixture.0).exists());
        assert_eq!(trim(&fixture.0, 1000).unwrap(), 1); // newest segment stays
        assert_eq!(list_segments(&fixture.0).unwrap().iter().map(|s| s.0).collect::<Vec<_>>(), vec![11]);
        let mut reader = WalReader::open_from(&fixture.0, "BTC_USDT", 7, 10).unwrap();
        reader.advance_to(10).unwrap();
        assert_eq!(reader.next(false).unwrap().unwrap().0, 11);
        assert!(WalReader::open_from(&fixture.0, "BTC_USDT", 7, 4).is_err());
        for (_, path) in list_segments(&fixture.0).unwrap() { let _ = std::fs::remove_file(wal_position::path_for(&path)); let _ = std::fs::remove_file(path); }
    }

    #[test]
    fn resume_continues_in_the_newest_segment() {
        let fixture = rolled(12);
        let mut wal = InputWal::resume(&fixture.0, "BTC_USDT", 7, 12, 16, 0).unwrap();
        wal.append(13, 1013, &cancel(13)).unwrap();
        assert_eq!(wal.finish().unwrap(), 13);
        assert_eq!(replayed(&fixture.0), (1..=13).collect::<Vec<_>>());
    }

    #[test]
    fn repair_and_backfill_work_on_the_newest_segment() {
        let fixture = rolled(12);
        let newest = list_segments(&fixture.0).unwrap().pop().unwrap().1;
        std::fs::OpenOptions::new().append(true).open(&newest).unwrap().write_all(&[48, 1, 2]).unwrap();
        let frames: std::collections::HashMap<u64, Frame> =
            (1..=14).map(|s| (s, Frame::new(s, 1000 + s, &cancel(s)))).collect();
        let report = backfill(&fixture.0, "BTC_USDT", 7, 14, |s| frames.get(&s).copied()).unwrap();
        assert_eq!((report.last, report.discarded_bytes), (14, 3));
        assert_eq!(replayed(&fixture.0), (1..=14).collect::<Vec<_>>());
    }

    #[test]
    fn a_newest_segment_with_a_torn_header_is_dropped_by_repair() {
        let fixture = rolled(10); // segments 1, 6; 11 not created yet
        let torn = seg_path(&fixture.0, 11);
        std::fs::write(&torn, [1u8; 17]).unwrap();
        let report = repair_tail(&fixture.0, "BTC_USDT", 7, true).unwrap();
        assert_eq!(report.last, 10);
        assert!(!torn.exists());
        assert_eq!(replayed(&fixture.0), (1..=10).collect::<Vec<_>>());
    }
}
