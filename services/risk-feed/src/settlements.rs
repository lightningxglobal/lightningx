//! Durable funding decisions. Kafka carries one immutable decision per
//! instrument and boundary. Account and position data stay in the OMS.
use anyhow::{Context, Result, ensure};
use rdkafka::{
    ClientConfig, Message,
    consumer::{CommitMode, Consumer, StreamConsumer},
    producer::{FutureProducer, FutureRecord},
};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::time::Duration;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    brokers: Vec<String>,
    topic: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct Decision {
    pub instrument_id: i32,
    pub settled_at_ms: i64,
    pub next_settlement_at_ms: i64,
    pub rate_e9: i64,
    pub mark_price_ticks: i64,
}

impl Config {
    pub fn load() -> Result<Option<Self>> {
        let Some(path) = std::env::var_os("FUNDING_CONFIG") else {
            return Ok(None);
        };
        let cfg: Self =
            serde_json::from_slice(&std::fs::read(path).context("read FUNDING_CONFIG")?)?;
        ensure!(
            !cfg.topic.trim().is_empty()
                && !cfg.brokers.is_empty()
                && cfg.brokers.iter().all(|b| !b.trim().is_empty()),
            "funding topic and brokers required"
        );
        Ok(Some(cfg))
    }

    fn client(&self) -> ClientConfig {
        let mut config = ClientConfig::new();
        config
            .set("bootstrap.servers", self.brokers.join(","))
            .set("allow.auto.create.topics", "false");
        config
    }

    pub fn subscribe(&self, shard: u16) -> Result<Subscription> {
        let consumer: StreamConsumer = self
            .client()
            .set("group.id", format!("{}.oms.{}", self.topic, shard))
            .set("enable.auto.commit", "false")
            .set("auto.offset.reset", "earliest")
            .create()?;
        consumer.subscribe(&[&self.topic])?;
        Ok(Subscription(consumer))
    }
}

pub struct Subscription(StreamConsumer);

impl Subscription {
    pub async fn receive(&self) -> Result<Decision> {
        let m = self.0.recv().await?;
        let decision = serde_json::from_slice(m.payload().context("empty funding decision")?)?;
        Ok(decision)
    }

    // Called only after this account shard has applied the decision.
    pub fn commit(&self) -> Result<()> {
        self.0.commit_consumer_state(CommitMode::Async)?;
        Ok(())
    }
}

pub fn publisher(config: Config, pool: PgPool) -> Result<impl Future<Output = ()>> {
    let producer: FutureProducer = config
        .client()
        .set("enable.idempotence", "true")
        .set("message.timeout.ms", "10000")
        .create()?;
    Ok(async move {
        loop {
            match publish_pending(&pool, &producer, &config.topic).await {
                Ok(true) => continue,
                Ok(false) => tokio::time::sleep(Duration::from_millis(250)).await,
                Err(error) => {
                    tracing::error!(%error,"funding outbox retry");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    })
}

async fn publish_pending(pool: &PgPool, producer: &FutureProducer, topic: &str) -> Result<bool> {
    let rows = sqlx::query_as::<_, Decision>("SELECT * FROM (SELECT DISTINCT ON (instrument_id) instrument_id, settled_at_ms, next_settlement_at_ms, rate_e9, mark_price_ticks
        FROM funding_decisions WHERE published_at IS NULL ORDER BY instrument_id, settled_at_ms) first_due ORDER BY settled_at_ms, instrument_id LIMIT 256").fetch_all(pool).await?;
    if rows.is_empty() {
        return Ok(false);
    }
    let mut deliveries = tokio::task::JoinSet::new();
    for decision in rows {
        let producer = producer.clone();
        let topic = topic.to_owned();
        deliveries.spawn(async move {
            let payload = serde_json::to_vec(&decision)?;
            let key = decision.instrument_id.to_be_bytes();
            producer
                .send(
                    // Every OMS shard must see the same cross-instrument order.
                    FutureRecord::to(&topic).partition(0).key(&key[..]).payload(&payload),
                    Duration::from_secs(1),
                )
                .await
                .map_err(|(error, _)| error)?;
            Ok::<_, anyhow::Error>(decision)
        });
    }
    while let Some(result) = deliveries.join_next().await {
        let sent = result??;
        sqlx::query("UPDATE funding_decisions SET published_at=now() WHERE instrument_id=$1 AND settled_at_ms=$2 AND published_at IS NULL")
            .bind(sent.instrument_id).bind(sent.settled_at_ms).execute(pool).await?;
    }
    Ok(true)
}
