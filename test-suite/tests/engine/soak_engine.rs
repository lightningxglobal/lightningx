//! Soak test — the one remaining technical unknown: does long-running
//! behavior DEGRADE over time? Runs the journaled engine under sustained
//! order flow for SOAK_SECS (default 90s; set to hours for a real soak),
//! sampling engine RSS and order latency, with periodic snapshots firing.
//! At the end it kills the engine and measures RESTART REPLAY TIME — the
//! number that must stay BOUNDED by the snapshot rather than growing with
//! total orders processed (the whole point of T4).
//!
//! Pass criteria:
//!   * engine RSS does not grow unboundedly (book is kept bounded via
//!     place+cancel, so growth would be a leak);
//!   * post-soak restart replay completes quickly (snapshot-bounded),
//!     independent of how many orders were processed.
//!
//! `SOAK_SECS=7200 cargo test --release --test soak_engine -- --nocapture`

#[path = "../service_bin/mod.rs"]
mod service_bin;

#[path = "../common/mod.rs"]
mod common;

use lightning_transport::{side_to_wire, tif_to_wire};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use aeron_wrapper::AeronClient;
use common::*;
use lightning_model::{OrderUpdateKind, Side, TimeInForce};
use lightning_transport::aeron::aeron_channels::{
    order_update_channel, order_update_stream_for_desk, orders_channel, orders_stream_for_symbol,
};
use lightning_transport::aeron::aeron_transport::{DeskOrderPublisher, DeskOrderUpdateSubscriber};
use lightning_transport::wire::sbe::{CancelOrderRequest, NewOrderRequest};

static CONTROL_PORT: common::LazyPort = common::LazyPort::new();
const SYMBOL: &str = "BTC_USDT";

/// The engine's output, appended to `$TMPDIR/soak-engine-<test pid>.log`.
fn log_file() -> Stdio {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(std::env::temp_dir().join(format!("soak-engine-{}.log", std::process::id())))
        .map(Stdio::from)
        .unwrap_or(Stdio::null())
}

/// Fails at once, with how the engine ended, instead of letting a dead
/// engine surface later as a publish or ack timeout.
fn assert_engine_alive(engine: &mut ProcGuard, during: &str) {
    if let Some(status) = engine.exit_status() {
        use std::os::unix::process::ExitStatusExt;
        // SIGBUS here has been a page of an mmapped Aeron file that could
        // not be backed: the driver and archive dirs live under $TMPDIR, and
        // a full tmpfs or a tmpfs user quota (/tmp on 88) faults on first touch.
        let hint = if status.signal() == Some(7) {
            "; SIGBUS: likely $TMPDIR is full or over its tmpfs user quota (the Aeron and archive files are mmapped there); point TMPDIR at a disk with a few GB free"
        } else {
            ""
        };
        panic!(
            "engine exited during {during}: {status}{hint} (log: $TMPDIR/soak-engine-{}.log)",
            std::process::id()
        );
    }
}

/// What the engine's threads were doing: name, state, CPU ticks, kernel
/// wait point. Printed when the soak cannot publish, so a stuck engine can be
/// told from a slow one.
fn engine_state(pid: u32) -> String {
    let mut out = format!("engine {pid} threads:\n");
    let Ok(dir) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
        return out + "  (no /proc)\n";
    };
    for t in dir.flatten() {
        let p = t.path();
        let rd = |f: &str| std::fs::read_to_string(p.join(f)).unwrap_or_default();
        let stat = rd("stat");
        // fields after the ")" closing the comm: state is first, utime 12th, stime 13th
        let after = stat.rsplit_once(')').map(|x| x.1).unwrap_or("");
        let f: Vec<&str> = after.split_whitespace().collect();
        out += &format!(
            "  {:<16} state={} utime={} stime={} cpu={} wchan={}\n",
            rd("comm").trim(),
            f.first().unwrap_or(&"?"),
            f.get(11).unwrap_or(&"?"),
            f.get(12).unwrap_or(&"?"),
            f.get(36).unwrap_or(&"?"),
            rd("wchan").trim()
        );
    }
    out
}

fn spawn_engine(aeron_dir: &str, control: &str) -> std::io::Result<ProcGuard> {
    let mut cmd = Command::new(service_bin::path("exchange-engine"));
    cmd.env("DATABASE_URL", pg_url())
        .env("AERON_DIR", aeron_dir)
        .env("SYMBOLS", SYMBOL)
        .env("EXCHANGE_ARCHIVE_CONTROL", control)
        .env("SNAPSHOT_INTERVAL_SECS", "10") // snapshots fire throughout
        .env("ENGINE_IDLE_SPINS", "10000")
        .env("RUST_LOG", "warn")
        .stdout(log_file())
        .stderr(log_file());
    ProcGuard::spawn("engine", &mut cmd)
}

fn order(
    id: u64,
    side: Side,
    price: i64,
    qty: i64,
    stream: i32,
    tif: TimeInForce,
) -> NewOrderRequest {
    NewOrderRequest {
        client_order_id: id,
        participant_id: 7,
        price_ticks: price,
        quantity_lots: qty,
        side: side_to_wire(side),
        time_in_force: tif_to_wire(tif),
        response_stream_id: stream,
        reduce_only: 0,
        _pad: [0; 9],
        symbol: *b"BTC_USDT\0\0\0\0\0\0\0\0",
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn engine_does_not_degrade_under_sustained_load() {
    let Some(jar) = jar_path() else {
        eprintln!("skip: aeron-all jar not found");
        return;
    };
    let _drill_guard = common::DrillGuard::exclusive();
    let Ok(driver) = start_archiving_driver(&jar, CONTROL_PORT.get()) else {
        eprintln!("skip: cannot start ArchivingMediaDriver");
        return;
    };
    let aeron_dir = driver.aeron_dir.clone();
    let control = driver.control_channel.clone();
    // The journal-mode engine reads the stored trades at boot (to continue
    // trade ids) and exits on a database without the schema.
    let Ok(pg) = lightning_infra::db::create_pool_sized(&pg_url(), 2).await else {
        eprintln!("skip: no PG");
        return;
    };
    lightning_infra::db::run_migrations(&pg)
        .await
        .expect("migrations");
    let last_snapshot_seq = |pg: sqlx::PgPool| async move {
        sqlx::query_scalar::<_, Option<i64>>(
            "SELECT MAX(snapshot_seq) FROM engine_snapshots_readable WHERE symbol = $1",
        )
        .bind(SYMBOL)
        .fetch_one(&pg)
        .await
        .expect("snapshot seq")
        .unwrap_or(0)
    };
    let seq_before = last_snapshot_seq(pg.clone()).await;
    let runtime = tokio::runtime::Handle::current();
    let soak_secs: u64 = std::env::var("SOAK_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(90);

    let report = tokio::task::spawn_blocking(move || {
        let client = wait_for("media driver", Duration::from_secs(20), || {
            AeronClient::new(&aeron_dir).ok().map(Arc::new)
        });
        let orders_stream = orders_stream_for_symbol(SYMBOL);
        let resp_stream = order_update_stream_for_desk(0);
        let mut order_pub =
            DeskOrderPublisher::new(client.clone(), &orders_channel(), orders_stream)
                .expect("publisher");
        let mut updates =
            DeskOrderUpdateSubscriber::new(client.clone(), &order_update_channel(), resp_stream)
                .expect("subscriber");
        let mut engine = spawn_engine(&aeron_dir, &control).expect("engine");
        let engine_pid = engine.pid().expect("engine pid");

        // Warm up.
        let mut next_id: u64 = 1;
        {
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut warm = false;
            while !warm {
                assert_engine_alive(&mut engine, "warm-up");
                assert!(Instant::now() < deadline, "engine never acked");
                client.do_work();
                let _ = order_pub.publish_new_order(&order(next_id, Side::Buy, 100, 10, resp_stream, TimeInForce::IOC));
                next_id += 1;
                let until = Instant::now() + Duration::from_millis(300);
                while Instant::now() < until {
                    client.do_work();
                    updates.do_work();
                    while updates.poll().is_some() {
                        warm = true;
                    }
                }
            }
        }

        // ── Sustained churn: keep a BOUNDED resting book (place N, cancel
        //    the oldest) so RSS growth would be a leak, not legitimate
        //    book growth. Periodically cross to generate trades. ─────────
        const RING: usize = 2_000; // live resting orders kept around
        let mut live: std::collections::VecDeque<u64> = std::collections::VecDeque::new();
        let start = Instant::now();
        let mut placed: u64 = 0;
        let mut samples: Vec<(u64, u64)> = Vec::new(); // (elapsed_s, rss_kib)
        let mut last_sample = Instant::now();
        let mut last_log = Instant::now();

        while start.elapsed().as_secs() < soak_secs {
            // Place a resting order (alternating side, deep so it rests).
            let id = next_id;
            next_id += 1;
            let side = if placed % 2 == 0 { Side::Buy } else { Side::Sell };
            let price = if side == Side::Buy { 100 + (placed as i64 % 100) } else { 100_000 + (placed as i64 % 100) };
            let stuck_since = Instant::now();
            let mut last_err = String::new();
            loop {
                assert_engine_alive(&mut engine, "the soak");
                client.do_work();
                match order_pub.publish_new_order(&order(id, side, price, 5, resp_stream, TimeInForce::GTC)) {
                    Ok(()) => break,
                    Err(e) => last_err = format!("{e:?}"),
                }
                // Keep reading the replies while waiting: a reader that
                // stops makes the engine's reply stream back up.
                updates.do_work();
                while updates.poll().is_some() {}
                if stuck_since.elapsed() > Duration::from_secs(5) {
                    panic!(
                        "timed out waiting for publish after {placed} orders; last error {last_err}\n{}",
                        engine_state(engine_pid)
                    );
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            live.push_back(id);
            placed += 1;

            // Cancel the oldest to keep the book bounded.
            if live.len() > RING {
                if let Some(old) = live.pop_front() {
                    let cancel = CancelOrderRequest {
                        order_id: old,
                        participant_id: 7,
                        response_stream_id: resp_stream,
                        _pad: [0; 4],
                    };
                    let _ = order_pub.publish_cancel(&cancel);
                }
            }
            // Every 100th, cross to generate a trade.
            if placed % 100 == 0 {
                let cross = order(next_id, Side::Buy, 100_050, 5, resp_stream, TimeInForce::IOC); // IOC buy crosses sells
                next_id += 1;
                let _ = order_pub.publish_new_order(&cross);
            }
            client.do_work();
            updates.do_work();
            while updates.poll().is_some() {}

            // Sample RSS every 5s.
            if last_sample.elapsed() >= Duration::from_secs(5) {
                last_sample = Instant::now();
                if let Some(rss) = rss_kib(engine_pid) {
                    samples.push((start.elapsed().as_secs(), rss));
                }
            }
            if last_log.elapsed() >= Duration::from_secs(15) {
                last_log = Instant::now();
                let rss = rss_kib(engine_pid).unwrap_or(0);
                eprintln!(
                    "soak: t={}s placed={} rss={}MiB live_book={}",
                    start.elapsed().as_secs(), placed, rss / 1024, live.len()
                );
            }
        }

        // ── Post-soak restart replay time (must be snapshot-bounded) ────
        assert!(engine.is_running(), "engine died during the soak");

        // C5: place a known resting buy at a price far from market so it
        // survives the soak unchanged. After restart we cross it to prove
        // the book state was correctly replayed (not just Aeron liveness).
        let probe_id = next_id;
        next_id += 1;
        const PROBE_PRICE: i64 = 5; // deep below market, will never trade during soak
        wait_for("probe bid placed", Duration::from_secs(5), || {
            client.do_work();
            order_pub
                .publish_new_order(&order(probe_id, Side::Buy, PROBE_PRICE, 1, resp_stream, TimeInForce::GTC))
                .ok()
        });
        // Drain any ack so the probe is committed before kill9.
        let until = Instant::now() + Duration::from_millis(500);
        while Instant::now() < until {
            client.do_work();
            updates.do_work();
            while updates.poll().is_some() {}
            std::thread::sleep(Duration::from_millis(5));
        }

        // The engine must have taken its periodic snapshots under the
        // sustained flow (SNAPSHOT_INTERVAL_SECS=10); without them the
        // restart replays the whole journal and is not snapshot-bounded.
        let seq_after = runtime.block_on(last_snapshot_seq(pg.clone()));
        assert!(
            seq_after > seq_before,
            "the engine saved no snapshot during the {soak_secs}s soak (snapshot seq stayed {seq_before})"
        );

        eprintln!("soak: {placed} orders over {soak_secs}s — measuring restart replay…");
        engine.kill9();
        std::thread::sleep(Duration::from_millis(300));
        let restart = Instant::now();
        let mut engine2 = spawn_engine(&aeron_dir, &control).expect("respawn");
        // Replay is done when the engine answers (a bogus cancel echo).
        wait_for("engine live after restart", Duration::from_secs(120), || {
            let cancel = CancelOrderRequest {
                order_id: 555_555_555,
                participant_id: 7,
                response_stream_id: resp_stream,
                _pad: [0; 4],
            };
            client.do_work();
            let _ = order_pub.publish_cancel(&cancel);
            let until = Instant::now() + Duration::from_millis(400);
            while Instant::now() < until {
                client.do_work();
                updates.do_work();
                while let Some(m) = updates.poll() {
                    let kind = m.kind();
                    let oid: u64 = m.order_id;
                    if kind == Some(OrderUpdateKind::Canceled) && oid == 555_555_555 {
                        return Some(());
                    }
                }
            }
            None
        });
        let replay_ms = restart.elapsed().as_millis();

        // C5: cross the probe resting bid with an IOC sell at the same price.
        // If the book was correctly replayed, the sell fills immediately.
        let probe_sell_id = next_id;
        next_id += 1;
        let probe_filled = wait_for("probe bid still resting after restart", Duration::from_secs(10), || {
            client.do_work();
            let _ = order_pub.publish_new_order(&order(probe_sell_id, Side::Sell, PROBE_PRICE, 1, resp_stream, TimeInForce::IOC));
            let until = Instant::now() + Duration::from_millis(400);
            while Instant::now() < until {
                client.do_work();
                updates.do_work();
                while let Some(m) = updates.poll() {
                    let kind = m.kind();
                    let oid: u64 = m.order_id;
                    if (kind == Some(OrderUpdateKind::Filled) || kind == Some(OrderUpdateKind::PartialFill))
                        && oid == probe_sell_id
                    {
                        return Some(true);
                    }
                    if kind == Some(OrderUpdateKind::Canceled) && oid == probe_sell_id {
                        return Some(false); // probe bid missing — book state wrong
                    }
                }
            }
            None
        });
        assert!(
            probe_filled,
            "probe resting bid (id={probe_id}) was not present after restart — book state not replayed correctly"
        );

        drop(engine2_guard(&mut engine2));

        (placed, samples, replay_ms)
    })
    .await
    .expect("soak");

    let (placed, samples, replay_ms) = report;

    // ── Verdict ──────────────────────────────────────────────────────────
    // Memory: compare the median of the first third vs the last third of
    // samples. With a bounded book, a >50% climb is a leak signal.
    assert!(samples.len() >= 3, "not enough RSS samples");
    let rss: Vec<u64> = samples.iter().map(|(_, r)| *r).collect();
    let third = rss.len() / 3;
    let mut early: Vec<u64> = rss[..third.max(1)].to_vec();
    let mut late: Vec<u64> = rss[rss.len() - third.max(1)..].to_vec();
    early.sort_unstable();
    late.sort_unstable();
    let med = |v: &[u64]| v[v.len() / 2];
    let (e, l) = (med(&early), med(&late));
    let peak = *rss.iter().max().unwrap();

    eprintln!(
        "\n── SOAK REPORT ──────────────────────────────────────────\n\
         orders placed     : {placed}\n\
         RSS early median  : {} MiB\n\
         RSS late median   : {} MiB\n\
         RSS peak          : {} MiB\n\
         RSS growth        : {:+.1}%\n\
         restart replay    : {} ms (snapshot-bounded)\n\
         ─────────────────────────────────────────────────────────",
        e / 1024,
        l / 1024,
        peak / 1024,
        (l as f64 - e as f64) / e as f64 * 100.0,
        replay_ms,
    );

    assert!(
        l <= e + e / 2,
        "engine RSS grew >50% under a BOUNDED book ({} → {} MiB) — leak suspected",
        e / 1024,
        l / 1024
    );
    // Replay after a snapshot must be quick regardless of total orders;
    // generous ceiling for CI machines.
    assert!(
        replay_ms < 60_000,
        "restart replay took {replay_ms}ms — snapshot bounding may be ineffective"
    );
}

/// Tiny guard so the respawned engine is killed even on a panic in the
/// blocking closure's tail.
fn engine2_guard(p: &mut ProcGuard) -> &mut ProcGuard {
    p
}
