//! Optional best-effort output for Aeron matching events only.
use anyhow::{Context, Result, ensure};
use lightning_transport::wire::persist_event::PersistFrame;
use rdkafka::{
    ClientConfig, ClientContext,
    producer::{BaseRecord, DeliveryResult, ProducerContext, ThreadedProducer},
};
use serde::Deserialize;
use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
};
use tokio::sync::mpsc;

mod admin;
#[cfg(test)]
mod tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    enabled: bool,
    listen: Option<SocketAddr>,
    brokers: String,
    topic: String,
    partitions: Vec<i32>,
    queue_capacity: usize,
    producer_max_kbytes: i32,
    producer_max_messages: i32,
}

impl Config {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.listen.is_none_or(|addr| addr.ip().is_loopback()),
            "events admin must bind loopback"
        );
        ensure!(
            !self.brokers.trim().is_empty() && !self.topic.trim().is_empty(),
            "missing audit brokers or topic"
        );
        ensure!(
            !self.partitions.is_empty() && self.partitions.iter().all(|p| *p >= 0),
            "invalid audit partitions"
        );
        ensure!(
            (1..=tokio::sync::Semaphore::MAX_PERMITS).contains(&self.queue_capacity)
                && self.producer_max_kbytes > 0
                && self.producer_max_messages > 0,
            "invalid audit buffer sizes"
        );
        Ok(())
    }
}

#[derive(Default)]
struct Stats {
    enabled: AtomicBool,
    skipped: AtomicU64,
    queued: AtomicU64,
    delivered: AtomicU64,
    dropped: AtomicU64,
}

struct Delivery(Arc<Stats>);
impl ClientContext for Delivery {}
impl ProducerContext for Delivery {
    type DeliveryOpaque = ();
    fn delivery(&self, result: &DeliveryResult<'_>, _: ()) {
        if result.is_ok() {
            self.0.delivered.fetch_add(1, Relaxed);
        } else {
            self.0.dropped.fetch_add(1, Relaxed);
        }
    }
}

pub(super) struct Output {
    tx: mpsc::Sender<PersistFrame>,
    stats: Arc<Stats>,
}

impl Output {
    pub async fn load(aeron: bool) -> Result<Option<Self>> {
        let Some(path) = std::env::var_os("PG_WRITER_EVENTS_CONFIG") else {
            return Ok(None);
        };
        ensure!(aeron, "PG_WRITER_EVENTS_CONFIG requires Aeron input");
        let config =
            serde_json::from_slice(&std::fs::read(path).context("read PG_WRITER_EVENTS_CONFIG")?)
                .context("parse PG_WRITER_EVENTS_CONFIG")?;
        Ok(Some(Self::start(config).await?))
    }

    async fn start(config: Config) -> Result<Self> {
        config.validate()?;
        let stats = Arc::new(Stats::default());
        stats.enabled.store(config.enabled, Relaxed);
        let (tx, mut rx) = mpsc::channel::<PersistFrame>(config.queue_capacity);
        if let Some(addr) = config.listen {
            admin::start(addr, stats.clone()).await?;
        }
        tracing::info!(enabled=config.enabled, topic=%config.topic, "matching event PG history disabled");
        let worker = stats.clone();
        std::thread::Builder::new()
            .name("pg-event-audit".into())
            .spawn(move || {
                // No producer or broker connection until the first enabled event.
                let Some(mut frame) = rx.blocking_recv() else {
                    return;
                };
                let producer: ThreadedProducer<Delivery> = match ClientConfig::new()
                    .set("bootstrap.servers", config.brokers)
                    .set("allow.auto.create.topics", "false")
                    .set("enable.idempotence", "true")
                    .set("linger.ms", "5")
                    .set("message.timeout.ms", "30000")
                    .set(
                        "queue.buffering.max.kbytes",
                        config.producer_max_kbytes.to_string(),
                    )
                    .set(
                        "queue.buffering.max.messages",
                        config.producer_max_messages.to_string(),
                    )
                    .create_with_context(Delivery(worker.clone()))
                {
                    Ok(p) => p,
                    Err(e) => {
                        rx.close();
                        worker.dropped.fetch_add(1 + rx.len() as u64, Relaxed);
                        tracing::error!("cannot initialize audit producer: {e}");
                        return;
                    }
                };
                loop {
                    let part = config.partitions
                        [usize::from(frame.publisher_id) % config.partitions.len()];
                    let record = BaseRecord::<(), [u8]>::to(&config.topic)
                        .partition(part)
                        .payload(frame.as_bytes());
                    if producer.send(record).is_err() {
                        worker.dropped.fetch_add(1, Relaxed);
                    }
                    let Some(next) = rx.blocking_recv() else {
                        break;
                    };
                    frame = next;
                }
            })?;
        Ok(Self { tx, stats })
    }

    pub fn report(&self, last: &mut u64) {
        let dropped = self.stats.dropped.load(Relaxed);
        if dropped > *last {
            tracing::warn!(
                lost = dropped - *last,
                dropped,
                "matching event audit drops"
            );
            *last = dropped;
        }
        for (name, counter) in [
            ("pgw_events_dropped_total", &self.stats.dropped),
            ("pgw_events_delivered_total", &self.stats.delivered),
            ("pgw_events_skipped_total", &self.stats.skipped),
        ] {
            let value = counter.load(Relaxed);
            lightning_infra::metrics::register_gauge(name, move || value as f64);
        }
    }

    pub fn route(&self, frame: &PersistFrame) {
        if !self.stats.enabled.load(Relaxed) {
            self.stats.skipped.fetch_add(1, Relaxed);
        } else if self.tx.try_send(*frame).is_err() {
            self.stats.dropped.fetch_add(1, Relaxed);
        } else {
            self.stats.queued.fetch_add(1, Relaxed);
        }
    }
}
