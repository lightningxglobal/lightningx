//! Burst measurement for the symbol thread's input batch cap (4096): the
//! engine's input stays non-empty for seconds. Not a pass/fail test of
//! the cap: it prints one `BURST-RESULT` line per run for the perf
//! comparison (base vs head, same script, same env), and fails only if
//! the engine loses or repeats an order.
//!
//! Phases, one resting maker sell of MAKER_LOTS at PRICE, 1-lot IOC buys:
//! - A: warm-up, WARM_SECS at STEADY_RATE buys/s;
//! - B: burst, `BURST_SECS` (default 20) publishing as fast as the
//!   publication accepts, so the engine stays behind for the whole phase;
//! - C: STEADY_SECS at STEADY_RATE again, then the backlog drains and an
//!   IOC sweep checks the maker holds exactly MAKER_LOTS − buys.
//!
//! Per phase: buy latency (publish → its FILLED update, every 16th buy),
//! fills seen, the longest gap between depth messages. Plus the time to
//! drain the burst backlog and, in journal mode, the snapshot rows written
//! during the burst and the longest gap between them. The engine's own
//! 10 s `burst stats` lines (burst_max, batch_dur) are in its log.
//!
//! Environment:
//! - `BURST_ENGINE_BIN` (required, else skip): engine binary under test;
//! - `BURST_ORDERS_STREAM`: the engine's BTC_USDT order stream (10 for
//!   builds before the move to 10000; default: this build's);
//! - `BURST_JOURNAL=1`: ArchivingMediaDriver, journal mode, snapshot every
//!   1 s (needs an engine with order streams off the archive's stream 10);
//!   otherwise a plain MediaDriver and the PG seed;
//! - `BURST_AERON_DIR`: use an already running media driver (the perf
//!   harness's C `aeronmd`) instead of starting a Java one (not with
//!   `BURST_JOURNAL`);
//! - `BURST_ENGINE_CPUS`: `taskset -c` list for the engine. The engine
//!   inherits this process's environment (e.g. `ENGINE_MATCH_CORES`);
//! - `BURST_LABEL`: printed in the result line.
//!
//! Run: `cargo test --release --test burst_input_cap -- --ignored --nocapture`.

#[path = "../common/mod.rs"]
mod common;

use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aeron_wrapper::AeronClient;
use common::*;
use lightning_model::{OrderUpdateKind, Side, TimeInForce};
use lightning_transport::aeron::aeron_channels::{
    DEPTH_STREAM, DEPTH50_STREAM, LEVEL2_STREAM, depth_channel, order_update_channel,
    order_update_stream_for_desk, orders_channel, orders_stream_for_symbol,
};
use lightning_transport::aeron::aeron_transport::{
    DeskDepthSubscriber, DeskOrderPublisher, DeskOrderUpdateSubscriber,
};
use lightning_transport::wire::sbe::{CancelOrderRequest, NewOrderRequest};
use lightning_transport::{side_to_wire, tif_to_wire};

static CONTROL_PORT: common::LazyPort = common::LazyPort::new();
const SYMBOL: &str = "BTC_USDT";
const PRICE: i64 = 100;
const MAKER_LOTS: i64 = 1_000_000_000;
const MAKER_ID: u64 = 1_000_000_000;
const SWEEP_ID: u64 = 1_000_000_001;
/// A 1-lot bid resting far below PRICE: the engine publishes depth only
/// when the book has both sides.
const BID_ID: u64 = 1_000_000_003;
const PROBE_BASE: u64 = 2_000_000_000;
const PARTICIPANT: u64 = 9;
const WARM_SECS: u64 = 5;
const STEADY_SECS: u64 = 10;
const STEADY_RATE: u64 = 1_000;
/// Every SAMPLE_EVERY-th buy is timed.
const SAMPLE_EVERY: u64 = 16;
const MAX_SAMPLES: usize = 16_000_000;

fn order(id: u64, side: Side, qty: i64, stream: i32, tif: TimeInForce) -> NewOrderRequest {
    NewOrderRequest {
        client_order_id: id,
        participant_id: PARTICIPANT,
        price_ticks: PRICE,
        quantity_lots: qty,
        side: side_to_wire(side),
        time_in_force: tif_to_wire(tif),
        response_stream_id: stream,
        reduce_only: 0,
        _pad: [0; 9],
        symbol: *b"BTC_USDT\0\0\0\0\0\0\0\0",
    }
}

/// A plain Java MediaDriver (no archive) with the archiving driver's
/// threading settings, so journal and non-journal runs differ only in
/// the archive.
struct PlainDriver {
    child: std::process::Child,
    dir: std::path::PathBuf,
    aeron_dir: String,
}

impl Drop for PlainDriver {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn start_plain_driver(jar: &str) -> std::io::Result<PlainDriver> {
    let dir = std::env::temp_dir().join(format!("burst-driver-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let aeron_dir = dir.join("driver").to_string_lossy().into_owned();
    let child = Command::new("java")
        .args(["--add-opens", "java.base/jdk.internal.misc=ALL-UNNAMED"])
        .args(["--add-opens", "java.base/sun.nio.ch=ALL-UNNAMED"])
        .arg("-cp")
        .arg(jar)
        .arg(format!("-Daeron.dir={aeron_dir}"))
        .arg("-Daeron.threading.mode=SHARED")
        .arg("-Daeron.shared.idle.strategy=sleep-ns")
        .arg("io.aeron.driver.MediaDriver")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(PlainDriver {
        child,
        dir,
        aeron_dir,
    })
}

fn now_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_micros() as u64
}

/// p50/p99/p999/max in µs of `v` (sorted in place); zeros when empty.
fn pct(v: &mut [u64]) -> [u64; 4] {
    if v.is_empty() {
        return [0; 4];
    }
    v.sort_unstable();
    let at = |q: f64| v[((v.len() as f64 * q) as usize).min(v.len() - 1)];
    [at(0.50), at(0.99), at(0.999), v[v.len() - 1]]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "perf measurement: needs BURST_ENGINE_BIN, PG, Java; run by the perf harness"]
async fn burst_keeps_the_engine_input_non_empty() {
    let Ok(engine_bin) = std::env::var("BURST_ENGINE_BIN") else {
        eprintln!("skip: BURST_ENGINE_BIN not set");
        return;
    };
    let Some(jar) = jar_path() else {
        eprintln!("skip: aeron-all jar not found");
        return;
    };
    let Ok(pg) = lightning_infra::db::create_pool_sized(&pg_url(), 2).await else {
        eprintln!("skip: no PG");
        return;
    };
    lightning_infra::db::run_migrations(&pg)
        .await
        .expect("migrations");
    let journal = std::env::var("BURST_JOURNAL").as_deref() == Ok("1");
    let label = std::env::var("BURST_LABEL").unwrap_or_default();
    let burst_secs: u64 = std::env::var("BURST_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(20);
    let orders_stream: i32 = std::env::var("BURST_ORDERS_STREAM")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| orders_stream_for_symbol(SYMBOL));
    let engine_cpus = std::env::var("BURST_ENGINE_CPUS").ok();
    let _drill_guard = DrillGuard::exclusive();
    for table in ["engine_snapshots", "orders", "matching_events"] {
        let _ = sqlx::query(&format!("DELETE FROM {table}"))
            .execute(&pg)
            .await;
    }

    // Driver: archiving in journal mode, plain otherwise.
    let (aeron_dir, control, _archive, _plain) = if journal {
        let d = start_archiving_driver(&jar, CONTROL_PORT.get()).expect("archiving driver");
        (
            d.aeron_dir.clone(),
            Some(d.control_channel.clone()),
            Some(d),
            None,
        )
    } else if let Ok(dir) = std::env::var("BURST_AERON_DIR") {
        (dir, None, None, None)
    } else {
        let d = start_plain_driver(&jar).expect("media driver");
        (d.aeron_dir.clone(), None, None, Some(d))
    };
    let log_path = std::env::temp_dir().join(format!("burst-engine-{}.log", std::process::id()));
    let log = || {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .map(Stdio::from)
            .expect("log")
    };
    let mut cmd = match &engine_cpus {
        Some(cpus) => {
            let mut c = Command::new("taskset");
            c.args(["-c", cpus, &engine_bin]);
            c
        }
        None => Command::new(&engine_bin),
    };
    cmd.env("DATABASE_URL", pg_url())
        .env("AERON_DIR", &aeron_dir)
        .env("SYMBOLS", SYMBOL)
        .env("RUST_LOG", "warn,exchange_engine=info")
        .env_remove("ENGINE_IDLE_SPINS")
        .stdout(log())
        .stderr(log());
    if let Some(control) = &control {
        cmd.env("EXCHANGE_ARCHIVE_CONTROL", control)
            .env("SNAPSHOT_INTERVAL_SECS", "1");
    }

    let resp = order_update_stream_for_desk(0);
    let client = wait_for("media driver", Duration::from_secs(20), || {
        AeronClient::new(&aeron_dir).ok().map(Arc::new)
    });
    // One Aeron client. Its conductor (do_work) must only ever run on one
    // thread at a time (two threads at once segfaulted on 88), and a second
    // client slowed the engine to seconds per batch: the publication and
    // subscriptions are made here, then only the consumer thread runs
    // do_work and the publisher thread only offers.
    let mut order_pub = DeskOrderPublisher::new(client.clone(), &orders_channel(), orders_stream)
        .expect("publisher");
    let mut updates = DeskOrderUpdateSubscriber::new(client.clone(), &order_update_channel(), resp)
        .expect("updates");
    // BURST_DEPTH=0: no depth subscriber (the engine's depth publication
    // then has no subscriber and never back-pressures).
    let mut depth = (std::env::var("BURST_DEPTH").as_deref() != Ok("0")).then(|| {
        DeskDepthSubscriber::new(
            client.clone(),
            &depth_channel(),
            DEPTH_STREAM,
            DEPTH50_STREAM,
            LEVEL2_STREAM,
        )
        .expect("depth")
    });
    let mut engine = ProcGuard::spawn("engine", &mut cmd).expect("engine");

    // Shared between the publishing thread and the consuming thread.
    let send_us: Arc<Vec<AtomicU64>> =
        Arc::new((0..MAX_SAMPLES).map(|_| AtomicU64::new(0)).collect());
    let phase = Arc::new(AtomicU8::new(0)); // 0 boot, 1 A, 2 B, 3 C, 4 drain
    let fills = Arc::new(AtomicU64::new(0));
    let probe_seen = Arc::new(AtomicU64::new(0));
    let sweep_filled = Arc::new(AtomicU64::new(u64::MAX));
    let stop = Arc::new(AtomicBool::new(false));
    // Set at the end of B: buys published so far and when B ended (µs);
    // the consumer records when its fill count first reaches them.
    let b_end = Arc::new((AtomicU64::new(0), AtomicU64::new(0)));

    // Consumer: order updates and depth, per phase.
    let consumer = {
        let (client, send_us, phase, fills, probe_seen, sweep_filled, stop, b_end) = (
            client.clone(),
            send_us.clone(),
            phase.clone(),
            fills.clone(),
            probe_seen.clone(),
            sweep_filled.clone(),
            stop.clone(),
            b_end.clone(),
        );
        std::thread::spawn(move || {
            let mut lat: [Vec<u64>; 5] = Default::default();
            let mut fills_by_phase = [0u64; 5];
            let mut depth_gap_us = [0u64; 5];
            let mut depth_msgs = [0u64; 5];
            let mut last_depth: Option<u64> = None;
            let mut drain_ms: Option<u64> = None;
            let mut unit: Option<f64> = None;
            let mut sweep_qty = 0.0f64;
            let mut c_worst: (u64, i64) = (0, 0);
            while !stop.load(Ordering::Relaxed) {
                client.do_work();
                updates.do_work();
                let p = phase.load(Ordering::Relaxed) as usize;
                // Bounded per pass, so depth is polled during the burst too
                // (an unpolled depth subscription back-pressures the engine).
                for _ in 0..4096 {
                    let Some(m) = updates.poll() else { break };
                    let cid: u64 = m.client_order_id;
                    let oid: u64 = m.order_id;
                    let kind = m.kind();
                    if kind == Some(OrderUpdateKind::Canceled) && oid >= PROBE_BASE {
                        probe_seen.fetch_max(oid, Ordering::Relaxed);
                        continue;
                    }
                    // Executions carry the taker's client id in order_id and
                    // the quantity in engine units: one lot is what a 1-lot
                    // buy executes. The sweep ends with its first other update.
                    if kind == Some(OrderUpdateKind::TakerExecution) {
                        let qty: f64 = m.fill_qty;
                        if oid == SWEEP_ID {
                            sweep_qty += qty;
                        } else if unit.is_none() {
                            unit = Some(qty);
                        }
                        continue;
                    }
                    if cid == SWEEP_ID {
                        let lots =
                            (sweep_qty / unit.expect("a buy executed before the sweep")).round();
                        sweep_filled.store(lots as u64, Ordering::Relaxed);
                        continue;
                    }
                    if cid >= MAKER_ID || kind != Some(OrderUpdateKind::Filled) {
                        continue;
                    }
                    let filled = fills.fetch_add(1, Ordering::Relaxed) + 1;
                    fills_by_phase[p] += 1;
                    let target = b_end.0.load(Ordering::Relaxed);
                    if drain_ms.is_none() && target != 0 && filled >= target {
                        drain_ms =
                            Some(now_us().saturating_sub(b_end.1.load(Ordering::Relaxed)) / 1000);
                    }
                    if cid % SAMPLE_EVERY == 0 && ((cid / SAMPLE_EVERY) as usize) < MAX_SAMPLES {
                        let sent =
                            send_us[(cid / SAMPLE_EVERY) as usize].swap(0, Ordering::Relaxed);
                        if sent != 0 {
                            // Phase of the send: stored in the low 3 bits.
                            let sp = (sent & 7) as usize;
                            let l = now_us().saturating_sub(sent >> 3);
                            lat[sp].push(l);
                            // The slowest phase-C order, and when it was sent
                            // relative to the end of the burst.
                            if sp == 3 && l > c_worst.0 {
                                c_worst = (
                                    l,
                                    (sent >> 3) as i64 - b_end.1.load(Ordering::Relaxed) as i64,
                                );
                            }
                        }
                    }
                }
                while depth.as_mut().is_some_and(|d| d.poll().is_some()) {
                    let t = now_us();
                    if let Some(prev) = last_depth {
                        depth_gap_us[p] = depth_gap_us[p].max(t - prev);
                    }
                    last_depth = Some(t);
                    depth_msgs[p] += 1;
                }
            }
            let pcts: Vec<[u64; 4]> = lat.iter_mut().map(|v| pct(v)).collect();
            (
                pcts,
                fills_by_phase,
                depth_gap_us,
                depth_msgs,
                drain_ms,
                c_worst,
            )
        })
    };

    // Publisher (this thread, blocking).
    let boot_log = log_path.clone();
    let publish = tokio::task::spawn_blocking({
        let (send_us, phase, fills, probe_seen, sweep_filled, b_end) = (
            send_us.clone(),
            phase.clone(),
            fills.clone(),
            probe_seen.clone(),
            sweep_filled.clone(),
            b_end.clone(),
        );
        move || {
            // Live: a cancel of an unknown id is echoed as CANCELED.
            let mut probe = PROBE_BASE;
            wait_for("engine live", Duration::from_secs(60), || {
                if let Some(status) = engine.exit_status() {
                    panic!(
                        "engine exited during boot: {status} (log {})",
                        boot_log.display()
                    );
                }
                probe += 1;
                let _ = order_pub.publish_cancel(&CancelOrderRequest {
                    order_id: probe,
                    participant_id: PARTICIPANT,
                    response_stream_id: resp,
                    _pad: [0; 4],
                });
                std::thread::sleep(Duration::from_millis(300));
                (probe_seen.load(Ordering::Relaxed) >= PROBE_BASE).then_some(())
            });
            wait_for("publish maker", Duration::from_secs(5), || {
                order_pub
                    .publish_new_order(&order(
                        MAKER_ID,
                        Side::Sell,
                        MAKER_LOTS,
                        resp,
                        TimeInForce::GTC,
                    ))
                    .ok()
            });
            wait_for("publish bid", Duration::from_secs(5), || {
                let mut bid = order(BID_ID, Side::Buy, 1, resp, TimeInForce::GTC);
                bid.price_ticks = PRICE / 2;
                order_pub.publish_new_order(&bid).ok()
            });
            let next_cid = std::cell::Cell::new(1u64);
            let mut buy = |order_pub: &mut DeskOrderPublisher, p: u8| -> bool {
                let cid = next_cid.get();
                if order_pub
                    .publish_new_order(&order(cid, Side::Buy, 1, resp, TimeInForce::IOC))
                    .is_err()
                {
                    return false;
                }
                if cid % SAMPLE_EVERY == 0 && ((cid / SAMPLE_EVERY) as usize) < MAX_SAMPLES {
                    send_us[(cid / SAMPLE_EVERY) as usize]
                        .store((now_us() << 3) | p as u64, Ordering::Relaxed);
                }
                next_cid.set(cid + 1);
                true
            };
            let steady = |order_pub: &mut DeskOrderPublisher,
                          buy: &mut dyn FnMut(&mut DeskOrderPublisher, u8) -> bool,
                          p: u8,
                          secs: u64| {
                let start = Instant::now();
                let mut sent = 0u64;
                while start.elapsed() < Duration::from_secs(secs) {
                    let due = start.elapsed().as_micros() as u64 * STEADY_RATE / 1_000_000;
                    while sent < due {
                        if buy(order_pub, p) {
                            sent += 1;
                        } else {
                        }
                    }
                }
            };
            phase.store(1, Ordering::Relaxed);
            steady(&mut order_pub, &mut buy, 1, WARM_SECS);
            phase.store(2, Ordering::Relaxed);
            let b_start_us = now_us();
            let b = Instant::now();
            while b.elapsed() < Duration::from_secs(burst_secs) {
                for _ in 0..64 {
                    buy(&mut order_pub, 2);
                }
            }
            let b_end_us = now_us();
            let buys_at_b_end = next_cid.get() - 1;
            b_end.1.store(b_end_us, Ordering::Relaxed);
            b_end.0.store(buys_at_b_end, Ordering::Relaxed);
            phase.store(3, Ordering::Relaxed);
            steady(&mut order_pub, &mut buy, 3, STEADY_SECS);
            let buys = next_cid.get() - 1;
            phase.store(4, Ordering::Relaxed);
            wait_for("all buys filled", Duration::from_secs(300), || {
                std::thread::sleep(Duration::from_millis(1));
                (fills.load(Ordering::Relaxed) >= buys).then_some(())
            });
            wait_for("publish sweep", Duration::from_secs(30), || {
                order_pub
                    .publish_new_order(&order(
                        SWEEP_ID,
                        Side::Buy,
                        MAKER_LOTS,
                        resp,
                        TimeInForce::IOC,
                    ))
                    .ok()
            });
            let swept = wait_for("sweep result", Duration::from_secs(30), || {
                std::thread::sleep(Duration::from_millis(5));
                let s = sweep_filled.load(Ordering::Relaxed);
                (s != u64::MAX).then_some(s)
            });
            (buys, buys_at_b_end, swept, b_start_us, b_end_us)
        }
    });
    let (buys, buys_at_b_end, swept, b_start_us, b_end_us) = publish.await.expect("publisher");
    stop.store(true, Ordering::Relaxed);
    let (pcts, fills_by_phase, depth_gap_us, depth_msgs, drain_ms, c_worst) =
        consumer.join().expect("consumer");

    // Snapshots saved during B, and the longest gap between them, from the
    // engine's "snapshot saved" log lines: the engine keeps only the last
    // three rows in PG, so the table cannot tell.
    let snaps: Vec<i64> = std::fs::read_to_string(&log_path)
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains("snapshot saved"))
        .filter_map(|l| {
            // "2026-12-07T05:39:40.136656Z" (27 bytes, after colour codes).
            let end = l.find("Z\x1b").or_else(|| l.find("Z "))?;
            let ts = l.get(end.checked_sub(26)?..=end)?;
            chrono::DateTime::parse_from_rfc3339(ts)
                .ok()
                .map(|t| t.timestamp_micros())
        })
        .collect();
    let in_b: Vec<i64> = snaps
        .into_iter()
        .filter(|t| *t >= b_start_us as i64 && *t <= b_end_us as i64)
        .collect();
    let snap_gap_ms = {
        let mut edges = vec![b_start_us as i64];
        edges.extend(&in_b);
        edges.push(b_end_us as i64);
        edges.windows(2).map(|w| w[1] - w[0]).max().unwrap_or(0) / 1000
    };

    println!(
        "BURST-RESULT {}",
        serde_json::json!({
            "label": label,
            "journal": journal,
            "burst_secs": burst_secs,
            "buys": buys,
            "buys_in_burst_published": buys_at_b_end,
            "lat_us_p50_p99_p999_max": { "A": pcts[1], "B": pcts[2], "C": pcts[3] },
            "fills": { "A": fills_by_phase[1], "B": fills_by_phase[2], "C": fills_by_phase[3], "drain": fills_by_phase[4] },
            "depth_max_gap_ms": { "A": depth_gap_us[1] / 1000, "B": depth_gap_us[2] / 1000, "C": depth_gap_us[3] / 1000 },
            "depth_msgs": { "A": depth_msgs[1], "B": depth_msgs[2], "C": depth_msgs[3] },
            "snapshots_in_burst": in_b.len(),
            "snapshot_max_gap_in_burst_ms": snap_gap_ms,
            "drain_ms_after_burst": drain_ms,
            "c_worst_us_and_sent_us_after_burst": [c_worst.0, c_worst.1],
            "engine_log": log_path.display().to_string(),
        })
    );
    assert_eq!(
        swept,
        MAKER_LOTS as u64 - buys,
        "maker left after {buys} 1-lot buys"
    );
}
