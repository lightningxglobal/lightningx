use lightning_catalog::{CatalogEvent, CatalogEventType, RedpandaConfig, catalog_event::Payload};
use prost::Message;
use rdkafka::{
    ClientConfig,
    producer::{FutureProducer, FutureRecord},
};
use sqlx::{PgConnection, PgPool};
use std::time::Duration;

pub(super) async fn append(
    db: &mut PgConnection,
    v: i64,
    kind: CatalogEventType,
    payload: Payload,
) -> sqlx::Result<()> {
    let bytes = CatalogEvent {
        version: v as u64,
        event_type: kind as i32,
        payload: Some(payload),
    }
    .encode_to_vec();
    sqlx::query("INSERT INTO catalog_events(version,event_type,payload) VALUES ($1,$2,$3)")
        .bind(v)
        .bind(kind as i16)
        .bind(bytes)
        .execute(db)
        .await?;
    Ok(())
}

#[derive(serde::Deserialize)]
pub(crate) struct Config {
    pub catalog: Source,
}
#[derive(serde::Deserialize)]
pub(crate) struct Source {
    pub redpanda: RedpandaConfig,
}

pub(crate) async fn publish(pool: PgPool, c: RedpandaConfig) -> anyhow::Result<()> {
    c.validate()?;
    let producer: FutureProducer = ClientConfig::new()
        .set("bootstrap.servers", c.brokers.join(","))
        .set("enable.idempotence", "true")
        .set("acks", "all")
        .set("allow.auto.create.topics", "false")
        .set("reconnect.backoff.max.ms", "1000")
        .set("message.timeout.ms", "5000")
        .create()?;
    loop {
        if let Err(error) = publish_pending(&pool, &producer, &c.topic).await {
            tracing::warn!(%error,"catalog publisher retrying oldest pending version");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn publish_pending(
    pool: &PgPool,
    producer: &FutureProducer,
    topic: &str,
) -> anyhow::Result<()> {
    // The session holding the lock must never return to the pool.
    let mut db = pool.acquire().await?.detach();
    if !sqlx::query_scalar::<_, bool>(
        "SELECT pg_try_advisory_lock(hashtextextended('lightning:catalog-publisher',0))",
    )
    .fetch_one(&mut db)
    .await?
    {
        return Ok(());
    }
    loop {
        let row=sqlx::query_as::<_,(i64,Vec<u8>)>("SELECT version,payload FROM catalog_events WHERE published_at IS NULL ORDER BY version LIMIT 1")
            .fetch_optional(&mut db).await?;
        let Some((v, bytes)) = row else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        producer
            .send(
                FutureRecord::<(), [u8]>::to(topic)
                    .partition(0)
                    .payload(&bytes),
                Duration::ZERO,
            )
            .await
            .map_err(|(error, _)| error)?;
        sqlx::query("UPDATE catalog_events SET published_at=now() WHERE version=$1")
            .bind(v)
            .execute(&mut db)
            .await?;
    }
}
