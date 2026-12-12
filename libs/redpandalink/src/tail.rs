use crate::{Error, Message, wire};
use rdkafka::consumer::{BaseConsumer, Consumer};
use rdkafka::message::Message as KafkaMessage;
use rdkafka::{ClientConfig, Offset, TopicPartitionList};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Reads the newest record of one partition, or `None` if the partition is empty.
///
/// A resuming publisher calls this to learn how far the broker has accepted its
/// stream before it decides where to restart. The probe uses a throwaway
/// consumer that assigns the partition directly and never commits, so it
/// leaves every consumer group's offsets alone.
pub fn last_record(
    brokers: &[String],
    topic: &str,
    partition: i32,
    timeout: Duration,
) -> Result<Option<Message>, Error> {
    if brokers.is_empty()
        || brokers.iter().any(|host| host.trim().is_empty())
        || topic.trim().is_empty()
        || topic.contains('\0')
        || partition < 0
    {
        return Err(Error::Config("brokers, topic and a non-negative partition are required"));
    }
    let deadline = Instant::now() + timeout;
    let consumer: BaseConsumer = ClientConfig::new()
        .set("bootstrap.servers", brokers.join(","))
        .set("group.id", format!("redpandalink-probe-{}", std::process::id()))
        .set("enable.auto.commit", "false")
        .set("enable.auto.offset.store", "false")
        .set("auto.offset.reset", "error")
        .set("allow.auto.create.topics", "false")
        .create()?;
    let (low, high) = consumer.fetch_watermarks(topic, partition, timeout)?;
    if high <= low {
        return Ok(None);
    }
    let last = high - 1;
    let mut assignment = TopicPartitionList::new();
    assignment.add_partition_offset(topic, partition, Offset::Offset(last))?;
    consumer.assign(&assignment)?;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Error::Timeout);
        }
        let Some(record) = consumer.poll(remaining.min(Duration::from_millis(100))) else {
            continue;
        };
        let record = record?;
        if record.offset() != last {
            continue;
        }
        let (stream, kind) = wire::decode_record(&record).map_err(|kind| Error::BadRecord {
            partition,
            offset: last,
            kind,
        })?;
        return Ok(Some(Message {
            topic: Arc::from(topic),
            partition,
            offset: last,
            stream,
            kind,
            value: record.payload().unwrap_or_default().to_vec(),
        }));
    }
}
