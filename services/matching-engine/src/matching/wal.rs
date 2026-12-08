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
        let mut wal = InputWal::create(&path, "BTC_USDT", 33, 18, 16).unwrap();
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

struct Frame {
    len: u8,
    bytes: [u8; MAX_FRAME],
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
    pub(super) fn create(path: &Path, symbol: &str, history: u64, first: u64, capacity: usize) -> io::Result<Self> {
        let identity = header(symbol, history, first)?;
        if capacity == 0 { return Err(invalid("empty WAL queue")); }
        let mut file = File::create_new(path)?;
        file.write_all(&identity)?;
        file.sync_all()?;
        File::open(path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")))?.sync_all()?;
        let (queue, reader) = RingBuffer::new(capacity);
        let durable = Arc::new(AtomicU64::new(first - 1));
        let progress = durable.clone();
        let stalled = Arc::new(AtomicBool::new(false));
        let disk_error = stalled.clone();
        let worker = thread::Builder::new().name("matcher-wal".into()).spawn(move || {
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

    pub(super) fn append(&mut self, seq: u64, ts: u64, msg: &InboundMsg) -> io::Result<()> {
        if seq != self.next { return Err(invalid("WAL input sequence is not contiguous")); }
        let next = seq.checked_add(1).ok_or_else(|| invalid("WAL sequence exhausted"))?;
        let len = replica::frame_len(msg);
        let mut frame = Frame { len: len as u8, bytes: [0; MAX_FRAME] };
        replica::encode(&mut frame.bytes[..len], seq, ts, msg);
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

pub(crate) fn replay(path: &Path, symbol: &str, history: u64, first: u64,
    mut apply: impl FnMut(u64, u64, InboundMsg) -> io::Result<()>) -> io::Result<u64> {
    let expected = header(symbol, history, first)?;
    let mut input = BufReader::new(File::open(path)?);
    let mut identity = [0; 40];
    input.read_exact(&mut identity)?;
    if identity != expected { return Err(invalid("WAL segment identity mismatch")); }
    let mut last = first - 1;
    let mut frame = [0; MAX_FRAME];
    while let Some(&len) = input.fill_buf()?.first() {
        input.consume(1);
        let body = frame.get_mut(..len as usize).ok_or_else(|| invalid("invalid WAL frame size"))?;
        input.read_exact(body)?;
        let mut crc = [0; 4];
        input.read_exact(&mut crc)?;
        if crc32c::crc32c(body) != u32::from_le_bytes(crc) { return Err(invalid("invalid WAL checksum")); }
        let (seq, ts, msg) = replica::decode(body).ok_or_else(|| invalid("invalid WAL command"))?;
        if !replica::is_next(last, seq) { return Err(invalid("noncontiguous WAL sequence")); }
        apply(seq, ts, msg)?;
        last = seq;
    }
    Ok(last)
}
