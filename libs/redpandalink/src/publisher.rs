use crate::{Error, log_error, wire};
use crossbeam_queue::SegQueue;
use rdkafka::ClientConfig;
use rdkafka::client::ClientContext;
use rdkafka::error::{KafkaError, RDKafkaErrorCode};
use rdkafka::message::{Header, OwnedHeaders};
use rdkafka::producer::{BaseProducer, BaseRecord, DeliveryResult, ProducerContext};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Broker destination for a logical stream. Its mapping is frozen at construction.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Target {
    pub topic: String,
    pub partition: i32,
}

#[derive(Debug, Clone)]
pub struct PublisherConfig {
    pub brokers: Vec<String>,
    pub streams: BTreeMap<u16, Target>,
    pub delivery_timeout: Duration,
    /// A zero watermark disables backlog warnings.
    pub warn_watermark: u64,
}

#[derive(Debug, Default, Copy, Clone, Eq, PartialEq)]
pub struct PublisherStats {
    pub appended: u64,
    pub delivered: u64,
    pub skipped: u64,
    pub backlog_records: u64,
    pub backlog_bytes: u64,
    pub backlog_warnings: u64,
}

#[derive(Debug, Default, Copy, Clone, Eq, PartialEq)]
pub struct Remaining {
    pub records: u64,
    pub bytes: u64,
}

#[derive(Default)]
struct Counters {
    appended: AtomicU64,
    delivered: AtomicU64,
    skipped: AtomicU64,
    backlog_records: AtomicU64,
    backlog_bytes: AtomicU64,
    backlog_warnings: AtomicU64,
}

impl Counters {
    fn remaining(&self) -> Remaining {
        Remaining {
            records: self.backlog_records.load(Relaxed),
            bytes: self.backlog_bytes.load(Relaxed),
        }
    }

    fn finish(&self, bytes: usize, delivered: bool) {
        let count = if delivered {
            &self.delivered
        } else {
            &self.skipped
        };
        count.fetch_add(1, Relaxed);
        self.backlog_bytes.fetch_sub(bytes as u64, Relaxed);
        self.backlog_records.fetch_sub(1, Relaxed);
    }
}

struct Pending {
    stream: u16,
    kind: u8,
    value: Vec<u8>,
}

struct Receipt {
    stream: u16,
    kind: u8,
    bytes: usize,
    partition: i32,
    topic: Arc<str>,
}

struct DeliveryContext(Arc<Counters>);

impl ClientContext for DeliveryContext {}

impl ProducerContext for DeliveryContext {
    type DeliveryOpaque = Box<Receipt>;

    fn delivery(&self, result: &DeliveryResult<'_>, receipt: Self::DeliveryOpaque) {
        if matches!(
            result,
            Err((
                KafkaError::MessageProduction(
                    RDKafkaErrorCode::PurgeQueue | RDKafkaErrorCode::PurgeInflight
                ),
                _
            ))
        ) {
            return;
        }
        if let Err((error, _)) = result {
            report_skip(&receipt, error);
        }
        self.0.finish(receipt.bytes, result.is_ok());
    }
}

fn report_skip(receipt: &Receipt, error: &KafkaError) {
    log_error(format_args!(
        "redpandalink.publish_skipped topic={} partition={} stream={} kind={} error={error}",
        receipt.topic, receipt.partition, receipt.stream, receipt.kind
    ));
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum DeliveryOutcome {
    Retain,
    Skip,
}

/// Classifies an immediate enqueue failure. Final callbacks always skip on error.
pub(crate) fn classify_delivery(error: &KafkaError) -> DeliveryOutcome {
    match error {
        KafkaError::MessageProduction(RDKafkaErrorCode::QueueFull) => DeliveryOutcome::Retain,
        _ => DeliveryOutcome::Skip,
    }
}

/// Single-writer publisher. Append only touches the in-memory queue.
pub struct Publisher {
    streams: Arc<BTreeMap<u16, (Arc<str>, i32)>>,
    pending: Arc<SegQueue<Pending>>,
    stats: Arc<Counters>,
    close: mpsc::Sender<Instant>,
    worker: Option<JoinHandle<Remaining>>,
}

impl Publisher {
    pub fn new(config: PublisherConfig) -> Result<Self, Error> {
        if config.brokers.is_empty()
            || config.brokers.iter().any(|host| host.trim().is_empty())
            || config.streams.is_empty()
            || config.delivery_timeout.is_zero()
            || config.delivery_timeout.as_millis() > i32::MAX as u128
        {
            return Err(Error::Config(
                "brokers, targets, and a positive delivery timeout are required",
            ));
        }
        if config
            .streams
            .values()
            .any(|t| t.topic.trim().is_empty() || t.partition < 0)
        {
            return Err(Error::Config(
                "every stream needs a topic and a nonnegative partition",
            ));
        }
        let streams = Arc::new(
            config
                .streams
                .into_iter()
                .map(|(id, target)| (id, (Arc::<str>::from(target.topic), target.partition)))
                .collect(),
        );
        let stats = Arc::new(Counters::default());
        let producer: BaseProducer<DeliveryContext> = ClientConfig::new()
            .set("bootstrap.servers", config.brokers.join(","))
            .set("enable.idempotence", "true")
            .set("acks", "all")
            .set("allow.auto.create.topics", "false")
            // Send at once: each record is already a whole batch of WAL records, and latency matters more than request count.
            .set("linger.ms", "0")
            .set(
                "message.timeout.ms",
                config.delivery_timeout.as_millis().max(1).to_string(),
            )
            .create_with_context(DeliveryContext(stats.clone()))?;
        let pending = Arc::new(SegQueue::new());
        let (close, close_rx) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("redpandalink-pub".into())
            .spawn({
                let streams = Arc::clone(&streams);
                let pending = Arc::clone(&pending);
                let stats = Arc::clone(&stats);
                move || {
                    run(
                        producer,
                        &streams,
                        &pending,
                        &stats,
                        config.warn_watermark,
                        close_rx,
                    )
                }
            })?;
        Ok(Self {
            streams,
            pending,
            stats,
            close,
            worker: Some(worker),
        })
    }

    pub fn append(&mut self, stream: u16, kind: u8, value: &[u8]) -> Result<(), Error> {
        self.append_owned(stream, kind, value.to_vec())
    }

    /// Moves the caller's encoded bytes into the growable in-memory queue.
    pub fn append_owned(&mut self, stream: u16, kind: u8, value: Vec<u8>) -> Result<(), Error> {
        if !self.streams.contains_key(&stream) {
            return Err(Error::UnknownStream(stream));
        }
        self.stats
            .backlog_bytes
            .fetch_add(value.len() as u64, Relaxed);
        self.stats.backlog_records.fetch_add(1, Relaxed);
        self.stats.appended.fetch_add(1, Relaxed);
        self.pending.push(Pending {
            stream,
            kind,
            value,
        });
        Ok(())
    }

    pub fn stats(&self) -> PublisherStats {
        PublisherStats {
            appended: self.stats.appended.load(Relaxed),
            delivered: self.stats.delivered.load(Relaxed),
            skipped: self.stats.skipped.load(Relaxed),
            backlog_records: self.stats.backlog_records.load(Relaxed),
            backlog_bytes: self.stats.backlog_bytes.load(Relaxed),
            backlog_warnings: self.stats.backlog_warnings.load(Relaxed),
        }
    }

    /// Waits up to `timeout` for terminal delivery results. Pending records are reported.
    pub fn close(mut self, timeout: Duration) -> Result<Remaining, Error> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(Error::Config("shutdown timeout is too large"))?;
        self.close
            .send(deadline)
            .map_err(|_| Error::WorkerStopped)?;
        let remaining = self
            .worker
            .take()
            .unwrap()
            .join()
            .map_err(|_| Error::WorkerPanicked)?;
        if remaining.records != 0 {
            log_error(format_args!(
                "redpandalink.close_backlog records={} bytes={}",
                remaining.records, remaining.bytes
            ));
        }
        Ok(remaining)
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = self.close.send(Instant::now());
            let remaining = worker.join().unwrap_or_else(|_| self.stats.remaining());
            if remaining.records != 0 {
                log_error(format_args!(
                    "redpandalink.close_backlog records={} bytes={}",
                    remaining.records, remaining.bytes
                ));
            }
        }
    }
}

fn run(
    producer: BaseProducer<DeliveryContext>,
    streams: &BTreeMap<u16, (Arc<str>, i32)>,
    pending: &SegQueue<Pending>,
    stats: &Counters,
    warn_watermark: u64,
    close: mpsc::Receiver<Instant>,
) -> Remaining {
    let mut deadline = None;
    let mut held = None;
    let mut above_watermark = false;
    loop {
        if let Ok(next) = close.try_recv() {
            deadline = Some(next);
        }
        producer.poll(Duration::ZERO);
        if deadline.is_some_and(|limit| {
            stats.backlog_records.load(Relaxed) == 0 || Instant::now() >= limit
        }) {
            return stats.remaining();
        }

        let depth = stats.backlog_bytes.load(Relaxed);
        let above = warn_watermark != 0 && depth >= warn_watermark;
        if above && !above_watermark {
            stats.backlog_warnings.fetch_add(1, Relaxed);
            log_error(format_args!(
                "redpandalink.backlog_warn bytes={depth} watermark={warn_watermark}"
            ));
        }
        above_watermark = above;

        let mut sent = 0;
        for _ in 0..512 {
            let Some(entry) = held.take().or_else(|| pending.pop()) else {
                break;
            };
            let (topic, partition) = &streams[&entry.stream];
            let frame = wire::encode(entry.stream, entry.kind, &entry.value);
            let receipt = Box::new(Receipt {
                stream: entry.stream,
                kind: entry.kind,
                bytes: entry.value.len(),
                partition: *partition,
                topic: topic.clone(),
            });
            let record = BaseRecord::with_opaque_to(topic, receipt)
                .partition(*partition)
                .key(&frame.key)
                .payload(&entry.value)
                .headers(
                    OwnedHeaders::new()
                        .insert(Header {
                            key: wire::KIND,
                            value: Some(&frame.kind),
                        })
                        .insert(Header {
                            key: wire::CRC,
                            value: Some(&frame.crc),
                        }),
                );
            match producer.send(record) {
                Ok(()) => sent += 1,
                Err((error, _)) if classify_delivery(&error) == DeliveryOutcome::Retain => {
                    held = Some(entry);
                    break;
                }
                Err((error, record)) => {
                    report_skip(&record.delivery_opaque, &error);
                    stats.finish(entry.value.len(), false);
                }
            }
        }
        if sent == 0 {
            producer.poll(Duration::from_millis(1));
        }
    }
}
