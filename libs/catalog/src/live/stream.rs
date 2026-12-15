use super::RedpandaConfig;
use crate::CatalogEvent;
use anyhow::{Context, Result, ensure};
use prost::Message as _;
use rdkafka::{
    ClientConfig, Message, Offset, TopicPartitionList,
    consumer::{Consumer, StreamConsumer},
};
use std::{sync::Arc, time::Duration};

pub struct Stream {
    consumer: Arc<StreamConsumer>,
    topic: String,
}

impl Stream {
    pub fn new(config: &RedpandaConfig) -> Result<Self> {
        let consumer: StreamConsumer = ClientConfig::new()
            .set("bootstrap.servers", config.brokers.join(","))
            .set("group.id", "lightning-catalog-direct")
            .set("enable.auto.commit", "false")
            .set("enable.auto.offset.store", "false")
            .set("allow.auto.create.topics", "false")
            .set("reconnect.backoff.max.ms", "1000")
            .set("auto.offset.reset", "error")
            .create()?;
        Ok(Self {
            consumer: Arc::new(consumer),
            topic: config.topic.clone(),
        })
    }

    // Metadata and watermark requests are blocking librdkafka calls.
    pub async fn bounds(&self) -> Result<(i64, i64)> {
        let c = self.consumer.clone();
        let topic = self.topic.clone();
        tokio::task::spawn_blocking(move || {
            let timeout = Duration::from_secs(3);
            let meta = c.fetch_metadata(Some(&topic), timeout)?;
            let t = meta
                .topics()
                .iter()
                .find(|t| t.name() == topic)
                .context("catalog topic not found")?;
            ensure!(
                t.error().is_none() && t.partitions().len() == 1,
                "catalog requires exactly one partition"
            );
            Ok(c.fetch_watermarks(&topic, 0, timeout)?)
        })
        .await?
    }

    pub fn assign(&self, offset: i64) -> Result<()> {
        let mut list = TopicPartitionList::new();
        list.add_partition_offset(&self.topic, 0, Offset::Offset(offset))?;
        self.consumer.assign(&list)?;
        Ok(())
    }

    pub async fn next(&self) -> Result<(i64, CatalogEvent)> {
        let msg = self.consumer.recv().await?;
        Ok((
            msg.offset() + 1,
            CatalogEvent::decode(msg.payload().context("empty broker payload")?)?,
        ))
    }
}

pub(super) fn transport_error(e: &anyhow::Error) -> bool {
    use rdkafka::error::{KafkaError, RDKafkaErrorCode};
    matches!(
        e.downcast_ref::<KafkaError>(),
        Some(KafkaError::MessageConsumption(
            RDKafkaErrorCode::BrokerTransportFailure | RDKafkaErrorCode::AllBrokersDown
        ))
    )
}

#[test]
fn disconnects_preserve_assignment_but_offset_errors_require_repair() {
    use rdkafka::error::{KafkaError, RDKafkaErrorCode::*};
    for code in [BrokerTransportFailure, AllBrokersDown] {
        assert!(transport_error(
            &KafkaError::MessageConsumption(code).into()
        ));
    }
    assert!(!transport_error(
        &KafkaError::MessageConsumption(OffsetOutOfRange).into()
    ));
}
