//! OMS persistence uses raw PersistFrame records, separate from the backup link.
use anyhow::{Context, Result, bail, ensure};
use lightning_model::PersistGroup;
use rdkafka::{
    ClientConfig, ClientContext, Message, Offset, TopicPartitionList,
    consumer::{BaseConsumer, CommitMode, Consumer},
    error::{KafkaError, RDKafkaErrorCode},
    producer::{BaseRecord, DeliveryResult, ThreadedProducer},
};
use serde::Deserialize;
use std::{collections::BTreeMap, time::Duration};

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Buffers {
    producer_max_messages: Option<u32>,
    producer_max_kbytes: Option<u32>,
    consumer_max_kbytes: Option<u32>,
}

impl Buffers {
    fn validate(&self) -> Result<()> {
        let max = i32::MAX as u32;
        ensure!(
            self.producer_max_messages.is_none_or(|n| n <= max),
            "invalid producer_max_messages"
        );
        ensure!(
            self.producer_max_kbytes
                .is_none_or(|n| (1..=max).contains(&n)),
            "invalid producer_max_kbytes"
        );
        ensure!(
            self.consumer_max_kbytes
                .is_none_or(|n| (1..=max / 1024).contains(&n)),
            "invalid consumer_max_kbytes"
        );
        Ok(())
    }

    fn producer(&self, client: &mut ClientConfig) {
        if let Some(n) = self.producer_max_messages {
            client.set("queue.buffering.max.messages", n.to_string());
        }
        if let Some(n) = self.producer_max_kbytes {
            client.set("queue.buffering.max.kbytes", n.to_string());
        }
    }

    fn consumer(&self, client: &mut ClientConfig) {
        if let Some(n) = self.consumer_max_kbytes {
            client.set("queued.max.messages.kbytes", n.to_string());
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Topics {
    ledger: String,
    orders: String,
    trades: String,
    matching_events: String,
}

impl Topics {
    fn name(&self, group: PersistGroup) -> &str {
        match group {
            PersistGroup::Ledger => &self.ledger,
            PersistGroup::Orders => &self.orders,
            PersistGroup::Trades => &self.trades,
            PersistGroup::MatchingEvents => &self.matching_events,
        }
    }

    fn distinct(&self) -> Vec<&str> {
        let mut names = vec![
            self.ledger.as_str(),
            &self.orders,
            &self.trades,
            &self.matching_events,
        ];
        names.sort_unstable();
        names.dedup();
        names
    }
}

pub type Cursor = (usize, i32);
pub type Offsets = std::collections::BTreeMap<Cursor, i64>;

#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase", deny_unknown_fields)]
pub enum Config {
    Aeron {},
    Redpanda {
        brokers: String,
        topics: Topics,
        partitions: Vec<i32>,
        group: String,
        #[serde(default)]
        buffers: Buffers,
        #[serde(default = "default_batch_frames")]
        batch_frames: usize,
    },
}

fn default_batch_frames() -> usize {
    128
}

impl Default for Config {
    fn default() -> Self {
        Self::Aeron {}
    }
}
impl Config {
    pub fn load() -> Result<Self> {
        let Some(path) = std::env::var_os("PERSIST_CONFIG") else {
            return Ok(Self::default());
        };
        let cfg: Self =
            serde_json::from_slice(&std::fs::read(&path).context("read PERSIST_CONFIG")?)
                .context("parse PERSIST_CONFIG")?;
        if let Self::Redpanda {
            brokers,
            topics,
            partitions,
            group,
            buffers,
            batch_frames,
        } = &cfg
        {
            buffers.validate()?;
            // 4096 x 152 B stays below the default 1 MiB Kafka record limit.
            ensure!(
                (1..=4096).contains(batch_frames),
                "batch_frames must be in 1..=4096"
            );
            ensure!(
                valid(partitions)
                    && topics.distinct().iter().all(|t| !t.trim().is_empty())
                    && [brokers, group].iter().all(|s| !s.trim().is_empty()),
                "invalid persistence brokers, topic, group or partition"
            );
        }
        Ok(cfg)
    }

    pub fn aeron(&self) -> bool {
        matches!(self, Self::Aeron {})
    }

    pub fn batch(&self, frame_size: usize) -> Option<FrameBatch> {
        match self {
            Self::Aeron {} => None,
            Self::Redpanda {
                batch_frames,
                buffers,
                ..
            } => {
                // An oversized record would get QueueFull even on an empty producer.
                let limit = buffers.producer_max_kbytes.map_or(*batch_frames, |kb| {
                    (*batch_frames).min(kb as usize * 1024 / frame_size)
                });
                Some(FrameBatch::new(limit, frame_size))
            }
        }
    }

    pub fn multi_partition(&self) -> bool {
        matches!(self, Self::Redpanda { partitions, .. } if partitions.len() > 1)
    }

    pub fn sender(&self, publisher: u16, shards: u16) -> Result<Option<Sender>> {
        let Self::Redpanda {
            brokers,
            topics,
            partitions,
            buffers,
            ..
        } = self
        else {
            return Ok(None);
        };
        ensure!(
            publisher <= PersistGroup::SHARD_MASK,
            "OMS publisher exceeds 14 bits"
        );
        let partition = route(partitions, publisher, shards)?;
        let mut cfg = client(brokers);
        buffers.producer(&mut cfg);
        let producer = cfg
            .set("enable.idempotence", "true")
            .set("acks", "all")
            .set("message.timeout.ms", "0")
            .set("linger.ms", "1")
            .create_with_context(Delivery)?;
        Ok(Some(Sender {
            producer,
            topics: topics.clone(),
            partition,
        }))
    }

    pub fn receiver(&self) -> Result<Option<Receiver>> {
        let Self::Redpanda {
            brokers,
            topics,
            partitions,
            group,
            buffers,
            ..
        } = self
        else {
            return Ok(None);
        };
        let mut cfg = client(brokers);
        buffers.consumer(&mut cfg);
        let consumer: BaseConsumer = cfg
            .set("group.id", group)
            .set("enable.auto.commit", "false")
            .set("enable.auto.offset.store", "false")
            .set("auto.offset.reset", "error")
            .create()?;
        let mut assignment = TopicPartitionList::new();
        let names: Vec<String> = topics.distinct().into_iter().map(String::from).collect();
        for topic in &names {
            for &p in partitions {
                assignment.add_partition(topic, p);
            }
        }
        let timeout = Duration::from_secs(10);
        let committed = consumer.committed_offsets(assignment.clone(), timeout)?;
        let mut next = BTreeMap::new();
        for (index, topic) in names.iter().enumerate() {
            for &p in partitions {
                let entry = committed
                    .find_partition(topic, p)
                    .context("missing partition")?;
                entry.error()?;
                let (low, high) = consumer.fetch_watermarks(topic, p, timeout)?;
                let offset =
                    resume(entry.offset(), low, high).with_context(|| format!("{topic}:{p}"))?;
                assignment.set_partition_offset(topic, p, Offset::Offset(offset))?;
                next.insert((index, p), offset);
            }
        }
        consumer.assign(&assignment)?;
        Ok(Some(Receiver {
            consumer,
            names,
            topics: topics.clone(),
            partitions: partitions.clone(),
            next,
        }))
    }
}

fn valid(partitions: &[i32]) -> bool {
    !partitions.is_empty()
        && partitions
            .iter()
            .enumerate()
            .all(|(i, p)| *p >= 0 && !partitions[..i].contains(p))
}

fn route(partitions: &[i32], publisher: u16, shards: u16) -> Result<i32> {
    if let [one] = partitions {
        return Ok(*one);
    }
    ensure!(
        partitions.len() == usize::from(shards),
        "configure one shared partition or one per OMS shard"
    );
    partitions
        .get(usize::from(publisher))
        .copied()
        .context("missing OMS partition")
}

fn client(brokers: &str) -> ClientConfig {
    let mut cfg = ClientConfig::new();
    cfg.set("bootstrap.servers", brokers)
        .set("allow.auto.create.topics", "false");
    cfg
}

fn resume(offset: Offset, low: i64, high: i64) -> Result<i64> {
    let next = match offset {
        Offset::Invalid => 0,
        Offset::Offset(n) => n,
        _ => bail!("unexpected committed offset {offset:?}"),
    };
    ensure!(
        (low..=high).contains(&next),
        "persist offset {next} outside retained log [{low},{high}]"
    );
    Ok(next)
}

struct Delivery;
impl ClientContext for Delivery {}
impl rdkafka::producer::ProducerContext for Delivery {
    type DeliveryOpaque = ();
    fn delivery(&self, result: &DeliveryResult<'_>, _: ()) {
        if let Err((error, _)) = result {
            // A permanent failure must not leave an apparently healthy OMS
            // publishing later sequence numbers over a lost ledger event.
            eprintln!("fatal persistence delivery error: {error}");
            std::process::exit(1);
        }
    }
}

/// One drain of the OMS queue. Limit the total across groups so a sparse
/// group cannot starve while orders keep arriving.
pub struct FrameBatch {
    buffers: [Vec<u8>; 4],
    count: usize,
    limit: usize,
}

impl FrameBatch {
    fn new(limit: usize, frame_size: usize) -> Self {
        Self {
            buffers: std::array::from_fn(|_| Vec::with_capacity(limit * frame_size)),
            count: 0,
            limit,
        }
    }

    pub fn push(
        &mut self,
        group: PersistGroup,
        bytes: &[u8],
        standalone: bool,
        send: &mut impl FnMut(PersistGroup, &[u8]) -> Result<()>,
    ) -> Result<()> {
        if standalone || self.limit == 1 {
            self.flush(send)?;
            return send(group, bytes);
        }
        self.buffers[group as usize].extend_from_slice(bytes);
        self.count += 1;
        if self.count == self.limit {
            self.flush(send)?;
        }
        Ok(())
    }

    pub fn flush(
        &mut self,
        send: &mut impl FnMut(PersistGroup, &[u8]) -> Result<()>,
    ) -> Result<()> {
        if self.count == 0 {
            return Ok(());
        }
        use PersistGroup::*;
        for group in [Ledger, Orders, Trades, MatchingEvents] {
            let bytes = &mut self.buffers[group as usize];
            if !bytes.is_empty() {
                send(group, bytes)?;
                bytes.clear();
            }
        }
        self.count = 0;
        Ok(())
    }
}

pub struct Sender {
    producer: ThreadedProducer<Delivery>,
    topics: Topics,
    partition: i32,
}

impl Sender {
    pub fn in_flight(&self) -> i32 {
        use rdkafka::producer::Producer;
        self.producer.in_flight_count()
    }

    /// Called only by the OMS persistence thread. librdkafka batches asynchronously.
    pub fn send(&self, group: PersistGroup, bytes: &[u8]) -> Result<()> {
        let mut record = BaseRecord::<(), [u8]>::to(self.topics.name(group))
            .partition(self.partition)
            .payload(bytes);
        loop {
            match self.producer.send(record) {
                Ok(()) => return Ok(()),
                Err((KafkaError::MessageProduction(RDKafkaErrorCode::QueueFull), retry)) => {
                    record = retry;
                    std::thread::sleep(Duration::from_micros(50));
                }
                Err((err, _)) => return Err(err.into()),
            }
        }
    }
}

pub struct Receiver {
    consumer: BaseConsumer,
    topics: Topics,
    partitions: Vec<i32>,
    names: Vec<String>,
    next: Offsets,
}

impl Receiver {
    pub fn partitions(&self) -> &[i32] {
        &self.partitions
    }

    pub fn poll<T>(
        &mut self,
        decode: impl FnOnce(&[u8]) -> Option<T>,
    ) -> Result<Option<(T, Cursor, i64)>> {
        let Some(message) = self.consumer.poll(Duration::ZERO) else {
            return Ok(None);
        };
        let message = message?;
        let p = message.partition();
        let index = self
            .names
            .iter()
            .position(|name| name == message.topic())
            .context("unexpected topic")?;
        let next = self
            .next
            .get_mut(&(index, p))
            .context("unexpected partition")?;
        ensure!(
            message.offset() == *next,
            "partition {p} expected offset {next}, got {}",
            message.offset()
        );
        let item = message
            .payload()
            .and_then(decode)
            .with_context(|| format!("invalid persist record at {p}:{next}"))?;
        *next += 1;
        Ok(Some((item, (index, p), *next)))
    }

    pub fn matches(&self, index: usize, group: PersistGroup) -> bool {
        self.names[index] == self.topics.name(group)
    }

    pub fn pause(&self, partition: i32) -> Result<()> {
        let mut list = TopicPartitionList::new();
        list.add_partition(&self.topics.ledger, partition);
        self.consumer.pause(&list)?;
        Ok(())
    }

    pub fn resume_all(&self) -> Result<()> {
        self.consumer.resume(&self.consumer.assignment()?)?;
        Ok(())
    }

    /// Only include the end of the successfully persisted batch, excluding lookahead.
    pub fn commit(&self, next: &Offsets) -> Result<()> {
        let mut offsets = TopicPartitionList::new();
        for (&(index, p), &n) in next {
            offsets.add_partition_offset(&self.names[index], p, Offset::Offset(n))?;
        }
        self.consumer.commit(&offsets, CommitMode::Sync)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_fits_a_small_producer_queue() {
        let cfg: Config = serde_json::from_str(r#"{"mode":"redpanda","brokers":"localhost:9092","topics":{"orders":"o","trades":"t","ledger":"l","matching_events":"m"},"partitions":[0],"group":"test","buffers":{"producer_max_kbytes":1}}"#).unwrap();
        assert_eq!(cfg.batch(152).unwrap().limit, 6);
        assert_eq!(cfg.batch(128).unwrap().limit, 8);
    }

    #[test]
    fn batch_flushes_all_groups_at_total_limit_and_on_idle() {
        use PersistGroup::*;
        let mut batch = FrameBatch::new(3, 1);
        let mut sent = Vec::new();
        let mut send = |g, b: &[u8]| {
            sent.push((g, b.to_vec()));
            Ok(())
        };
        batch.push(Orders, &[1], false, &mut send).unwrap();
        batch.push(Trades, &[2], false, &mut send).unwrap();
        batch.push(Orders, &[3], false, &mut send).unwrap();
        batch.push(Ledger, &[4], false, &mut send).unwrap();
        batch.push(Ledger, &[5], true, &mut send).unwrap();
        batch.push(Orders, &[6], false, &mut send).unwrap();
        batch.flush(&mut send).unwrap();
        batch.flush(&mut send).unwrap();
        assert_eq!(
            sent,
            [
                (Orders, vec![1, 3]),
                (Trades, vec![2]),
                (Ledger, vec![4]),
                (Ledger, vec![5]),
                (Orders, vec![6])
            ]
        );
    }

    #[test]
    fn defaults_to_aeron_and_rejects_invalid_routes() {
        assert!(Config::default().aeron());
        let parse = |json: &str| serde_json::from_str::<Config>(json);
        assert!(parse(r#"{"mode":"aeron"}"#).unwrap().aeron());
        let json = r#"{"mode":"redpanda","brokers":"localhost:9092","topics":{"ledger":"cash","orders":"ord","trades":"tr","matching_events":"ord"},"partitions":[2,4],"group":"pg"}"#;
        let config = parse(json).unwrap();
        assert!(!config.aeron());
        let Config::Redpanda { topics, .. } = config else {
            unreachable!()
        };
        assert_eq!(topics.name(PersistGroup::Orders), "ord");
        assert_eq!(topics.name(PersistGroup::Ledger), "cash");
        assert_eq!(topics.distinct().len(), 3);
        assert!(parse(&json.replace("],", "],\"also_aeron\":true,")).is_err());
        assert!(parse(r#"{"mode":"redpanda"}"#).is_err());
        assert!(parse(r#"{"mode":"kakfa"}"#).is_err());
        assert!(parse(r#"{"mode":"aeron","typo":1}"#).is_err());
    }

    #[test]
    fn client_buffers_are_independent_and_optional() {
        let buffers: Buffers = serde_json::from_str(r#"{"producer_max_messages":0,"producer_max_kbytes":2097152,"consumer_max_kbytes":131072}"#).unwrap();
        let mut producer = ClientConfig::new();
        buffers.producer(&mut producer);
        assert_eq!(producer.get("queue.buffering.max.messages"), Some("0"));
        assert_eq!(producer.get("queue.buffering.max.kbytes"), Some("2097152"));
        assert_eq!(producer.get("queued.max.messages.kbytes"), None);
        let mut consumer = ClientConfig::new();
        buffers.consumer(&mut consumer);
        assert_eq!(consumer.get("queued.max.messages.kbytes"), Some("131072"));
        assert_eq!(consumer.get("queue.buffering.max.kbytes"), None);
        let mut empty = ClientConfig::new();
        Buffers::default().producer(&mut empty);
        assert_eq!(empty.get("queue.buffering.max.messages"), None);
        assert!(
            Buffers {
                consumer_max_kbytes: Some(0),
                ..buffers
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn assigns_each_shard_a_stable_partition() {
        assert_eq!(route(&[3, 7], 0, 2).unwrap(), 3);
        assert_eq!(route(&[3, 7], 1, 2).unwrap(), 7);
        assert_eq!(route(&[5], 1, 2).unwrap(), 5);
        assert!(route(&[3, 7], 0, 3).is_err());
        for partitions in [vec![], vec![3, 3], vec![-1]] {
            assert!(!valid(&partitions));
        }
    }

    #[test]
    fn resume_only_inside_retained_log() {
        assert_eq!(resume(Offset::Invalid, 0, 0).unwrap(), 0);
        assert_eq!(resume(Offset::Offset(17), 12, 17).unwrap(), 17);
        assert!(resume(Offset::Invalid, 12, 17).is_err());
        assert!(resume(Offset::Offset(11), 12, 17).is_err());
        assert!(resume(Offset::Offset(18), 12, 17).is_err());
    }
}
