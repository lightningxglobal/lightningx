#[cfg(test)]
mod tests {
    use super::*;
    use lightning_transport::wire::sbe::CancelOrderRequest;
    use std::io::{Seek, SeekFrom};

    #[test]
    fn durable_segment_reopens_in_sequence_and_rejects_corruption() {
        let path = std::env::temp_dir().join(format!("matcher-{}.wal", uuid::Uuid::new_v4()));
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
        }
        let _cleanup = Cleanup(path.clone());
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
    fn reader_waits_for_the_remainder_of_a_live_append() {
        let path = std::env::temp_dir().join(format!("matcher-{}.wal", uuid::Uuid::new_v4()));
        let mut file = File::create_new(&path).unwrap();
        let mut reader = {
            file.write_all(&header("BTC_USDT", 1, 1).unwrap()).unwrap();
            WalReader::open(&path, "BTC_USDT", 1, 1).unwrap()
        };
        // POSIX file remains accessible through our handles and is removed on close.
        std::fs::remove_file(path).unwrap();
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
        let path = std::env::temp_dir().join(format!("matcher-{}.wal", uuid::Uuid::new_v4()));
        let mut file = File::create_new(&path).unwrap();
        file.write_all(&header("BTC_USDT", 7, 1).unwrap()).unwrap();
        let mut reader = WalReader::open(&path, "BTC_USDT", 7, 1).unwrap();
        std::fs::remove_file(path).unwrap();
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
        let path = std::env::temp_dir().join(format!("matcher-{}.wal", uuid::Uuid::new_v4()));
        let mut log = InputWal::create(&path, "BTC_USDT", 1, 1, 4, 0).unwrap();
        let mut reader = WalReader::open(&path, "BTC_USDT", 1, 1).unwrap();
        std::fs::remove_file(path).unwrap();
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
    fn full_queue_and_sequence_gap_leave_input_unconsumed() {
        let (queue, mut reader) = RingBuffer::new(1);
        let mut wal = InputWal {
            queue: Some(queue), worker: None, next: 8,
            durable: Arc::new(AtomicU64::new(7)), stalled: Arc::new(AtomicBool::new(false)),
        };
        let msg = InboundMsg::NewOrder(lightning_transport::wire::sbe::NewOrderRequest {
            client_order_id: 31, participant_id: 7, price_ticks: 100, quantity_lots: 3,
            side: 1, time_in_force: 1, response_stream_id: 202, reduce_only: 1,
            _pad: [0; 9], symbol: *b"BTC_USDT\0\0\0\0\0\0\0\0",
        });
        assert!(wal.append(9, 200, &msg).is_err());
        wal.append(8, 200, &msg).unwrap();
        assert!(!wal.has_capacity().unwrap());
        assert_eq!(wal.append(9, 201, &msg).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        let frame = reader.pop().unwrap();
        let (seq, ts, InboundMsg::NewOrder(order)) = replica::decode(&frame.bytes[..frame.len as usize]).unwrap()
            else { panic!("expected new order") };
        assert_eq!((seq, ts, order.client_order_id, order.participant_id, order.price_ticks,
            order.quantity_lots, order.side, order.time_in_force, order.response_stream_id,
            order.reduce_only, order.symbol), (8,200,31,7,100,3,1,1,202,1,*b"BTC_USDT\0\0\0\0\0\0\0\0"));
        wal.append(9, 201, &msg).unwrap();
    }

    #[test]
    fn disk_failure_retains_unsynced_bytes_and_retries_same_offset() {
        let (mut queue, reader) = RingBuffer::new(2);
        for seq in 1u8..=2 {
            queue.push(Frame { len: 1, bytes: [seq; MAX_FRAME] }).ok().unwrap();
        }
        drop(queue);
        let stalled = AtomicBool::new(false);
        let durable = AtomicU64::new(0);
        let mut attempts = 0;
        let mut original = Vec::new();
        write_batches(reader, &durable, &stalled, |offset, bytes| {
            assert_eq!(offset, 40);
            assert_eq!(durable.load(Ordering::Acquire), 0);
            attempts += 1;
            if attempts == 1 {
                original = bytes.to_vec();
                Err(io::Error::other("injected disk failure"))
            } else {
                assert!(stalled.load(Ordering::Acquire));
                assert_eq!(bytes, original);
                Ok(())
            }
        }).unwrap();
        assert_eq!(attempts, 2);
        assert_eq!(durable.load(Ordering::Acquire), 2);
        assert!(!stalled.load(Ordering::Acquire));
    }

}

use super::{replica, InboundMsg};
use rtrb::{Consumer, Producer, RingBuffer};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::{Arc, atomic::{AtomicBool, AtomicU64, Ordering}};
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

impl Frame {
    pub(super) fn new(seq: u64, ts: u64, msg: &InboundMsg) -> Self {
        let len = replica::frame_len(msg);
        let mut frame = Self { len: len as u8, bytes: [0; MAX_FRAME] };
        replica::encode(&mut frame.bytes[..len], seq, ts, msg);
        frame
    }
    pub(super) fn body(&self) -> &[u8] { &self.bytes[..usize::from(self.len)] }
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

pub(super) struct InputWal {
    queue: Option<Producer<Frame>>,
    worker: Option<JoinHandle<io::Result<()>>>,
    durable: Arc<AtomicU64>,
    stalled: Arc<AtomicBool>,
    next: u64,
}

impl InputWal {
    pub(super) fn create(path: &Path, symbol: &str, history: u64, first: u64, capacity: usize, core_index: usize) -> io::Result<Self> {
        let identity = header(symbol, history, first)?;
        if capacity == 0 { return Err(invalid("empty WAL queue")); }
        let mut file = File::create_new(path)?;
        file.write_all(&identity)?;
        file.sync_all()?;
        File::open(path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")))?.sync_all()?;
        // Fault in the queue before taking customer orders. The allocator reserves
        // address space, but the first producer write otherwise faults each page.
        let (mut queue, mut reader) = RingBuffer::new(capacity);
        for _ in 0..capacity {
            queue.push(Frame { len: 0, bytes: [0; MAX_FRAME] }).ok().unwrap();
        }
        std::hint::black_box(&mut reader);
        for _ in 0..capacity { std::hint::black_box(reader.pop().unwrap()); }
        let durable = Arc::new(AtomicU64::new(first - 1));
        let progress = durable.clone();
        let stalled = Arc::new(AtomicBool::new(false));
        let disk_error = stalled.clone();
        let worker = thread::Builder::new().name("matcher-wal".into()).spawn(move || {
            crate::pin_current_thread_to_core("ENGINE_WAL_CORES", core_index, "WAL writer");
            use std::os::unix::fs::FileExt;
            let result = write_batches(reader, &progress, &disk_error, |offset, bytes| {
                file.write_all_at(bytes, offset)?;
                file.sync_data()
            });
            if let Err(error) = &result { tracing::error!("matcher WAL stopped: {error}"); }
            result
        })?;
        Ok(Self { queue: Some(queue), worker: Some(worker), durable, stalled, next: first })
    }

    pub(super) fn has_capacity(&self) -> io::Result<bool> {
        let queue = self.queue.as_ref().unwrap();
        if queue.is_abandoned() { return Err(io::Error::other("WAL writer stopped")); }
        Ok(!self.stalled.load(Ordering::Acquire) && !queue.is_full())
    }

    #[cfg(test)]
    pub(super) fn append(&mut self, seq: u64, ts: u64, msg: &InboundMsg) -> io::Result<()> {
        self.append_frame(seq, Frame::new(seq, ts, msg))
    }

    pub(super) fn append_frame(&mut self, seq: u64, frame: Frame) -> io::Result<()> {
        if seq != self.next { return Err(invalid("WAL input sequence is not contiguous")); }
        let next = seq.checked_add(1).ok_or_else(|| invalid("WAL sequence exhausted"))?;
        self.queue.as_mut().unwrap().push(frame)
            .map_err(|_| io::Error::new(io::ErrorKind::WouldBlock, "WAL queue is full"))?;
        self.next = next;
        Ok(())
    }

    pub(super) fn durable_through(&self) -> u64 { self.durable.load(Ordering::Acquire) }

    fn close(&mut self) -> io::Result<()> {
        self.queue.take();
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

fn write_batches(mut queue: Consumer<Frame>, durable: &AtomicU64, stalled: &AtomicBool,
    mut store: impl FnMut(u64, &[u8]) -> io::Result<()>) -> io::Result<()> {
    let mut bytes = Vec::with_capacity(MAX_BATCH_BYTES + MAX_FRAME + 5);
    let mut last = durable.load(Ordering::Relaxed);
    let mut offset = 40u64;
    let sync_interval = Duration::from_millis(10);
    let mut sync_time = Instant::now();
    loop {
        let closed = queue.is_abandoned();
        if closed {
            // rtrb observes the last producer drop through a relaxed Arc count.
            std::sync::atomic::fence(Ordering::Acquire);
        }
        while bytes.len() < MAX_BATCH_BYTES {
            let Ok(frame) = queue.pop() else { break };
            let body = &frame.bytes[..frame.len as usize];
            bytes.push(frame.len);
            bytes.extend_from_slice(body);
            bytes.extend_from_slice(&crc32c::crc32c(body).to_le_bytes());
            last += 1;
        }
        let drained = bytes.len() < MAX_BATCH_BYTES;
        if !bytes.is_empty() && (!drained || closed || sync_time.elapsed() >= sync_interval) {
            // Repeat at the same offset after partial writes or ambiguous sync failures.
            // Keep this batch and every queued record while the operator repairs the disk.
            while let Err(error) = store(offset, &bytes) {
                if !stalled.swap(true, Ordering::AcqRel) {
                    tracing::error!("matcher WAL stalled at byte {offset}: {error}");
                }
                thread::sleep(Duration::from_millis(100));
            }
            offset += bytes.len() as u64;
            bytes.clear();
            durable.store(last, Ordering::Release);
            stalled.store(false, Ordering::Release);
            sync_time = Instant::now();
        }
        if closed && drained { return Ok(()); }
        if drained { thread::sleep(Duration::from_micros(100)); }
    }
}

type Record = (u64, u64, InboundMsg);

pub(super) struct WalReader {
    input: BufReader<File>,
    offset: u64,
    last: u64,
}

impl WalReader {
    pub(super) fn open(path: &Path, symbol: &str, history: u64, first: u64) -> io::Result<Self> {
        let mut input = BufReader::new(File::open(path)?);
        let mut identity = [0; 40];
        input.read_exact(&mut identity)?;
        if identity != header(symbol, history, first)? { return Err(invalid("WAL segment identity mismatch")); }
        Ok(Self { input, offset: 40, last: first - 1 })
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

    pub(super) fn sync_through(&mut self, seq: u64) -> io::Result<()> {
        while self.last < seq {
            if self.next(true)?.is_none() { thread::sleep(Duration::from_millis(1)); }
        }
        self.input.get_ref().sync_data()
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
        let Some(&len) = self.input.fill_buf()?.first() else { return Ok(None) };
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
