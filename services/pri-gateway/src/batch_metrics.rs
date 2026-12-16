//! Optional gateway-local WebSocket batch ACK metrics, independent of Beacon sampling.
use super::ws_sbe;
use hdrhistogram::Histogram;
use std::{
    fmt::Write,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

static OUTPUT: OnceLock<mpsc::Sender<Sample>> = OnceLock::new();
static DROPPED: AtomicU64 = AtomicU64::new(0);

pub(super) fn clock() -> Option<Instant> {
    OUTPUT.get().map(|_| Instant::now())
}

// OMS echoes the opaque, increasing WebSocket request ID on direct replies.
// Use connection-relative nanoseconds to avoid a pending map and a second clock.
pub(super) fn next_id(previous: u64, clock: Option<Instant>) -> u64 {
    (previous + 1).max(clock.map_or(0, |start| start.elapsed().as_nanos() as u64))
}

fn decode(payload: &[u8]) -> Option<(usize, u32)> {
    match *payload.first()? {
        ws_sbe::ORDERS_PLACED => {
            let count = u16::from_le_bytes(payload.get(17..19)?.try_into().ok()?);
            (payload.len() == 25 + 24 * usize::from(count)).then_some((0, count.into()))
        }
        ws_sbe::BATCH_CANCEL_OK => {
            let submitted = u32::from_le_bytes(payload.get(1..5)?.try_into().ok()?);
            let tail = payload.len() - 5;
            (tail % 2 == 0).then_some((1, submitted.saturating_add((tail / 2) as u32)))
        }
        _ => None,
    }
}

struct Sample {
    kind: usize,
    entries: u32,
    us: u64,
}

#[derive(Default)]
pub(super) struct WriteBatch(Vec<(u64, usize, u32)>);

impl WriteBatch {
    pub(super) fn note(&mut self, id: u64, payload: &[u8]) {
        if id != 0
            && let Some((kind, count)) = decode(payload)
        {
            self.0.push((id, kind, count));
        }
    }

    pub(super) fn written(&mut self, clock: Option<Instant>) {
        if self.0.is_empty() {
            return;
        }
        let Some(start) = clock else {
            self.0.clear();
            return;
        };
        let now = start.elapsed().as_nanos() as u64;
        let output = OUTPUT.get().unwrap();
        for (id, kind, entries) in self.0.drain(..) {
            let us = now.saturating_sub(id).div_ceil(1000);
            if output.try_send(Sample { kind, entries, us }).is_err() {
                DROPPED.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

struct Window {
    hist: [Histogram<u64>; 2],
    entries: [u64; 2],
}

impl Default for Window {
    fn default() -> Self {
        Self {
            hist: std::array::from_fn(|_| Histogram::new(3).unwrap()),
            entries: [0; 2],
        }
    }
}

impl Window {
    fn add(&mut self, sample: Sample) {
        self.hist[sample.kind].record(sample.us).unwrap();
        self.entries[sample.kind] += u64::from(sample.entries);
    }

    fn render(&mut self, gateway: u16, seconds: f64) -> String {
        let mut text = String::new();
        for (i, op) in ["place", "cancel"].iter().enumerate() {
            let labels = format!("gateway=\"{gateway}\",op=\"{op}\"");
            let h = &mut self.hist[i];
            writeln!(
                text,
                "lx_ws_batch_per_second{{{labels}}} {}",
                h.len() as f64 / seconds
            )
            .unwrap();
            writeln!(
                text,
                "lx_ws_entries_per_second{{{labels}}} {}",
                self.entries[i] as f64 / seconds
            )
            .unwrap();
            if !h.is_empty() {
                for (name, q) in [("p50", 0.5), ("p90", 0.9), ("p99", 0.99), ("p999", 0.999)] {
                    writeln!(
                        text,
                        "lx_ws_batch_latency_us{{{labels},percentile=\"{name}\"}} {}",
                        h.value_at_quantile(q)
                    )
                    .unwrap();
                }
            }
            h.reset();
            self.entries[i] = 0;
        }
        text
    }
}

pub(super) fn start(gateway: u16) {
    let Ok(url) = std::env::var("GATEWAY_BATCH_METRICS_URL") else {
        return;
    };
    let (tx, mut rx) = mpsc::channel(65536);
    if OUTPUT.set(tx).is_err() {
        return;
    }
    tokio::spawn(async move {
        let client = reqwest::Client::new();
        let mut window = Window::default();
        let period = Duration::from_secs(5);
        let mut previous = Instant::now();
        let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                Some(sample) = rx.recv() => window.add(sample),
                _ = tick.tick() => {
                    let now = Instant::now();
                    let body = window.render(gateway, (now - previous).as_secs_f64());
                    previous = now;
                    let dropped = DROPPED.swap(0, Ordering::Relaxed);
                    if dropped > 0 { tracing::warn!(dropped, "batch ACK samples dropped"); }
                    let post = client.post(&url).timeout(Duration::from_secs(3)).body(body);
                    tokio::spawn(async move {
                        if let Err(error) = post.send().await.and_then(|r| r.error_for_status()) {
                            tracing::warn!(error = %error.without_url(), "batch metrics export failed");
                        }
                    });
                }
            }
        }
    });
}
#[cfg(test)]
mod tests {
    use super::*;
    use lightning_model::OrderStatus;

    #[test]
    fn counts_ack_entries_and_excludes_single_orders() {
        let place = ws_sbe::encode_orders_placed("b", &[(1, 1, OrderStatus::Pending, None); 3]);
        let cancel = ws_sbe::encode_batch_cancel_result(2, &[1, 3]);
        assert_eq!(decode(&place), Some((0, 3)));
        assert_eq!(decode(&cancel), Some((1, 4)));
        assert_eq!(decode(&[ws_sbe::ORDER_SUBMITTED]), None);
        assert_eq!(decode(&[ws_sbe::ORDER_UPDATE]), None);
        assert_eq!(decode(&place[..24]), None);
        assert_eq!(decode(&cancel[..4]), None);
    }

    #[test]
    fn write_keeps_each_request_id_and_skips_unrelated_replies() {
        assert_eq!(next_id(42, None), 43);
        let clock = Some(Instant::now());
        let first = next_id(1, clock);
        let next = next_id(first, clock);
        assert!(next > first);
        let mut batch = WriteBatch::default();
        batch.note(next, &ws_sbe::encode_batch_cancel_ok(3));
        batch.note(0, &ws_sbe::encode_batch_cancel_ok(4));
        batch.note(first, &[ws_sbe::ORDER_SUBMITTED]);
        batch.note(first, &ws_sbe::encode_orders_placed("b", &[]));
        assert_eq!(batch.0, [(next, 1, 3), (first, 0, 0)]);
    }

    #[test]
    fn mixed_write_keeps_separate_histograms_and_rates() {
        let mut window = Window::default();
        for (kind, entries, us) in [(0, 2, 100), (0, 4, 200), (1, 7, 300)] {
            window.add(Sample { kind, entries, us });
        }
        let text = window.render(7, 5.0);
        assert!(text.contains("lx_ws_batch_per_second{gateway=\"7\",op=\"place\"} 0.4\n"));
        assert!(text.contains("lx_ws_entries_per_second{gateway=\"7\",op=\"place\"} 1.2\n"));
        assert!(text.contains("lx_ws_entries_per_second{gateway=\"7\",op=\"cancel\"} 1.4\n"));
        assert!(text.contains("op=\"place\",percentile=\"p99\"} 200\n"));
        assert!(text.contains("op=\"cancel\",percentile=\"p999\"} 300\n"));
        let empty = window.render(7, 5.0);
        assert!(!empty.contains("latency"));
        assert!(empty.contains("op=\"place\"} 0\n"));
    }
}
