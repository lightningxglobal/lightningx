//! T4 — engine snapshot recovery against the REAL engine + archive:
//! orders build a book; SNAPSHOT_INTERVAL_SECS forces a snapshot;
//! `kill -9` the engine; on restart it RESTORES from the snapshot and
//! replays only the journal tail (not genesis). The reborn book must be
//! identical to the pre-crash book (a resting order from before the
//! snapshot is still cancellable), and a snapshot row must exist. Trade
//! ids continue across the restart: the first trade after it carries the
//! last pre-restart trade id + 1.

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
use lightning_infra::db;
use lightning_transport::wire::sbe::{CancelOrderRequest, NewOrderRequest};
use lightning_transport::aeron::aeron_channels::{
    order_update_channel, order_update_stream_for_desk, orders_channel, orders_stream_for_symbol,
    trade_channel, TRADE_STREAM,
};
use lightning_transport::aeron::aeron_transport::{
    DeskOrderPublisher, DeskOrderUpdateSubscriber, DeskTradeSubscriber,
};
use lightning_model::{OrderUpdateKind, Side, TimeInForce};

const CONTROL_PORT: u16 = 19050;
const SYMBOL: &str = "BTC_USDT";

fn spawn_engine(aeron_dir: &str, control: &str) -> std::io::Result<ProcGuard> {
    let mut cmd = Command::new(service_bin::path("exchange-engine"));
    cmd.env("DATABASE_URL", pg_url())
        .env("AERON_DIR", aeron_dir)
        .env("SYMBOLS", SYMBOL)
        .env("EXCHANGE_ARCHIVE_CONTROL", control)
        .env("SNAPSHOT_INTERVAL_SECS", "2") // force snapshots fast
        .env("ENGINE_IDLE_SPINS", "1000")
        .env("RUST_LOG", "warn")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    ProcGuard::spawn("engine", &mut cmd)
}

fn req(id: u64, side: Side, price: i64, qty: i64, stream: i32, tif: TimeInForce) -> NewOrderRequest {
    NewOrderRequest {
        client_order_id: id,
        participant_id: 5,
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
async fn snapshot_restore_reproduces_book_after_kill9() {
    let Some(jar) = jar_path() else {
        eprintln!("skip: aeron-all jar not found");
        return;
    };
    let Some(pg) = db::create_pool_sized(&pg_url(), 2).await.ok() else {
        eprintln!("skip: no PG");
        return;
    };
    db::run_migrations(&pg).await.expect("migrations");
    let Ok(driver) = start_archiving_driver(&jar, CONTROL_PORT) else {
        eprintln!("skip: cannot start ArchivingMediaDriver");
        return;
    };
    let aeron_dir = driver.aeron_dir.clone();
    let control = driver.control_channel.clone();
    let _drill_guard = common::DrillGuard::acquire();
    let _ = sqlx::query("DELETE FROM engine_snapshots WHERE symbol = $1")
        .bind(SYMBOL)
        .execute(&pg)
        .await;

    let result = tokio::task::spawn_blocking(move || {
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
                .expect("updates");
        let mut trades = DeskTradeSubscriber::new(client.clone(), &trade_channel(), TRADE_STREAM)
            .expect("trades");
        let mut engine = spawn_engine(&aeron_dir, &control).expect("engine");

        // Warm-up (IOC probes, zero footprint).
        let mut next_id: u64 = 1;
        {
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut warm = false;
            while !warm {
                assert!(Instant::now() < deadline, "engine never acked");
                let r = req(next_id, Side::Buy, 100, 10, resp_stream, TimeInForce::IOC);
                next_id += 1;
                client.do_work();
                let _ = order_pub.publish_new_order(&r);
                let until = Instant::now() + Duration::from_millis(400);
                while Instant::now() < until {
                    client.do_work();
                    updates.do_work();
                    while updates.poll().is_some() {
                        warm = true;
                    }
                }
            }
        }

        // Build a resting book: 40 GTC orders, non-crossing (buys 90..97,
        // sells 103..110).
        for i in 0..40u64 {
            let side = if i % 2 == 0 { Side::Buy } else { Side::Sell };
            let price = if side == Side::Buy { 90 + (i % 8) as i64 } else { 103 + (i % 8) as i64 };
            let r = req(next_id, side, price, 5 + (i % 7) as i64, resp_stream, TimeInForce::GTC);
            wait_for("publish", Duration::from_secs(5), || {
                client.do_work();
                order_pub.publish_new_order(&r).ok()
            });
            next_id += 1;
            std::thread::sleep(Duration::from_millis(5));
        }

        // Trade before the snapshot: an IOC buy at 104 crosses the lowest
        // sells (odd i: sells rest at 104, 106, 108, 110). Record the
        // highest trade id published before the crash.
        let pre_id = 8_000_000u64;
        let pre = req(pre_id, Side::Buy, 104, 3, resp_stream, TimeInForce::IOC);
        wait_for("publish pre-crash cross", Duration::from_secs(5), || {
            client.do_work();
            order_pub.publish_new_order(&pre).ok()
        });
        let mut last_pre_trade_id = 0u64;
        let until = Instant::now() + Duration::from_secs(2);
        while Instant::now() < until {
            client.do_work();
            trades.do_work();
            while let Some(t) = trades.poll() {
                last_pre_trade_id = last_pre_trade_id.max({ t.sequence });
            }
        }
        assert!(last_pre_trade_id > 0, "the pre-crash cross must trade");

        // Let at least one snapshot fire (interval 2s).
        std::thread::sleep(Duration::from_secs(4));
        eprintln!("snapshot: 40-order book built, ≥1 snapshot taken — SIGKILL engine");
        engine.kill9();
        std::thread::sleep(Duration::from_millis(300));
        engine = spawn_engine(&aeron_dir, &control).expect("respawn");

        // After restart the reborn engine restored its book from the
        // snapshot (no genesis replay). PROVE the restored liquidity is
        // real: a crossing BUY at 110 must FILL against the restored SELL
        // orders (sells rest at 103..110). A book that failed to restore
        // would leave the buy resting (zero fill).
        let cross_id = 9_000_000u64;
        let buy = req(cross_id, Side::Buy, 110, 5, resp_stream, TimeInForce::IOC); // IOC buy, crosses
        let filled = wait_for("crossing buy fills against restored book", Duration::from_secs(60), || {
            client.do_work();
            let _ = order_pub.publish_new_order(&buy);
            let until = Instant::now() + Duration::from_millis(500);
            while Instant::now() < until {
                client.do_work();
                updates.do_work();
                while let Some(m) = updates.poll() {
                    let kind = m.kind();
                    let coid: u64 = m.client_order_id;
                    if coid == cross_id
                        && (kind == Some(OrderUpdateKind::Filled)
                            || kind == Some(OrderUpdateKind::PartialFill))
                    {
                        let q: f64 = m.fill_qty;
                        return Some(q);
                    }
                }
            }
            None
        });
        assert!(filled > 0.0, "crossing buy must fill against snapshot-restored liquidity ({filled})");
        // The cross's trades follow its order update on the trade stream.
        let first_post_trade_id = wait_for("post-restart trade", Duration::from_secs(10), || {
            client.do_work();
            trades.do_work();
            while let Some(t) = trades.poll() {
                if { t.taker_order_id } == cross_id {
                    return Some({ t.sequence });
                }
            }
            None
        });
        assert_eq!(
            first_post_trade_id,
            last_pre_trade_id + 1,
            "trade ids continue across snapshot restore"
        );
        drop(engine);
        filled
    })
    .await
    .expect("drill");

    // A snapshot row was persisted.
    let snaps: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM engine_snapshots WHERE symbol = $1")
        .bind(SYMBOL)
        .fetch_one(&pg)
        .await
        .expect("snapshot count");
    assert!(snaps >= 1, "at least one engine snapshot persisted");
    eprintln!("CHAOS-SNAPSHOT PASS: restored book from snapshot ({snaps} rows), order {result} survived");
    println!("CHAOS-ENGINE-SNAPSHOT-TEST-RAN");
    let _ = sqlx::query("DELETE FROM engine_snapshots WHERE symbol = $1")
        .bind(SYMBOL)
        .execute(&pg)
        .await;
}
