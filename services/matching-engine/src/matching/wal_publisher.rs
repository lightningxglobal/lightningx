//! Copies the primary's WAL to Redpanda so a secondary on another machine can follow it.
//!
//! One thread per symbol tails the durable part of the WAL files and sends each
//! batch of records as one Redpanda record. It runs only in primary mode and must
//! never affect matching: any failure here only stops replication and is reported
//! in the status counters. Redpanda's own last record tells it where to resume,
//! so a restart or a new primary continues without a gap or a rewind.

use super::wal::{Frame, WalReader};
use anyhow::{Context, Result, ensure};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

const MAGIC: [u8; 4] = *b"WLB1";
const HEADER_LEN: usize = 24;
const BATCH_BYTES: usize = 256 * 1024;
const MAX_BACKLOG_BYTES: u64 = 64 << 20;
const KIND_WAL_BATCH: u8 = 1;

/// Batch layout: magic, epoch, first sequence, record count, then the WAL records
/// byte for byte (length, body, CRC32C each).
pub(super) fn encode_header(epoch: u64, first: u64, count: u32, out: &mut Vec<u8>) {
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&epoch.to_le_bytes());
    out.extend_from_slice(&first.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
}

/// (epoch, first sequence, record count) of a batch.
pub(super) fn decode_header(value: &[u8]) -> Option<(u64, u64, u32)> {
    if value.len() < HEADER_LEN || value[..4] != MAGIC { return None; }
    Some((u64::from_le_bytes(value[4..12].try_into().ok()?), u64::from_le_bytes(value[12..20].try_into().ok()?),
        u32::from_le_bytes(value[20..24].try_into().ok()?)))
}

pub(super) trait Sink {
    /// Epoch and last sequence already accepted by the broker; `None` for an empty topic.
    fn last_sent(&mut self) -> Result<Option<(u64, u64)>>;
    fn send(&mut self, batch: Vec<u8>) -> Result<()>;
    /// Records the broker refused for good; any increase means a possible hole.
    fn skipped(&self) -> u64;
    fn backlog_bytes(&self) -> u64;
    /// Wait for everything sent to be delivered; true when nothing is left outstanding.
    fn finish(&mut self) -> bool { true }
}

pub(super) struct Pump {
    base: PathBuf,
    symbol: String,
    history: u64,
    epoch: u64,
    reader: Option<WalReader>,
    sent: u64,
    skipped_seen: u64,
}

impl Pump {
    pub(super) fn new(base: PathBuf, symbol: String, history: u64, epoch: u64) -> Self {
        Self { base, symbol, history, epoch, reader: None, sent: 0, skipped_seen: 0 }
    }

    pub(super) fn sent(&self) -> u64 { self.sent }

    /// Durable records not yet sent (0 when caught up or not started).
    pub(super) fn behind(&self) -> u64 {
        self.reader.as_ref().and_then(|r| r.durable().ok()).map_or(0, |d| d.saturating_sub(self.sent))
    }

    /// Find where the broker stopped and line the file reader up behind it.
    pub(super) fn start(&mut self, sink: &mut impl Sink) -> Result<()> {
        let last = sink.last_sent()?;
        if let Some((epoch, _)) = last {
            ensure!(epoch <= self.epoch, "topic already holds epoch {epoch}; this writer is at {}", self.epoch);
        }
        let after = last.map_or(0, |(_, seq)| seq);
        let mut reader = WalReader::open_from(&self.base, &self.symbol, self.history, after)
            .with_context(|| format!("WAL cannot resume after sequence {after}"))?;
        reader.advance_to(after).context("WAL is shorter than what Redpanda already holds")?;
        self.reader = Some(reader);
        self.sent = after;
        self.skipped_seen = sink.skipped();
        Ok(())
    }

    /// Send at most one batch of durable records. Returns whether anything was sent.
    pub(super) fn step(&mut self, sink: &mut impl Sink) -> Result<bool> {
        ensure!(sink.skipped() == self.skipped_seen, "broker refused records; restarting from its last record");
        if sink.backlog_bytes() > MAX_BACKLOG_BYTES { return Ok(false); }
        let reader = self.reader.as_mut().context("publisher not started")?;
        let mut body = Vec::with_capacity(BATCH_BYTES + HEADER_LEN + 128);
        encode_header(self.epoch, self.sent + 1, 0, &mut body);
        let mut count = 0u32;
        while body.len() < BATCH_BYTES {
            if reader.last() >= reader.durable()? {
                if reader.try_next_segment()? { continue; }
                break;
            }
            let Some((seq, ts, msg)) = reader.next(true)? else { break };
            Frame::new(seq, ts, &msg).append_record(&mut body);
            count += 1;
        }
        if count == 0 { return Ok(false); }
        body[20..24].copy_from_slice(&count.to_le_bytes());
        sink.send(body)?;
        self.sent += u64::from(count);
        Ok(true)
    }
}

fn published_path(base: &std::path::Path) -> PathBuf { base.with_added_extension("published") }

/// Remember how far the broker is known to hold the log, so segment trimming in
/// another process never removes what has not been sent. Written only when no
/// delivery is outstanding.
fn record_published(base: &std::path::Path, seq: u64) -> std::io::Result<()> {
    let tmp = base.with_added_extension("published.tmp");
    std::fs::write(&tmp, seq.to_le_bytes())?;
    std::fs::rename(tmp, published_path(base))
}

/// Lowest sequence that may still be needed because of replication: the snapshot
/// bound unless replication is on, then also what Redpanda is known to hold
/// (nothing may be trimmed until a first value exists).
pub(super) fn trim_bound(base: &std::path::Path, snapshot_covered: u64) -> u64 {
    if std::env::var_os("MATCHER_REDPANDA_BROKERS").is_none() { return snapshot_covered; }
    match std::fs::read(published_path(base)) {
        Ok(bytes) if bytes.len() == 8 => snapshot_covered.min(u64::from_le_bytes(bytes.try_into().unwrap())),
        _ => 0,
    }
}

#[derive(Default)]
pub(super) struct Status {
    pub sent: AtomicU64,
    pub restarts: AtomicU64,
    pub backlog_bytes: AtomicU64,
    pub stale_epoch: AtomicBool,
    pub running: AtomicBool,
}

pub(super) struct Config {
    pub brokers: Vec<String>,
    pub topic: String,
    pub base: PathBuf,
    pub symbol: String,
    pub history: u64,
    pub epoch: u64,
}

pub(super) struct RedpandaSink {
    brokers: Vec<String>,
    topic: String,
    publisher: Option<redpandalink::Publisher>,
}

impl RedpandaSink {
    pub(super) fn new(brokers: Vec<String>, topic: String) -> Result<Self> {
        let publisher = redpandalink::Publisher::new(redpandalink::PublisherConfig {
            brokers: brokers.clone(),
            streams: [(1, redpandalink::Target { topic: topic.clone(), partition: 0 })].into(),
            delivery_timeout: Duration::from_secs(10),
            warn_watermark: 32 << 20,
        })?;
        Ok(Self { brokers, topic, publisher: Some(publisher) })
    }
}

/// (epoch, last sequence) of the newest batch in the topic, or `None` when it is empty.
pub(super) fn topic_end(brokers: &[String], topic: &str) -> Result<Option<(u64, u64)>> {
    let Some(message) = redpandalink::last_record(brokers, topic, 0, Duration::from_secs(5))? else { return Ok(None) };
    let (epoch, first, count) = decode_header(&message.value).context("last Redpanda record is not a WAL batch")?;
    Ok(Some((epoch, first + u64::from(count) - 1)))
}

impl Sink for RedpandaSink {
    fn last_sent(&mut self) -> Result<Option<(u64, u64)>> {
        topic_end(&self.brokers, &self.topic)
    }
    fn send(&mut self, batch: Vec<u8>) -> Result<()> {
        Ok(self.publisher.as_mut().context("publisher closed")?.append_owned(1, KIND_WAL_BATCH, batch)?)
    }
    fn skipped(&self) -> u64 { self.publisher.as_ref().map_or(0, |p| p.stats().skipped) }
    fn backlog_bytes(&self) -> u64 { self.publisher.as_ref().map_or(0, |p| p.stats().backlog_bytes) }
    fn finish(&mut self) -> bool {
        let Some(publisher) = self.publisher.take() else { return true };
        match publisher.close(Duration::from_secs(5)) {
            Ok(left) => left.records == 0,
            Err(error) => { tracing::warn!("closing WAL publisher: {error}"); false }
        }
    }
}

impl Drop for RedpandaSink {
    fn drop(&mut self) {
        if let Some(publisher) = self.publisher.take() {
            if let Err(error) = publisher.close(Duration::from_secs(5)) { tracing::warn!("closing WAL publisher: {error}"); }
        }
    }
}

pub(super) struct Handle {
    stop: Arc<AtomicBool>,
    pub status: Arc<Status>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Handle {
    /// Ask the thread to stop without waiting; a demoted primary must not be slowed by Redpanda.
    pub(super) fn stop(&self) { self.stop.store(true, Ordering::Release); }

    /// Stop and wait for the final drain, bounded by the publisher's own close timeout.
    pub(super) fn shutdown(mut self) {
        self.stop();
        if let Some(thread) = self.thread.take() { let _ = thread.join(); }
    }
}

pub(super) fn spawn(config: Config) -> std::io::Result<Handle> {
    let stop = Arc::new(AtomicBool::new(false));
    let status = Arc::new(Status::default());
    let (flag, state) = (stop.clone(), status.clone());
    let thread = std::thread::Builder::new().name(format!("wal-pub-{}", config.symbol)).spawn(move || {
        let _ = crate::restore_process_affinity();
        state.running.store(true, Ordering::Release);
        run(&config, &flag, &state);
        state.running.store(false, Ordering::Release);
    })?;
    Ok(Handle { stop, status, thread: Some(thread) })
}

/// Brokers from `MATCHER_REDPANDA_BROKERS` (comma separated); `None` leaves replication off.
pub(super) fn brokers_from_env() -> Option<Vec<String>> {
    let brokers: Vec<String> = std::env::var("MATCHER_REDPANDA_BROKERS").ok()?
        .split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect();
    (!brokers.is_empty()).then_some(brokers)
}

/// `<MATCHER_REDPANDA_WAL_TOPIC_PREFIX or "matcher-wal">-<history>-<symbol>`; it must already exist.
pub(super) fn topic(history: u64, symbol: &str) -> String {
    let prefix = std::env::var("MATCHER_REDPANDA_WAL_TOPIC_PREFIX").unwrap_or_else(|_| "matcher-wal".into());
    format!("{prefix}-{history}-{symbol}")
}

/// Start replication when `MATCHER_REDPANDA_BROKERS` is set.
pub(super) fn from_env(base: PathBuf, symbol: &str, history: u64, epoch: u64) -> Option<Handle> {
    let brokers = brokers_from_env()?;
    let config = Config { brokers, topic: topic(history, symbol), base, symbol: symbol.to_owned(), history, epoch };
    match spawn(config) {
        Ok(handle) => Some(handle),
        Err(error) => { tracing::error!("[{symbol}] cannot start WAL publisher: {error}"); None }
    }
}

impl Handle {
    pub(super) fn report(&self) -> serde_json::Value {
        let s = &self.status;
        serde_json::json!({"running": s.running.load(Ordering::Relaxed), "sent": s.sent.load(Ordering::Relaxed),
            "restarts": s.restarts.load(Ordering::Relaxed), "backlog_bytes": s.backlog_bytes.load(Ordering::Relaxed),
            "stale_epoch": s.stale_epoch.load(Ordering::Relaxed)})
    }
}

fn run(config: &Config, stop: &AtomicBool, status: &Status) {
    while !stop.load(Ordering::Acquire) {
        let mut pump = Pump::new(config.base.clone(), config.symbol.clone(), config.history, config.epoch);
        let result = RedpandaSink::new(config.brokers.clone(), config.topic.clone()).and_then(|mut sink| {
            pump.start(&mut sink)?;
            let mut acked = 0;
            let (mut stalled_since, mut last_warned): (Option<std::time::Instant>, Option<std::time::Instant>) = (None, None);
            while !stop.load(Ordering::Acquire) {
                let progressed = pump.step(&mut sink)?;
                status.sent.store(pump.sent(), Ordering::Relaxed);
                status.backlog_bytes.store(sink.backlog_bytes(), Ordering::Relaxed);
                if sink.backlog_bytes() == 0 && pump.sent() > acked {
                    if record_published(&config.base, pump.sent()).is_ok() { acked = pump.sent(); }
                }
                if progressed { stalled_since = None; } else {
                    // Durable records are waiting but nothing goes out: say so, once every few seconds.
                    let behind = pump.behind();
                    if behind == 0 { stalled_since = None; } else {
                        let since = *stalled_since.get_or_insert_with(std::time::Instant::now);
                        if since.elapsed() >= Duration::from_secs(2) && last_warned.is_none_or(|t| t.elapsed() >= Duration::from_secs(5)) {
                            tracing::warn!("[{}] WAL publisher is stalled for {:?}: {behind} durable records unsent after sequence {}, {} bytes awaiting the broker",
                                config.symbol, since.elapsed(), pump.sent(), sink.backlog_bytes());
                            last_warned = Some(std::time::Instant::now());
                        }
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            // The engine stops this thread after its WAL is fully durable: send what is left first.
            while pump.step(&mut sink)? {}
            status.sent.store(pump.sent(), Ordering::Relaxed);
            let behind = pump.behind();
            let backlog = sink.backlog_bytes();
            // Everything handed over is delivered or reported: write the final position so it is not left at the
            // last quiet moment, which under steady load can be far behind what the broker holds.
            let delivered = sink.finish();
            if delivered && pump.sent() > acked && record_published(&config.base, pump.sent()).is_ok() { acked = pump.sent(); }
            tracing::info!("[{}] WAL publisher stopped: sent through {}, {behind} durable records unsent, {backlog} bytes were awaiting the broker, delivered={delivered}, recorded through {acked}",
                config.symbol, pump.sent());
            Ok(())
        });
        if let Err(error) = result {
            if error.to_string().contains("topic already holds epoch") {
                tracing::error!("[{}] WAL publisher stopped for good: {error:#}", config.symbol);
                status.stale_epoch.store(true, Ordering::Release);
                return;
            }
            status.restarts.fetch_add(1, Ordering::Relaxed);
            tracing::error!("[{}] WAL publisher restarting: {error:#}", config.symbol);
            for _ in 0..20 {
                if stop.load(Ordering::Acquire) { return; }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::wal::{InputWal, TestWal};
    use super::super::InboundMsg;
    use lightning_transport::wire::sbe::CancelOrderRequest;

    #[derive(Default)]
    struct Fake { batches: Vec<Vec<u8>>, epoch: u64, skipped: u64, backlog: u64 }

    impl Sink for Fake {
        fn last_sent(&mut self) -> Result<Option<(u64, u64)>> {
            Ok(self.batches.last().map(|b| { let (_, first, count) = decode_header(b).unwrap(); (self.epoch, first + u64::from(count) - 1) }))
        }
        fn send(&mut self, batch: Vec<u8>) -> Result<()> { self.batches.push(batch); Ok(()) }
        fn skipped(&self) -> u64 { self.skipped }
        fn backlog_bytes(&self) -> u64 { self.backlog }
    }

    fn cancel(seq: u64) -> InboundMsg {
        InboundMsg::CancelOrder(CancelOrderRequest { order_id: seq, participant_id: 1, response_stream_id: 2, _pad: [0; 4] })
    }

    fn wal(count: u64, segment: u64) -> TestWal {
        let fixture = TestWal::new();
        let mut log = InputWal::create(&fixture.0, "BTC_USDT", 7, 1, 16, 0).unwrap().with_segment_bytes(segment);
        for seq in 1..=count {
            // A full ring refuses the append (the engine answers "busy"); a fixture waits for the writer instead.
            while log.append(seq, 1000 + seq, &cancel(seq)).is_err() { std::thread::sleep(Duration::from_millis(1)); }
        }
        log.finish().unwrap();
        fixture
    }

    fn pump(fixture: &TestWal, epoch: u64) -> Pump { Pump::new(fixture.0.clone(), "BTC_USDT".into(), 7, epoch) }

    fn sequences(batches: &[Vec<u8>]) -> Vec<u64> {
        let mut seen = Vec::new();
        for batch in batches {
            let (_, first, count) = decode_header(batch).unwrap();
            seen.extend(first..first + u64::from(count));
        }
        seen
    }

    #[test]
    fn durable_records_are_sent_once_across_segments_with_the_epoch() {
        let fixture = wal(12, 5 * 53);
        let mut sink = Fake::default();
        let mut pump = pump(&fixture, 3);
        pump.start(&mut sink).unwrap();
        while pump.step(&mut sink).unwrap() {}
        assert_eq!(sequences(&sink.batches), (1..=12).collect::<Vec<_>>());
        assert_eq!(decode_header(&sink.batches[0]).unwrap().0, 3);
        assert!(!pump.step(&mut sink).unwrap());
    }

    #[test]
    fn a_restarted_publisher_continues_after_the_brokers_last_record() {
        let fixture = wal(12, 5 * 53);
        let mut sink = Fake::default();
        let mut first = pump(&fixture, 3);
        first.start(&mut sink).unwrap();
        first.step(&mut sink).unwrap();
        sink.epoch = 3;
        let kept = sink.batches.len();
        let mut second = pump(&fixture, 4);
        second.start(&mut sink).unwrap();
        while second.step(&mut sink).unwrap() {}
        assert!(sink.batches.len() >= kept);
        assert_eq!(sequences(&sink.batches), (1..=12).collect::<Vec<_>>());
    }

    #[test]
    fn a_higher_epoch_in_the_topic_stops_a_stale_writer() {
        let fixture = wal(3, u64::MAX);
        let mut sink = Fake { epoch: 9, ..Default::default() };
        let mut other = pump(&fixture, 9);
        other.start(&mut sink).unwrap();
        other.step(&mut sink).unwrap();
        let mut stale = pump(&fixture, 8);
        assert!(stale.start(&mut sink).unwrap_err().to_string().contains("topic already holds epoch"));
    }

    #[test]
    fn a_refused_record_forces_a_restart_and_backlog_pauses_reading() {
        let fixture = wal(3, u64::MAX);
        let mut sink = Fake::default();
        let mut pump = pump(&fixture, 1);
        pump.start(&mut sink).unwrap();
        sink.backlog = MAX_BACKLOG_BYTES + 1;
        assert!(!pump.step(&mut sink).unwrap());
        sink.backlog = 0;
        sink.skipped = 1;
        assert!(pump.step(&mut sink).is_err());
    }

    #[test]
    fn trimming_waits_for_what_replication_has_confirmed() {
        let base = std::env::temp_dir().join(format!("pub-bound-{}.wal", uuid::Uuid::new_v4()));
        assert_eq!(trim_bound(&base, 50), 50); // replication off
        unsafe { std::env::set_var("MATCHER_REDPANDA_BROKERS", "x:1"); }
        assert_eq!(trim_bound(&base, 50), 0); // nothing confirmed yet
        record_published(&base, 30).unwrap();
        assert_eq!(trim_bound(&base, 50), 30);
        assert_eq!(trim_bound(&base, 10), 10);
        unsafe { std::env::remove_var("MATCHER_REDPANDA_BROKERS"); }
        let _ = std::fs::remove_file(published_path(&base));
    }

    #[test]
    fn records_beyond_the_durable_position_are_not_sent() {
        let fixture = wal(5, u64::MAX);
        let position = wal_position_path(&fixture.0);
        let mut bytes = std::fs::read(&position).unwrap();
        bytes[40..48].copy_from_slice(&3u64.to_le_bytes());
        bytes[48..56].copy_from_slice(&(!3u64).to_le_bytes());
        std::fs::write(&position, bytes).unwrap();
        let mut sink = Fake::default();
        let mut pump = pump(&fixture, 1);
        pump.start(&mut sink).unwrap();
        while pump.step(&mut sink).unwrap() {}
        assert_eq!(sequences(&sink.batches), vec![1, 2, 3]);
    }

    fn wal_position_path(wal: &std::path::Path) -> PathBuf { wal.with_added_extension("position") }
    /// Needs a one-node Redpanda in container `wal-pub-test-rp` listening on 127.0.0.1:49092.
    #[test]
    #[ignore = "requires the wal-pub-test-rp Redpanda container"]
    fn redpanda_receives_each_record_once_and_a_stale_epoch_stops() {
        let topic = format!("wal-test-{}", uuid::Uuid::new_v4());
        let created = std::process::Command::new("docker").args(["exec", "wal-pub-test-rp", "rpk", "topic", "create", &topic,
            "-p", "1", "-X", "brokers=127.0.0.1:49092"]).status().unwrap();
        assert!(created.success());
        let fixture = wal(12, 5 * 53);
        let config = |epoch| Config { brokers: vec!["127.0.0.1:49092".into()], topic: topic.clone(), base: fixture.0.clone(),
            symbol: "BTC_USDT".into(), history: 7, epoch };
        let wait = |ready: &dyn Fn() -> bool| {
            let end = std::time::Instant::now() + Duration::from_secs(30);
            while !ready() { assert!(std::time::Instant::now() < end, "timed out"); std::thread::sleep(Duration::from_millis(50)); }
        };
        let first = spawn(config(3)).unwrap();
        wait(&|| first.status.sent.load(Ordering::Relaxed) == 12);
        first.shutdown();
        let brokers = vec!["127.0.0.1:49092".to_string()];
        let last = redpandalink::last_record(&brokers, &topic, 0, Duration::from_secs(10)).unwrap().unwrap();
        let (epoch, first_seq, count) = decode_header(&last.value).unwrap();
        assert_eq!((epoch, first_seq + u64::from(count) - 1), (3, 12));
        // A restart resumes after the broker's last record and sends nothing twice.
        let again = spawn(config(4)).unwrap();
        wait(&|| again.status.sent.load(Ordering::Relaxed) == 12);
        again.shutdown();
        let end = redpandalink::last_record(&brokers, &topic, 0, Duration::from_secs(10)).unwrap().unwrap();
        assert_eq!(end.offset, last.offset);
        // An older writer finds a newer epoch and stops for good.
        let stale = spawn(config(2)).unwrap();
        wait(&|| stale.status.stale_epoch.load(Ordering::Relaxed));
        stale.shutdown();
    }
    #[test]
    #[ignore = "requires the wal-pub-test-rp Redpanda container"]
    fn a_secondary_feed_reads_what_the_publisher_sent_and_resumes_from_a_saved_offset() {
        use super::super::secondary_feed::RedpandaFeed;
        let topic = format!("wal-test-{}", uuid::Uuid::new_v4());
        assert!(std::process::Command::new("docker").args(["exec", "wal-pub-test-rp", "rpk", "topic", "create", &topic,
            "-p", "1", "-X", "brokers=127.0.0.1:49092"]).status().unwrap().success());
        let fixture = wal(40, 12 * 53);
        let publisher = spawn(Config { brokers: vec!["127.0.0.1:49092".into()], topic: topic.clone(), base: fixture.0.clone(),
            symbol: "BTC_USDT".into(), history: 7, epoch: 1 }).unwrap();
        let end = std::time::Instant::now() + Duration::from_secs(30);
        while publisher.status.sent.load(Ordering::Relaxed) < 40 { assert!(std::time::Instant::now() < end); std::thread::sleep(Duration::from_millis(50)); }
        publisher.shutdown();
        let read = |offset: i64, until: u64| {
            let mut feed = RedpandaFeed::open(vec!["127.0.0.1:49092".into()], topic.clone(), "g".into(), offset).unwrap();
            let (mut seen, end) = (Vec::new(), std::time::Instant::now() + Duration::from_secs(30));
            while seen.last().copied().unwrap_or(0) < until {
                assert!(std::time::Instant::now() < end, "timed out");
                match feed.next().unwrap() { Some(r) => seen.push(r.0), None => std::thread::sleep(Duration::from_millis(5)) }
            }
            (seen, feed)
        };
        let (all, feed) = read(0, 40);
        assert_eq!(all, (1..=40).collect::<Vec<_>>());
        let resume = feed.offset_for(25).expect("batch holding 25 is remembered");
        let (rest, _) = read(resume, 40);
        assert_eq!(rest.last(), Some(&40));
        assert!(rest.contains(&25) || rest[0] <= 26, "resumes at or before the next record");
        assert!(rest.windows(2).all(|w| w[1] == w[0] + 1));
    }
}
