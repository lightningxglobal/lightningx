//! Redpanda backup link with a Go-compatible Kafka record format.

pub mod persist;
mod publisher;
mod subscriber;
mod tail;
mod wire;

pub use publisher::{Publisher, PublisherConfig, PublisherStats, Remaining, Target};
pub use subscriber::{Message, Subscriber, SubscriberConfig, SubscriberStats};
pub use tail::last_record;

use std::io::Write;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("invalid configuration: {0}")]
    Config(&'static str),
    #[error("unknown stream {0}")]
    UnknownStream(u16),
    #[error("partition {0} was not assigned")]
    UnknownPartition(i32),
    #[error("offset {offset} is outside [{low}, {high}] for partition {partition}")]
    OffsetOutOfRange {
        partition: i32,
        offset: i64,
        low: i64,
        high: i64,
    },
    #[error(
        "offset {offset} was not delivered or is behind the last commit in partition {partition}"
    )]
    InvalidCommit { partition: i32, offset: i64 },
    #[error("timed out waiting for the broker")]
    Timeout,
    #[error("newest record at offset {offset} in partition {partition} is invalid: {kind}")]
    BadRecord {
        partition: i32,
        offset: i64,
        kind: PartitionErrorKind,
    },
    #[error("worker stopped")]
    WorkerStopped,
    #[error("worker panicked")]
    WorkerPanicked,
    #[error(transparent)]
    Kafka(#[from] rdkafka::error::KafkaError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, Error)]
pub enum PartitionErrorKind {
    #[error("record framing is invalid")]
    Framing,
    #[error("CRC32C mismatch")]
    Checksum,
    #[error("expected offset {expected}")]
    Gap { expected: i64 },
    #[error("offset is outside the available log")]
    OffsetOutOfRange,
    #[error("topic disappeared or the partition log end regressed")]
    TopicRecreated,
}

#[derive(Debug, Clone, Eq, PartialEq, Error)]
#[error("{kind} (topic={topic} partition={partition} offset={offset})")]
pub struct PartitionError {
    pub topic: String,
    pub partition: i32,
    pub offset: i64,
    pub kind: PartitionErrorKind,
}

fn log_error(message: std::fmt::Arguments<'_>) {
    let _ = writeln!(std::io::stderr().lock(), "{message}");
}

#[cfg(test)]
mod tests;
