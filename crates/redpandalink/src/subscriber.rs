use crate::{Error, PartitionError, PartitionErrorKind, log_error, wire};
use crossbeam_queue::SegQueue;
use rdkafka::consumer::base_consumer::PartitionQueue;
use rdkafka::consumer::{BaseConsumer, CommitMode, Consumer, DefaultConsumerContext};
use rdkafka::error::{KafkaError, RDKafkaErrorCode};
use rdkafka::message::{BorrowedMessage, Message as KafkaMessage};
use rdkafka::{ClientConfig, Offset, TopicPartitionList};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const POLL_INTERVAL: Duration = Duration::from_millis(2);
const METADATA_INTERVAL: Duration = Duration::from_secs(1);
const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
const METADATA_TIMEOUT: Duration = Duration::from_millis(250);
const RECREATE_STRIKES: u8 = 5;
const INBOX_RECORD_BYTES: u64 = std::mem::size_of::<Message>() as u64;

#[derive(Debug, Clone)]
pub struct SubscriberConfig {
    pub brokers: Vec<String>,
    pub topic: String,
    /// Group used only to commit the caller's durable applied offset.
    pub group: String,
    /// Partition to first offset to read. Partitions are directly assigned.
    pub start: BTreeMap<i32, i64>,
    pub high_water_bytes: u64,
    pub low_water_bytes: u64,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Message {
    pub topic: Arc<str>,
    pub partition: i32,
    pub offset: i64,
    pub stream: u16,
    pub kind: u8,
    pub value: Vec<u8>,
}

#[derive(Debug, Default, Clone, Copy, Eq, PartialEq)]
pub struct SubscriberStats {
    /// Payload bytes plus the in-memory size of each queued message.
    pub inbound_bytes: u64,
    pub inbound_records: u64,
    pub delivered: u64,
    pub polled: u64,
    pub pauses: u64,
    pub resumes: u64,
    pub paused: bool,
    pub partition_errors: u64,
    pub fetch_errors: u64,
    pub commits: u64,
}

#[derive(Default)]
struct Counters {
    inbound_bytes: AtomicU64,
    inbound_records: AtomicU64,
    delivered: AtomicU64,
    polled: AtomicU64,
    pauses: AtomicU64,
    resumes: AtomicU64,
    paused: AtomicBool,
    partition_errors: AtomicU64,
    fetch_errors: AtomicU64,
    commits: AtomicU64,
}

#[derive(Default)]
struct Inbox {
    records: SegQueue<Message>,
    errors: SegQueue<PartitionError>,
    stats: Counters,
}

struct Partition {
    next: i64,
    halted: bool,
    strikes: u8,
}

enum Command {
    Commit {
        partition: i32,
        next: i64,
        reply: mpsc::SyncSender<Result<(), Error>>,
    },
    Stop,
}

/// Single-reader subscriber. Poll reads only the in-memory queue.
pub struct Subscriber {
    inbox: Arc<Inbox>,
    commands: mpsc::Sender<Command>,
    worker: Option<JoinHandle<()>>,
    polled: BTreeMap<i32, Option<i64>>,
    committed: BTreeMap<i32, i64>,
    start: BTreeMap<i32, i64>,
}

impl Subscriber {
    pub fn new(config: SubscriberConfig) -> Result<Self, Error> {
        if config.brokers.is_empty()
            || config.brokers.iter().any(|host| host.trim().is_empty())
            || config.topic.trim().is_empty()
            || config.topic.contains('\0')
            || config.group.trim().is_empty()
            || config.start.is_empty()
            || config.start.iter().any(|(&p, &offset)| p < 0 || offset < 0)
            || config.low_water_bytes >= config.high_water_bytes
        {
            return Err(Error::Config(
                "brokers, topic, group, explicit offsets and low < high watermarks are required",
            ));
        }
        let consumer: BaseConsumer = ClientConfig::new()
            .set("bootstrap.servers", config.brokers.join(","))
            .set("group.id", &config.group)
            .set("enable.auto.commit", "false")
            .set("enable.auto.offset.store", "false")
            .set("auto.offset.reset", "error")
            .set("allow.auto.create.topics", "false")
            .set("queued.max.messages.kbytes", "4096")
            .set("fetch.max.bytes", "4194304")
            .set("max.partition.fetch.bytes", "1048576")
            .create()?;
        let mut assignments = TopicPartitionList::new();
        for (&partition, &start) in &config.start {
            let (low, high) =
                consumer.fetch_watermarks(&config.topic, partition, STARTUP_TIMEOUT)?;
            if !(low..=high).contains(&start) {
                return Err(Error::OffsetOutOfRange {
                    partition,
                    offset: start,
                    low,
                    high,
                });
            }
            assignments.add_partition_offset(&config.topic, partition, Offset::Offset(start))?;
        }
        consumer.assign(&assignments)?;
        let consumer = Arc::new(consumer);
        let queues = config
            .start
            .keys()
            .map(|&partition| {
                consumer
                    .split_partition_queue(&config.topic, partition)
                    .map(|queue| (partition, queue))
                    .ok_or(Error::UnknownPartition(partition))
            })
            .collect::<Result<VecDeque<_>, _>>()?;

        let inbox = Arc::new(Inbox::default());
        let (commands, receiver) = mpsc::channel();
        let polled = config
            .start
            .keys()
            .map(|&partition| (partition, None))
            .collect();
        let start = config.start.clone();
        let worker = thread::Builder::new()
            .name("redpandalink-sub".into())
            .spawn({
                let inbox = Arc::clone(&inbox);
                move || run(consumer, queues, config, inbox, receiver)
            })?;
        Ok(Self {
            inbox,
            commands,
            worker: Some(worker),
            polled,
            committed: BTreeMap::new(),
            start,
        })
    }

    pub fn poll(&mut self) -> Option<Message> {
        let record = self.inbox.records.pop()?;
        *self.polled.get_mut(&record.partition).unwrap() = Some(record.offset);
        self.inbox
            .stats
            .inbound_bytes
            .fetch_sub(record.value.len() as u64 + INBOX_RECORD_BYTES, Relaxed);
        self.inbox.stats.inbound_records.fetch_sub(1, Relaxed);
        self.inbox.stats.polled.fetch_add(1, Relaxed);
        Some(record)
    }

    pub fn take_errors(&self) -> Vec<PartitionError> {
        std::iter::from_fn(|| self.inbox.errors.pop()).collect()
    }

    /// Records the next offset after `offset`. Call after durable application, off the hot path.
    pub fn commit(&mut self, partition: i32, offset: i64) -> Result<(), Error> {
        let latest = self
            .polled
            .get(&partition)
            .ok_or(Error::UnknownPartition(partition))?;
        let invalid = || Error::InvalidCommit { partition, offset };
        if latest.is_none_or(|highest| offset > highest)
            || offset < self.start[&partition]
            || self
                .committed
                .get(&partition)
                .is_some_and(|&previous| offset < previous)
        {
            return Err(invalid());
        }
        let next = offset.checked_add(1).ok_or_else(invalid)?;
        let (reply, result) = mpsc::sync_channel(1);
        self.commands
            .send(Command::Commit {
                partition,
                next,
                reply,
            })
            .map_err(|_| Error::WorkerStopped)?;
        result.recv().map_err(|_| Error::WorkerStopped)??;
        self.committed.insert(partition, offset);
        Ok(())
    }

    pub fn stats(&self) -> SubscriberStats {
        let s = &self.inbox.stats;
        SubscriberStats {
            inbound_bytes: s.inbound_bytes.load(Relaxed),
            inbound_records: s.inbound_records.load(Relaxed),
            delivered: s.delivered.load(Relaxed),
            polled: s.polled.load(Relaxed),
            pauses: s.pauses.load(Relaxed),
            resumes: s.resumes.load(Relaxed),
            paused: s.paused.load(Relaxed),
            partition_errors: s.partition_errors.load(Relaxed),
            fetch_errors: s.fetch_errors.load(Relaxed),
            commits: s.commits.load(Relaxed),
        }
    }

    pub fn close(mut self) -> Result<(), Error> {
        self.stop()
    }

    fn stop(&mut self) -> Result<(), Error> {
        if let Some(worker) = self.worker.take() {
            let _ = self.commands.send(Command::Stop);
            worker.join().map_err(|_| Error::WorkerPanicked)?;
        }
        Ok(())
    }
}

impl Drop for Subscriber {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn run(
    consumer: Arc<BaseConsumer>,
    mut queues: VecDeque<(i32, PartitionQueue<DefaultConsumerContext>)>,
    config: SubscriberConfig,
    inbox: Arc<Inbox>,
    commands: mpsc::Receiver<Command>,
) {
    let mut partitions = config
        .start
        .iter()
        .map(|(&p, &next)| {
            (
                p,
                Partition {
                    next,
                    halted: false,
                    strikes: 0,
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    let topic: Arc<str> = config.topic.clone().into();
    let mut last_check = Instant::now();
    loop {
        match commands.try_recv() {
            Ok(Command::Stop) | Err(mpsc::TryRecvError::Disconnected) => return,
            Ok(Command::Commit {
                partition,
                next,
                reply,
            }) => {
                let mut offsets = TopicPartitionList::new();
                let result = offsets
                    .add_partition_offset(&topic, partition, Offset::Offset(next))
                    .and_then(|()| consumer.commit(&offsets, CommitMode::Sync))
                    .map_err(Error::from);
                if result.is_ok() {
                    inbox.stats.commits.fetch_add(1, Relaxed);
                }
                let _ = reply.send(result);
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
        if last_check.elapsed() >= METADATA_INTERVAL {
            check_offsets(&consumer, &topic, &mut partitions, &inbox);
            last_check = Instant::now();
        }
        let depth = inbox.stats.inbound_bytes.load(Relaxed);
        let paused = inbox.stats.paused.load(Relaxed);
        if paused && depth <= config.low_water_bytes {
            let active = partition_list(
                &topic,
                partitions
                    .iter()
                    .filter_map(|(&p, state)| (!state.halted).then_some(p)),
            );
            if let Err(error) = consumer.resume(&active) {
                report_fetch_error(&inbox, &topic, error);
            } else {
                inbox.stats.paused.store(false, Relaxed);
                inbox.stats.resumes.fetch_add(1, Relaxed);
            }
        }
        if inbox.stats.paused.load(Relaxed) {
            thread::sleep(POLL_INTERVAL);
            continue;
        }
        // Drain the main queue first. A message fetched before splitting
        // queues must be applied before newer records from its partition.
        let mut progressed = match consumer.poll(Duration::ZERO) {
            Some(Ok(record)) => {
                if let Some(state) = partitions.get_mut(&record.partition()) {
                    deliver(&consumer, &topic, state, &inbox, record);
                }
                true
            }
            Some(Err(error)) => {
                report_fetch_error(&inbox, &topic, error);
                false
            }
            None => false,
        };
        if !progressed {
            for _ in 0..queues.len() {
                let (partition, queue) = queues.pop_front().unwrap();
                let state = partitions.get_mut(&partition).unwrap();
                if state.halted {
                    continue;
                }
                match queue.poll(Duration::ZERO) {
                    Some(Ok(record)) => {
                        deliver(&consumer, &topic, state, &inbox, record);
                        progressed = true;
                    }
                    Some(Err(error)) => {
                        if is_offset_error(&error) {
                            halt(
                                &consumer,
                                &inbox,
                                state,
                                &topic,
                                partition,
                                state.next,
                                PartitionErrorKind::OffsetOutOfRange,
                            );
                        } else {
                            report_fetch_error(&inbox, &topic, error);
                        }
                    }
                    None => {}
                }
                if !state.halted {
                    queues.push_back((partition, queue));
                }
                if inbox.stats.inbound_bytes.load(Relaxed) >= config.high_water_bytes {
                    break;
                }
            }
        }
        if inbox.stats.inbound_bytes.load(Relaxed) >= config.high_water_bytes
            && !inbox.stats.paused.load(Relaxed)
        {
            let active = partition_list(
                &topic,
                partitions
                    .iter()
                    .filter_map(|(&p, state)| (!state.halted).then_some(p)),
            );
            if let Err(error) = consumer.pause(&active) {
                report_fetch_error(&inbox, &topic, error);
            }
            inbox.stats.paused.store(true, Relaxed);
            inbox.stats.pauses.fetch_add(1, Relaxed);
        }
        if !progressed {
            thread::sleep(POLL_INTERVAL);
        }
    }
}

fn is_offset_error(error: &KafkaError) -> bool {
    matches!(
        error,
        KafkaError::MessageConsumption(
            RDKafkaErrorCode::AutoOffsetReset
                | RDKafkaErrorCode::OffsetOutOfRange
                | RDKafkaErrorCode::LogTruncation
        )
    )
}

fn partition_list(topic: &str, partitions: impl Iterator<Item = i32>) -> TopicPartitionList {
    let mut list = TopicPartitionList::new();
    for p in partitions {
        list.add_partition(topic, p);
    }
    list
}

fn report_fetch_error(inbox: &Inbox, topic: &str, error: rdkafka::error::KafkaError) {
    inbox.stats.fetch_errors.fetch_add(1, Relaxed);
    log_error(format_args!(
        "redpandalink.fetch_error topic={topic} error={error}"
    ));
}

fn halt(
    consumer: &BaseConsumer,
    inbox: &Inbox,
    state: &mut Partition,
    topic: &str,
    partition: i32,
    offset: i64,
    kind: PartitionErrorKind,
) {
    state.halted = true;
    if let Err(error) = consumer.pause(&partition_list(topic, std::iter::once(partition))) {
        report_fetch_error(inbox, topic, error);
    }
    let error = PartitionError {
        topic: topic.to_string(),
        partition,
        offset,
        kind,
    };
    log_error(format_args!("redpandalink.partition_halted {error}"));
    inbox.errors.push(error);
    inbox.stats.partition_errors.fetch_add(1, Relaxed);
}

fn deliver(
    consumer: &BaseConsumer,
    topic: &Arc<str>,
    state: &mut Partition,
    inbox: &Inbox,
    record: BorrowedMessage<'_>,
) {
    let partition = record.partition();
    let offset = record.offset();
    if state.halted {
        return;
    }
    if offset != state.next {
        let kind = PartitionErrorKind::Gap {
            expected: state.next,
        };
        halt(consumer, inbox, state, topic, partition, offset, kind);
        return;
    }
    let (stream, kind) = match wire::decode_record(&record) {
        Ok(decoded) => decoded,
        Err(kind) => {
            halt(consumer, inbox, state, topic, partition, offset, kind);
            return;
        }
    };
    let value = record.payload().unwrap_or_default();
    let Some(next) = offset.checked_add(1) else {
        halt(
            consumer,
            inbox,
            state,
            topic,
            partition,
            offset,
            PartitionErrorKind::OffsetOutOfRange,
        );
        return;
    };
    state.next = next;
    inbox
        .stats
        .inbound_bytes
        .fetch_add(value.len() as u64 + INBOX_RECORD_BYTES, Relaxed);
    inbox.stats.inbound_records.fetch_add(1, Relaxed);
    inbox.records.push(Message {
        topic: topic.clone(),
        partition,
        offset,
        stream,
        kind,
        value: value.to_vec(),
    });
    inbox.stats.delivered.fetch_add(1, Relaxed);
}

fn check_offsets(
    consumer: &BaseConsumer,
    topic: &str,
    partitions: &mut BTreeMap<i32, Partition>,
    inbox: &Inbox,
) {
    for (&partition, state) in partitions.iter_mut().filter(|(_, state)| !state.halted) {
        let suspicious = match consumer.fetch_watermarks(topic, partition, METADATA_TIMEOUT) {
            Ok((low, _)) if state.next < low => {
                halt(
                    consumer,
                    inbox,
                    state,
                    topic,
                    partition,
                    state.next,
                    PartitionErrorKind::OffsetOutOfRange,
                );
                continue;
            }
            Ok((_, high)) => high < state.next,
            Err(KafkaError::MetadataFetch(
                RDKafkaErrorCode::UnknownTopicOrPartition
                | RDKafkaErrorCode::UnknownTopic
                | RDKafkaErrorCode::UnknownPartition,
            )) => true,
            Err(error) => {
                report_fetch_error(inbox, topic, error);
                continue;
            }
        };
        state.strikes = if suspicious {
            state.strikes.saturating_add(1)
        } else {
            0
        };
        if state.strikes >= RECREATE_STRIKES {
            halt(
                consumer,
                inbox,
                state,
                topic,
                partition,
                state.next,
                PartitionErrorKind::TopicRecreated,
            );
        }
    }
}
