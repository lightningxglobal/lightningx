//! Journal-mode restart after snapshots taken UNDER LOAD applies every
//! order exactly once: nothing the snapshot already holds runs again, and
//! nothing after it is skipped.
//!
//! A snapshot is tagged with a journal position, and the restart replays
//! the journal from that position. The tag must be the end of the last
//! frame the engine APPLIED. Under sustained flow the archive's recorded
//! position runs ahead of the engine; a snapshot tagged with it claims
//! frames it does not hold, and the restart either refuses ("live join …
//! is before replay start") or loses those frames.
//!
//! Flow: one resting maker sell of MAKER_LOTS at PRICE, then a nonstop
//! stream of 1-lot IOC buys at PRICE. Each buy takes exactly one lot from
//! the maker, so after the last restart the maker must hold exactly
//! MAKER_LOTS − (buys published). The engine is SIGKILLed several times,
//! each time after snapshots (anywhere in the stream, right after a
//! snapshot row is written, and right before the next); the stream keeps going
//! while it is down and while it boots. A final IOC sweep measures what
//! is left of the maker: more means buys were skipped, less means buys
//! ran twice.
//!
//! The second test pins that a snapshot row written by an engine that
//! tagged with the archive's recorded position (position_kind 0) is never
//! loaded.

#[path = "../service_bin/mod.rs"]
mod service_bin;

#[path = "../common/mod.rs"]
mod common;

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
use lightning_transport::{OrderUpdateMsg, side_to_wire, tif_to_wire};

const SYMBOL: &str = "BTC_USDT";
const PRICE: i64 = 100;
const MAKER_LOTS: i64 = 50_000_000;
const MAKER_ID: u64 = 1_000_000_000;
const SWEEP_ID: u64 = 1_000_000_001;
const UNIT_ID: u64 = 1_000_000_002;
const RESTARTS: usize = 3;
/// How long a single publish may wait. After a SIGKILL the dead engine's
/// subscription holds the publication limit until the driver times its
/// client out (10 s), so this must be longer than that.
const PUBLISH_WAIT: Duration = Duration::from_secs(30);

/// Where each restart's SIGKILL lands relative to the snapshot's PG
/// write (one snapshot per second): anywhere in the stream, as soon as a
/// new row is visible, and ~20 ms before the next row is due. The last
/// two are as close as a test can aim from outside the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KillAt {
    MidStream,
    JustAfterRow,
    JustBeforeRow,
}
const KILL_POINTS: [KillAt; RESTARTS] = [
    KillAt::MidStream,
    KillAt::JustAfterRow,
    KillAt::JustBeforeRow,
];

/// The engine's output, appended to `$TMPDIR/snappos-engine-<test pid>.log`.
fn log_file() -> Stdio {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(std::env::temp_dir().join(format!("snappos-engine-{}.log", std::process::id())))
        .map(Stdio::from)
        .unwrap_or(Stdio::null())
}

fn spawn_engine(aeron_dir: &str, control: &str) -> std::io::Result<ProcGuard> {
    let mut cmd = Command::new(service_bin::path("exchange-engine"));
    cmd.env("DATABASE_URL", pg_url())
        .env("AERON_DIR", aeron_dir)
        .env("SYMBOLS", SYMBOL)
        .env("EXCHANGE_ARCHIVE_CONTROL", control)
        .env("SNAPSHOT_INTERVAL_SECS", "1")
        .env("ENGINE_IDLE_SPINS", "10000")
        .env("RUST_LOG", "warn,exchange_engine=info")
        .stdout(log_file())
        .stderr(log_file());
    ProcGuard::spawn("engine", &mut cmd)
}

fn order(id: u64, side: Side, qty: i64, stream: i32, tif: TimeInForce) -> NewOrderRequest {
    NewOrderRequest {
        client_order_id: id,
        participant_id: 9,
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

fn assert_alive(engine: &mut ProcGuard, during: &str) {
    if let Some(status) = engine.exit_status() {
        panic!(
            "engine exited during {during}: {status} (log: $TMPDIR/snappos-engine-{}.log)",
            std::process::id()
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_after_snapshots_under_load_applies_every_order_once() {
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
    let _drill_guard = DrillGuard::acquire();
    let Ok(driver) = start_archiving_driver(&jar, free_port()) else {
        eprintln!("skip: cannot start ArchivingMediaDriver");
        return;
    };
    let aeron_dir = driver.aeron_dir.clone();
    let control = driver.control_channel.clone();
    sqlx::query("DELETE FROM engine_snapshots WHERE instrument_id = instrument_id_of($1)")
        .bind(SYMBOL)
        .execute(&pg)
        .await
        .expect("clear snapshots");
    let last_seq = |pg: sqlx::PgPool| async move {
        sqlx::query_scalar::<_, Option<i64>>(
            "SELECT MAX(snapshot_seq) FROM engine_snapshots_readable WHERE symbol = $1",
        )
        .bind(SYMBOL)
        .fetch_one(&pg)
        .await
        .expect("snapshot seq")
        .unwrap_or(0)
    };
    let runtime = tokio::runtime::Handle::current();
    let flow_pg = pg.clone();

    let (buys, swept) = tokio::task::spawn_blocking(move || {
        let client = wait_for("media driver", Duration::from_secs(20), || {
            AeronClient::new(&aeron_dir).ok().map(Arc::new)
        });
        let resp = order_update_stream_for_desk(0);
        let mut order_pub = DeskOrderPublisher::new(
            client.clone(),
            &orders_channel(),
            orders_stream_for_symbol(SYMBOL),
        )
        .expect("publisher");
        let mut updates =
            DeskOrderUpdateSubscriber::new(client.clone(), &order_update_channel(), resp)
                .expect("subscriber");
        let mut engine = spawn_engine(&aeron_dir, &control).expect("engine");

        // Probe: a cancel of an unknown id is echoed as CANCELED once the
        // engine is live. Each probe has its own id.
        let mut probe_id: u64 = 2_000_000_000;
        // Whether the probe went out (the publication may be at its limit).
        let send_probe = |order_pub: &mut DeskOrderPublisher, id: u64| {
            let cancel = CancelOrderRequest {
                order_id: id,
                participant_id: 9,
                response_stream_id: resp,
                _pad: [0; 4],
            };
            order_pub.publish_cancel(&cancel).is_ok()
        };
        let is_probe_echo = |m: &OrderUpdateMsg, probe: u64| {
            let oid: u64 = m.order_id;
            m.kind() == Some(OrderUpdateKind::Canceled) && oid >= 2_000_000_000 && oid <= probe
        };

        wait_for("engine live", Duration::from_secs(60), || {
            assert_alive(&mut engine, "boot");
            probe_id += 1;
            client.do_work();
            let _ = send_probe(&mut order_pub, probe_id);
            let until = Instant::now() + Duration::from_millis(300);
            while Instant::now() < until {
                client.do_work();
                updates.do_work();
                while let Some(m) = updates.poll() {
                    if is_probe_echo(&m, probe_id) {
                        return Some(());
                    }
                }
            }
            None
        });
        wait_for("publish maker", Duration::from_secs(5), || {
            client.do_work();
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

        // One 1-lot IOC buy per call while it publishes; returns whether
        // it went out (back-pressure is normal while the engine is down).
        let mut next_buy: u64 = 1;
        let mut buys: i64 = 0;
        let mut buy = |order_pub: &mut DeskOrderPublisher, buys: &mut i64| {
            if order_pub
                .publish_new_order(&order(next_buy, Side::Buy, 1, resp, TimeInForce::IOC))
                .is_ok()
            {
                next_buy += 1;
                *buys += 1;
            }
        };

        for round in 0..=RESTARTS {
            // Stream until at least two snapshots were saved under the flow.
            let seq_at_start = runtime.block_on(last_seq(flow_pg.clone()));
            let started = Instant::now();
            let mut last_check = Instant::now();
            loop {
                client.do_work();
                for _ in 0..64 {
                    buy(&mut order_pub, &mut buys);
                }
                updates.do_work();
                while updates.poll().is_some() {}
                if last_check.elapsed() >= Duration::from_millis(250) {
                    last_check = Instant::now();
                    assert_alive(&mut engine, "the flow");
                    if runtime.block_on(last_seq(flow_pg.clone())) >= seq_at_start + 2 {
                        break;
                    }
                    assert!(
                        started.elapsed() < Duration::from_secs(60),
                        "round {round}: no two snapshots within 60 s under the flow"
                    );
                }
            }
            eprintln!("round {round}: {buys} buys published, snapshots taken");
            if round == RESTARTS {
                break;
            }

            // Where the kill lands relative to the snapshot's PG write,
            // streaming all the while. The snapshot interval is 1 s.
            let kill_at = KILL_POINTS[round];
            match kill_at {
                KillAt::MidStream => {}
                KillAt::JustAfterRow | KillAt::JustBeforeRow => {
                    // Poll the snapshot seq every ~2 ms until a new row
                    // lands; "after" kills at once, "before" kills just
                    // before the next row is due.
                    let seq = runtime.block_on(last_seq(flow_pg.clone()));
                    let mut last_poll = Instant::now();
                    loop {
                        client.do_work();
                        for _ in 0..16 {
                            buy(&mut order_pub, &mut buys);
                        }
                        updates.do_work();
                        while updates.poll().is_some() {}
                        if last_poll.elapsed() >= Duration::from_millis(2) {
                            last_poll = Instant::now();
                            if runtime.block_on(last_seq(flow_pg.clone())) > seq {
                                break;
                            }
                        }
                    }
                    if kill_at == KillAt::JustBeforeRow {
                        let row = Instant::now();
                        while row.elapsed() < Duration::from_millis(980) {
                            client.do_work();
                            buy(&mut order_pub, &mut buys);
                            updates.do_work();
                            while updates.poll().is_some() {}
                        }
                    }
                }
            }
            eprintln!("round {round}: kill {kill_at:?}");

            // Kill, keep streaming while it is down and booting.
            engine.kill9();
            let down = Instant::now();
            while down.elapsed() < Duration::from_millis(300) {
                client.do_work();
                buy(&mut order_pub, &mut buys);
                updates.do_work();
                while updates.poll().is_some() {}
            }
            engine = spawn_engine(&aeron_dir, &control).expect("respawn");
            let boot = Instant::now();
            let mut last_probe = Instant::now() - Duration::from_secs(1);
            // A probe that has not gone out yet holds the buys back: the
            // buy stream keeps the publication at its limit, so a probe
            // tried only now and then would rarely get through.
            let mut probe_pending = false;
            'live: loop {
                assert!(
                    boot.elapsed() < Duration::from_secs(120),
                    "round {round}: engine not live after restart"
                );
                if last_probe.elapsed() >= Duration::from_millis(200) {
                    last_probe = Instant::now();
                    assert_alive(&mut engine, "the restart");
                    probe_id += 1;
                    probe_pending = true;
                }
                client.do_work();
                if probe_pending {
                    probe_pending = !send_probe(&mut order_pub, probe_id);
                } else {
                    buy(&mut order_pub, &mut buys);
                }
                updates.do_work();
                while let Some(m) = updates.poll() {
                    if is_probe_echo(&m, probe_id) {
                        break 'live;
                    }
                }
            }
            eprintln!(
                "round {round}: live again {} ms after the restart",
                boot.elapsed().as_millis()
            );
        }

        // One more 1-lot buy with a known id: its execution gives the
        // quantity of one lot as the engine reports it.
        wait_for("publish unit buy", PUBLISH_WAIT, || {
            client.do_work();
            order_pub
                .publish_new_order(&order(UNIT_ID, Side::Buy, 1, resp, TimeInForce::IOC))
                .ok()
        });
        buys += 1;
        let unit = wait_for("unit buy executes", Duration::from_secs(30), || {
            client.do_work();
            updates.do_work();
            while let Some(m) = updates.poll() {
                let (oid, qty) = (m.order_id, m.fill_qty);
                if m.kind() == Some(OrderUpdateKind::TakerExecution) && oid == UNIT_ID {
                    return Some(qty);
                }
            }
            None
        });

        // Sweep what is left of the maker; sum the sweep's executions.
        wait_for("publish sweep", PUBLISH_WAIT, || {
            client.do_work();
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
        let mut swept_qty = 0.0f64;
        wait_for("sweep finishes", Duration::from_secs(30), || {
            client.do_work();
            updates.do_work();
            while let Some(m) = updates.poll() {
                let (oid, coid, qty) = (m.order_id, m.client_order_id, m.fill_qty);
                if m.kind() == Some(OrderUpdateKind::TakerExecution) {
                    if oid == SWEEP_ID {
                        swept_qty += qty;
                    }
                } else if coid == SWEEP_ID {
                    return Some(());
                }
            }
            None
        });
        drop(engine);
        (buys, (swept_qty / unit).round() as i64)
    })
    .await
    .expect("drill");

    let expected = MAKER_LOTS - buys;
    assert_eq!(
        swept,
        expected,
        "maker remainder after {RESTARTS} restarts: {} lots {} (published {buys} 1-lot buys)",
        (swept - expected).abs(),
        if swept > expected {
            "too many: buys were skipped"
        } else {
            "too few: buys ran twice"
        },
    );
    sqlx::query("DELETE FROM engine_snapshots WHERE instrument_id = instrument_id_of($1)")
        .bind(SYMBOL)
        .execute(&pg)
        .await
        .expect("clear snapshots");
}

#[tokio::test]
async fn a_snapshot_tagged_with_the_archive_position_is_never_loaded() {
    let Ok(pg) = lightning_infra::db::create_pool_sized(&pg_url(), 2).await else {
        eprintln!("skip: no PG");
        return;
    };
    lightning_infra::db::run_migrations(&pg)
        .await
        .expect("migrations");
    const SYM: &str = "SNAPPOSKIND_USDT";
    lightning_infra::db::register_instrument(&pg, SYM).await.expect("register symbol");
    sqlx::query("DELETE FROM engine_snapshots WHERE instrument_id = instrument_id_of($1)")
        .bind(SYM)
        .execute(&pg)
        .await
        .expect("clear");
    let snap = lightning_matching_core::engine::EngineSnapshot {
        orders: Vec::new(),
        next_order_id: 7,
        trade_sequence: 3,
    };
    use lightning_matching_core::recovery::engine_snapshot::{load_latest, save};
    save(&pg, SYM, &snap, 4, 1_000).await.expect("save");
    let (_, rec, pos) = load_latest(&pg, SYM)
        .await
        .expect("load")
        .expect("the applied-position row loads");
    assert_eq!((rec, pos), (4, 1_000));

    // A newer row as an engine before position_kind writes it: the column
    // takes its default, 0 (archive recorded position).
    sqlx::query(
        "INSERT INTO engine_snapshots
            (instrument_id, snapshot_seq, journal_recording_id, journal_position, order_count, payload)
         VALUES (instrument_id_of($1), 99, 4, 2000, 0, $2)",
    )
    .bind(SYM)
    .bind(lightning_matching_core::recovery::engine_snapshot::serialize(&snap))
    .execute(&pg)
    .await
    .expect("insert an old-style row");
    let (_, rec, pos) = load_latest(&pg, SYM)
        .await
        .expect("load")
        .expect("the older applied-position row");
    assert_eq!(
        (rec, pos),
        (4, 1_000),
        "the archive-position row must be skipped"
    );

    sqlx::query("DELETE FROM engine_snapshots WHERE instrument_id = instrument_id_of($1)")
        .bind(SYM)
        .execute(&pg)
        .await
        .expect("clear");
}
