//! How much does revaluing every holder of a symbol on each mark change (what the OMS projection
//! task does) slow the order path? Order entry calls `check_and_reserve_margin` and
//! `release_order_margin`, which take the accounts map's shared read lock; the projection takes
//! its write lock once per holder.
//!
//! Run (release, ideally with the cores pinned):
//!   HOLDERS=1000000 PASS_MS=10 SECS=5 WORKERS=4 cargo test --release -p lightning-domain \
//!     --test mark_projection_contention -- --ignored --nocapture
//! PASS_MS=0 turns the projection off; the first line it prints is the baseline.
use lightning_domain::risk::RiskEngine;
use lightning_model::Side;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const SYMBOL: [u8; 16] = *b"BTC_USDT\0\0\0\0\0\0\0\0";
const SCALE: i64 = 1_000_000;

fn env(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// Latency histogram in 1.1x buckets from 16 ns, so no allocation while measuring.
struct Histogram {
    counts: Vec<u64>,
    max: u64,
    refused: u64,
}

impl Histogram {
    fn new() -> Self { Self { counts: vec![0; 256], max: 0, refused: 0 } }
    fn bucket(ns: u64) -> usize { if ns < 16 { 0 } else { (((ns as f64 / 16.0).ln() / 1.1f64.ln()) as usize + 1).min(255) } }
    fn record(&mut self, ns: u64) { self.counts[Self::bucket(ns)] += 1; self.max = self.max.max(ns); }
    fn merge(&mut self, other: &Self) { for (a, b) in self.counts.iter_mut().zip(&other.counts) { *a += b; } self.max = self.max.max(other.max); self.refused += other.refused; }
    fn quantile(&self, q: f64) -> u64 {
    let total: u64 = self.counts.iter().sum();
        let target = (total as f64 * q).ceil() as u64;
        let mut seen = 0;
        for (i, c) in self.counts.iter().enumerate() {
            seen += c;
            if seen >= target { return if i == 0 { 16 } else { (16.0 * 1.1f64.powi(i as i32)) as u64 }; }
        }
        self.max
    }
}

#[test]
#[ignore = "benchmark; see the module comment"]
fn order_path_latency_while_the_projection_revalues_holders() {
    let holders = env("HOLDERS", 100_000) as i64;
    let pass_ms = env("PASS_MS", 10);
    let secs = env("SECS", 5);
    let workers = env("WORKERS", 4);
    // Gap between a worker's orders. 0 is a tight loop, which starves the projection's write lock and is not a real order rate.
    let pace_ns = env("PACE_NS", 10_000);
    let lazy = env("LAZY", 0) == 1;
    let engine = RiskEngine::new();
    let clock = lightning_domain::risk::mark_snapshot::MarkClock::new(Instant::now(), 100_000);
    let feed = std::sync::Arc::new(lightning_domain::risk::mark_snapshot::FeedMarks::new([(9, SYMBOL)], clock));
    if lazy {
        engine.attach_feed_marks(feed.clone()).unwrap();
        engine.enable_lazy_valuation(vec![(SYMBOL, SCALE)]);
        feed.snapshots.publish(9, Some(100_000), clock.timestamp(Instant::now()), 1);
    }
    // Users 1..=holders hold a long position; the workers place orders as the same users, so they
    // read the same shards the projection writes.
    for uid in 1..=holders {
        engine.initialize_account(uid, 1_000_000 * SCALE);
        engine.check_and_reserve_margin(uid, 1_000 * SCALE).unwrap();
        engine.on_fill(uid, SYMBOL, Side::Buy, 100_000, 10, 1_000 * SCALE, SCALE, 10, 50, 0);
    }
    engine.set_mark_price(SYMBOL, 100_000, SCALE);
    let stop = AtomicBool::new(false);
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let (passes, merged) = std::thread::scope(|scope| {
        let projection = (pass_ms > 0).then(|| {
            let (engine, feed) = (&engine, &feed);
            let stop = &stop;
            scope.spawn(move || {
                let mut passes = 0u64;
                let mut pass_total = Duration::ZERO;
                let mut pass_max = Duration::ZERO;
                let mut price = 100_000;
                while !stop.load(Ordering::Relaxed) {
                    let started = Instant::now();
                    price = if price == 100_000 { 100_010 } else { 100_000 };
                    if lazy {
                        // What the OMS's projection does for a lazy engine: record the mark; workers read the feed's slot.
                        feed.snapshots.publish(9, Some(price), clock.timestamp(Instant::now()), 1);
                        engine.set_mark_price(SYMBOL, price, SCALE);
                    } else {
                        engine.set_mark_price(SYMBOL, price, SCALE);
                    }
                    if !lazy { engine.update_external_admission(); }
                    passes += 1;
                    let took = started.elapsed();
                    pass_total += took;
                    pass_max = pass_max.max(took);
                    if let Some(rest) = Duration::from_millis(pass_ms).checked_sub(started.elapsed()) { std::thread::sleep(rest); }
                }
                (passes, pass_total, pass_max)
            })
        });
        let handles: Vec<_> = (0..workers).map(|w| {
            let engine = &engine;
            let stop = &stop;
            scope.spawn(move || {
                let mut histogram = Histogram::new();
                let mut state = 0x9E37_79B9_7F4A_7C15u64 ^ (w + 1);
                while !stop.load(Ordering::Relaxed) {
                    state ^= state << 13; state ^= state >> 7; state ^= state << 17;
                    let uid = (state % holders as u64) as i64 + 1;
                    let started = Instant::now();
                    if engine.check_and_reserve_margin(uid, 100).is_ok() {
                        engine.release_order_margin(uid, 100);
                    } else {
                        histogram.refused += 1;
                    }
                    let took = started.elapsed();
                    histogram.record(took.as_nanos() as u64);
                    while pace_ns > 0 && started.elapsed().as_nanos() < u128::from(pace_ns) { std::hint::spin_loop(); }
                }
                histogram
            })
        }).collect();
        std::thread::sleep(Duration::from_secs(secs));
        stop.store(true, Ordering::Relaxed);
        let mut merged = Histogram::new();
        for handle in handles { merged.merge(&handle.join().unwrap()); }
        (projection.map_or((0, Duration::ZERO, Duration::ZERO), |h| h.join().unwrap()), merged)
    });
    let (passes, pass_total, pass_max) = passes;
    let total: u64 = merged.counts.iter().sum();
    println!("lazy={lazy} holders={holders} pass_ms={pass_ms} workers={workers} pace_ns={pace_ns} cores={cores} passes={passes} pass_avg={:?} pass_max={pass_max:?} ops={total} refused={} \
        p50={}ns p99={}ns p99.9={}ns p99.99={}ns max={}ns",
        pass_total.checked_div(passes.max(1) as u32).unwrap_or_default(), merged.refused, merged.quantile(0.5), merged.quantile(0.99), merged.quantile(0.999), merged.quantile(0.9999), merged.max);
}
