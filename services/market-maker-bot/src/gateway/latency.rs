use std::time::{Duration, Instant};

use anyhow::Result;
use hdrhistogram::Histogram;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Receipt {
    Ack {
        sent: Instant,
        accepted: u64,
        rejected: u64,
    },
    OrderNew(Instant),
}

pub(super) struct Window {
    ack: Histogram<u64>,
    order_new: Histogram<u64>,
    rejected: u64,
}

fn histogram() -> Result<Histogram<u64>> {
    let mut histogram = Histogram::new_with_max(5_000_000_000, 3)?;
    histogram.auto(true);
    Ok(histogram)
}

impl Window {
    pub fn new() -> Result<Self> {
        Ok(Self {
            ack: histogram()?,
            order_new: histogram()?,
            rejected: 0,
        })
    }

    pub fn record(&mut self, receipt: Receipt, received: Instant) {
        let (histogram, sent, count) = match receipt {
            Receipt::Ack {
                sent,
                accepted,
                rejected,
            } => {
                self.rejected += rejected;
                (&mut self.ack, sent, accepted)
            }
            Receipt::OrderNew(sent) => (&mut self.order_new, sent, 1),
        };
        let nanos = received.duration_since(sent).as_nanos() as u64;
        if count > 0
            && let Err(error) = histogram.record_n(nanos, count)
        {
            tracing::warn!(%error,count,"latency sample dropped");
        }
    }

    pub fn report(&mut self) {
        log_distribution("ack", &self.ack);
        log_distribution("order_new", &self.order_new);
        tracing::info!(
            window_s = 60,
            rejected = self.rejected,
            "placement refusals"
        );
        self.ack.reset();
        self.order_new.reset();
        self.rejected = 0;
    }
}

fn log_distribution(event: &str, hist: &Histogram<u64>) {
    if hist.is_empty() {
        tracing::info!(event, window_s = 60, samples = 0, "order latency");
        return;
    }
    let us = |q| hist.value_at_quantile(q) as f64 / 1000.0;
    tracing::info!(
        event,
        window_s = 60,
        samples = hist.len(),
        p50_us = us(0.5),
        p90_us = us(0.9),
        p99_us = us(0.99),
        p99_9_us = us(0.999),
        max_us = us(1.0),
        "order latency"
    );
}

pub(super) const PERIOD: Duration = Duration::from_secs(60);

#[test]
fn per_order_weighting_and_independent_windows() {
    let mut window = Window::new().unwrap();
    let sent = Instant::now();
    window.record(
        Receipt::Ack {
            sent,
            accepted: 39,
            rejected: 1,
        },
        sent + Duration::from_micros(10),
    );
    window.record(
        Receipt::Ack {
            sent,
            accepted: 1,
            rejected: 0,
        },
        sent + Duration::from_micros(100),
    );
    assert_eq!(window.ack.len(), 40);
    assert_eq!(window.rejected, 1);
    assert!(
        window
            .ack
            .equivalent(window.ack.value_at_quantile(0.9), 10000)
    );
    assert!(
        window
            .ack
            .equivalent(window.ack.value_at_quantile(0.999), 100000)
    );
    window.report();
    window.record(Receipt::OrderNew(sent), sent + Duration::from_micros(145));
    assert!(window.ack.is_empty());
    assert_eq!(window.rejected, 0);
    assert_eq!(window.order_new.len(), 1);
    assert!(
        window
            .order_new
            .equivalent(window.order_new.value_at_quantile(0.5), 145000)
    );
}
