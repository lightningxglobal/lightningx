use super::*;

// ── Metrics ──────────────────────────────────────────────────────────────────

#[derive(Default)]
pub(super) struct Metrics {
    // Connection lifecycle.
    pub(super) conn_attempted: AtomicU64,
    pub(super) conn_open: AtomicUsize, // gauge
    pub(super) conn_failed: AtomicU64,
    pub(super) conn_closed: AtomicU64,
    pub(super) conn_fail_addr_unavailable: AtomicU64,
    pub(super) conn_fail_refused: AtomicU64,
    pub(super) conn_fail_timeout: AtomicU64,
    pub(super) conn_fail_auth: AtomicU64,
    pub(super) conn_fail_other: AtomicU64,

    // Order flow (cumulative counters).
    pub(super) place_sent: AtomicU64,
    pub(super) place_ok: AtomicU64,
    pub(super) place_fail: AtomicU64,
    pub(super) cancel_sent: AtomicU64,
    pub(super) cancel_ok: AtomicU64,
    pub(super) cancel_fail: AtomicU64,

    // Latency accumulators (sum µs + count → can derive mean; not perfect
    // p50/p99, but enough for a load test). HdrHistogram is heavier than
    // this tool wants for now.
    pub(super) place_latency_us_sum: AtomicU64,
    pub(super) place_latency_us_max: AtomicU64,
    pub(super) place_ok_latency_us_sum: AtomicU64,
    pub(super) place_ok_latency_us_max: AtomicU64,
    pub(super) cancel_latency_us_sum: AtomicU64,
    pub(super) cancel_latency_us_max: AtomicU64,
    pub(super) place_latency_hist: LatencyHist,
    pub(super) place_ok_latency_hist: LatencyHist,
    pub(super) cancel_latency_hist: LatencyHist,
}

// Keep 1µs precision around the sub-ms target while still diagnosing
// overload runs that drift into hundreds of milliseconds.
pub(super) const LATENCY_HIST_MAX_US: usize = 1_000_000;

pub(super) struct LatencyHist {
    pub(super) buckets: Vec<AtomicU64>,
}

impl Default for LatencyHist {
    fn default() -> Self {
        Self {
            buckets: (0..=LATENCY_HIST_MAX_US)
                .map(|_| AtomicU64::new(0))
                .collect(),
        }
    }
}

impl LatencyHist {
    pub(super) fn record(&self, value_us: u64) {
        let idx = (value_us as usize).min(LATENCY_HIST_MAX_US);
        self.buckets[idx].fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn percentile(&self, pct: f64) -> u64 {
        let total: u64 = self.buckets.iter().map(|b| b.load(Ordering::Relaxed)).sum();
        if total == 0 {
            return 0;
        }
        let rank = ((total as f64 * pct).ceil() as u64).max(1);
        let mut seen = 0u64;
        for (idx, bucket) in self.buckets.iter().enumerate() {
            seen += bucket.load(Ordering::Relaxed);
            if seen >= rank {
                return idx as u64;
            }
        }
        LATENCY_HIST_MAX_US as u64
    }
}

impl Metrics {
    pub(super) fn snapshot(&self) -> MetricsSnap {
        MetricsSnap {
            conn_attempted: self.conn_attempted.load(Ordering::Relaxed),
            conn_open: self.conn_open.load(Ordering::Relaxed),
            conn_failed: self.conn_failed.load(Ordering::Relaxed),
            conn_closed: self.conn_closed.load(Ordering::Relaxed),
            conn_fail_addr_unavailable: self.conn_fail_addr_unavailable.load(Ordering::Relaxed),
            conn_fail_refused: self.conn_fail_refused.load(Ordering::Relaxed),
            conn_fail_timeout: self.conn_fail_timeout.load(Ordering::Relaxed),
            conn_fail_auth: self.conn_fail_auth.load(Ordering::Relaxed),
            conn_fail_other: self.conn_fail_other.load(Ordering::Relaxed),
            place_sent: self.place_sent.load(Ordering::Relaxed),
            place_ok: self.place_ok.load(Ordering::Relaxed),
            place_fail: self.place_fail.load(Ordering::Relaxed),
            cancel_sent: self.cancel_sent.load(Ordering::Relaxed),
            cancel_ok: self.cancel_ok.load(Ordering::Relaxed),
            cancel_fail: self.cancel_fail.load(Ordering::Relaxed),
            place_lat_sum_us: self.place_latency_us_sum.load(Ordering::Relaxed),
            place_lat_max_us: self.place_latency_us_max.load(Ordering::Relaxed),
            place_ok_lat_sum_us: self.place_ok_latency_us_sum.load(Ordering::Relaxed),
            place_ok_lat_max_us: self.place_ok_latency_us_max.load(Ordering::Relaxed),
            cancel_lat_sum_us: self.cancel_latency_us_sum.load(Ordering::Relaxed),
            cancel_lat_max_us: self.cancel_latency_us_max.load(Ordering::Relaxed),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct MetricsSnap {
    pub(super) conn_attempted: u64,
    pub(super) conn_open: usize,
    pub(super) conn_failed: u64,
    pub(super) conn_closed: u64,
    pub(super) conn_fail_addr_unavailable: u64,
    pub(super) conn_fail_refused: u64,
    pub(super) conn_fail_timeout: u64,
    pub(super) conn_fail_auth: u64,
    pub(super) conn_fail_other: u64,
    pub(super) place_sent: u64,
    pub(super) place_ok: u64,
    pub(super) place_fail: u64,
    pub(super) cancel_sent: u64,
    pub(super) cancel_ok: u64,
    pub(super) cancel_fail: u64,
    pub(super) place_lat_sum_us: u64,
    pub(super) place_lat_max_us: u64,
    pub(super) place_ok_lat_sum_us: u64,
    pub(super) place_ok_lat_max_us: u64,
    pub(super) cancel_lat_sum_us: u64,
    pub(super) cancel_lat_max_us: u64,
}

pub(super) fn record_max(slot: &AtomicU64, v: u64) {
    let mut cur = slot.load(Ordering::Relaxed);
    while v > cur {
        match slot.compare_exchange_weak(cur, v, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(actual) => cur = actual,
        }
    }
}

pub(super) fn record_conn_error(metrics: &Metrics, err: &anyhow::Error) {
    metrics.conn_failed.fetch_add(1, Ordering::Relaxed);
    let text = err.to_string();
    if text.contains("Can't assign requested address")
        || text.contains("Cannot assign requested address")
        || text.contains("EADDRNOTAVAIL")
    {
        metrics
            .conn_fail_addr_unavailable
            .fetch_add(1, Ordering::Relaxed);
    } else if text.contains("Connection refused") || text.contains("ECONNREFUSED") {
        metrics.conn_fail_refused.fetch_add(1, Ordering::Relaxed);
    } else if text.contains("timed out") || text.contains("deadline") || text.contains("timeout") {
        metrics.conn_fail_timeout.fetch_add(1, Ordering::Relaxed);
    } else {
        metrics.conn_fail_other.fetch_add(1, Ordering::Relaxed);
    }
}

// ── Reporter ─────────────────────────────────────────────────────────────────

pub(super) async fn reporter(metrics: Arc<Metrics>, deadline: Instant) {
    let mut prev = metrics.snapshot();
    let mut last = Instant::now();
    println!(
        "{:>5} {:>7} {:>7} {:>7} {:>9} {:>8} {:>9} {:>8} {:>10} {:>10} {:>10} {:>10}",
        "t",
        "conns",
        "open",
        "failed",
        "place/s",
        "p_ok%",
        "cancel/s",
        "c_ok%",
        "p_avg_us",
        "p_max_us",
        "c_avg_us",
        "c_max_us"
    );
    let start = Instant::now();
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let now = Instant::now();
        let cur = metrics.snapshot();
        let dt = now.duration_since(last).as_secs_f64();
        last = now;

        let dpsent = cur.place_sent.saturating_sub(prev.place_sent);
        let dpok = cur.place_ok.saturating_sub(prev.place_ok);
        let dcsent = cur.cancel_sent.saturating_sub(prev.cancel_sent);
        let dcok = cur.cancel_ok.saturating_sub(prev.cancel_ok);
        let dpls = cur.place_lat_sum_us.saturating_sub(prev.place_lat_sum_us);
        let dcls = cur.cancel_lat_sum_us.saturating_sub(prev.cancel_lat_sum_us);

        let psent_rate = (dpsent as f64 / dt) as u64;
        let csent_rate = (dcsent as f64 / dt) as u64;
        let pok_pct = if dpsent > 0 {
            100.0 * dpok as f64 / dpsent as f64
        } else {
            0.0
        };
        let cok_pct = if dcsent > 0 {
            100.0 * dcok as f64 / dcsent as f64
        } else {
            0.0
        };
        let pavg = if dpsent > 0 { dpls / dpsent.max(1) } else { 0 };
        let cavg = if dcsent > 0 { dcls / dcsent.max(1) } else { 0 };

        println!(
            "{:>5}s {:>7} {:>7} {:>7} {:>9} {:>7.1}% {:>9} {:>7.1}% {:>10} {:>10} {:>10} {:>10}",
            start.elapsed().as_secs(),
            cur.conn_attempted,
            cur.conn_open,
            cur.conn_failed,
            psent_rate,
            pok_pct,
            csent_rate,
            cok_pct,
            pavg,
            cur.place_lat_max_us,
            cavg,
            cur.cancel_lat_max_us,
        );

        prev = cur;
        if Instant::now() >= deadline {
            break;
        }
    }
}
