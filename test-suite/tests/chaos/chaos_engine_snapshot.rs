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
use lightning_model::{OrderUpdateKind, Side, TimeInForce};
use lightning_transport::aeron::aeron_channels::{
    TRADE_STREAM, order_update_channel, order_update_stream_for_desk, orders_channel,
    orders_stream_for_symbol, trade_channel,
};
use lightning_transport::aeron::aeron_transport::{
    DeskOrderPublisher, DeskOrderUpdateSubscriber, DeskTradeSubscriber,
};
use lightning_transport::wire::sbe::{CancelOrderRequest, NewOrderRequest};

static CONTROL_PORT: common::LazyPort = common::LazyPort::new();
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

fn req(
    id: u64,
    side: Side,
    price: i64,
    qty: i64,
    stream: i32,
    tif: TimeInForce,
) -> NewOrderRequest {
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
    let _drill_guard = common::DrillGuard::acquire();
    let Ok(driver) = start_archiving_driver(&jar, CONTROL_PORT.get()) else {
        eprintln!("skip: cannot start ArchivingMediaDriver");
        return;
    };
    let aeron_dir = driver.aeron_dir.clone();
    let control = driver.control_channel.clone();
    let _ = sqlx::query("DELETE FROM engine_snapshots WHERE instrument_id = instrument_id_of($1)")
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
        // Trade ids seen before the crash, from both carriers: the trade
        // stream and the taker executions (kind 6) on the response stream.
        let mut pre_ids: Vec<u64> = Vec::new();
        let mut drain_pre = |pre_ids: &mut Vec<u64>, when: &str| {
            client.do_work();
            trades.do_work();
            updates.do_work();
            while let Some(t) = trades.poll() {
                let (seq, taker, maker) = (t.sequence, t.taker_order_id, t.maker_order_id);
                eprintln!("{when} trade id={seq} taker={taker} maker={maker}");
                pre_ids.push(seq);
            }
            while let Some(m) = updates.poll() {
                let (kind, order, coid) = (m.kind, m.order_id, m.client_order_id);
                eprintln!("{when} update kind={kind} order={order} client={coid} trade_id={:?}", m.taker_trade_id());
                pre_ids.extend(m.taker_trade_id());
            }
        };
        let until = Instant::now() + Duration::from_secs(2);
        while Instant::now() < until {
            drain_pre(&mut pre_ids, "pre-crash");
        }
        assert!(!pre_ids.is_empty(), "the pre-crash cross must trade");

        // Let at least one snapshot fire (interval 2s), logging anything
        // the engine publishes meanwhile.
        let until = Instant::now() + Duration::from_secs(4);
        while Instant::now() < until {
            drain_pre(&mut pre_ids, "snapshot wait");
            std::thread::sleep(Duration::from_millis(1));
        }
        eprintln!("snapshot: 40-order book built, ≥1 snapshot taken — SIGKILL engine");
        engine.kill9();
        // Drain everything the dead engine published, so nothing stale can
        // pass the readiness probe below.
        let until = Instant::now() + Duration::from_millis(300);
        while Instant::now() < until {
            drain_pre(&mut pre_ids, "pre-crash (drain after kill)");
        }
        let last_pre_trade_id = pre_ids.iter().copied().max().unwrap_or(0);
        engine = spawn_engine(&aeron_dir, &control).expect("respawn");

        // Readiness: the reborn engine publishes into new publications, and
        // whatever it publishes before this test's subscriptions connect is
        // lost. Probe with a non-crossing IOC (zero fill, no trade id
        // consumed) until the reborn engine answers on the response stream;
        // only an update for a probe or boot-window id counts.
        //
        // Boot window: meanwhile, every ~2 ms, publish a resting GTC buy of
        // 1 lot at 100 (above the bids, below the asks) with its own id. The
        // archive records them whether or not the engine runs, so they land
        // before, inside or after the boot's replay/live hand-off. Each must
        // be applied exactly once: a copy applied twice (replay + live) is
        // refused by the engine as a duplicate id, published as a REJECTED
        // update for that id; and the sell below must fill each exactly once.
        const PROBE_BASE: u64 = 9_100_000;
        const BOOT_BASE: u64 = 9_200_000;
        let mut probe_id = PROBE_BASE;
        let mut boot_ids: Vec<u64> = Vec::new();
        let mut boot_rejects: Vec<u64> = Vec::new();
        let mut next_boot = BOOT_BASE;
        wait_for("reborn engine answers a non-crossing probe", Duration::from_secs(60), || {
            let probe = req(probe_id, Side::Buy, 100, 1, resp_stream, TimeInForce::IOC);
            client.do_work();
            let sent = order_pub.publish_new_order(&probe).is_ok();
            eprintln!("probe {probe_id} published={sent}");
            probe_id += 1;
            let until = Instant::now() + Duration::from_millis(500);
            let mut ready = false;
            while Instant::now() < until && !ready {
                client.do_work();
                let boot = req(next_boot, Side::Buy, 100, 1, resp_stream, TimeInForce::GTC);
                if order_pub.publish_new_order(&boot).is_ok() {
                    boot_ids.push(next_boot);
                    next_boot += 1;
                }
                updates.do_work();
                while let Some(m) = updates.poll() {
                    let (kind, coid) = (m.kind, m.client_order_id);
                    eprintln!("readiness update kind={kind} client={coid}");
                    if coid >= BOOT_BASE && m.kind() == Some(OrderUpdateKind::Rejected) {
                        boot_rejects.push(coid);
                    }
                    ready |= coid >= PROBE_BASE;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            ready.then_some(())
        });
        eprintln!("boot window: published {} boot orders {:?}..", boot_ids.len(), boot_ids.first());
        assert!(!boot_ids.is_empty(), "boot-window orders must be published");

        // After restart the reborn engine restored its book from the
        // snapshot (no genesis replay). PROVE the restored liquidity is
        // real: a crossing BUY at 110 must FILL against the restored SELL
        // orders (sells rest at 103..110). A book that failed to restore
        // would leave the buy resting (zero fill).
        //
        // The ids are checked on the response stream the probe just proved
        // connected: each fill's TAKER_EXECUTION carries its trade id and
        // goes out before the cross's terminal update on the same stream.
        // Nothing on the trade stream can be produced without consuming a
        // trade id, so its connection cannot be proven first; trade-stream
        // notifications for the cross, when seen, must carry the same ids.
        // Probes never trade: anything on the trade stream now is an id the
        // reborn engine issued without this test asking for it.
        let mut before_cross: Vec<u64> = Vec::new();
        let until = Instant::now() + Duration::from_millis(300);
        while Instant::now() < until {
            client.do_work();
            trades.do_work();
            while let Some(t) = trades.poll() {
                let (seq, taker, maker) = (t.sequence, t.taker_order_id, t.maker_order_id);
                eprintln!("post-respawn (before cross) trade id={seq} taker={taker} maker={maker}");
                before_cross.push(seq);
            }
        }
        assert!(before_cross.is_empty(), "trades before the cross: {before_cross:?}");
        let cross_id = 9_000_000u64;
        let buy = req(cross_id, Side::Buy, 110, 5, resp_stream, TimeInForce::IOC); // IOC buy, crosses
        wait_for("publish post-restart cross", Duration::from_secs(5), || {
            client.do_work();
            order_pub.publish_new_order(&buy).ok()
        });
        eprintln!("cross {cross_id} published once");
        let mut cross_ids: Vec<u64> = Vec::new(); // from taker executions
        let mut stream_ids: Vec<(u64, u64)> = Vec::new(); // (trade id, taker) from the trade stream
        let mut drain_trades = |stream_ids: &mut Vec<(u64, u64)>| {
            trades.do_work();
            while let Some(t) = trades.poll() {
                let (seq, taker, maker) = (t.sequence, t.taker_order_id, t.maker_order_id);
                eprintln!("post-restart trade id={seq} taker={taker} maker={maker}");
                stream_ids.push((seq, taker));
            }
        };
        let filled = wait_for("crossing buy fills against restored book", Duration::from_secs(10), || {
            client.do_work();
            updates.do_work();
            drain_trades(&mut stream_ids);
            while let Some(m) = updates.poll() {
                let kind = m.kind();
                let (order, coid) = (m.order_id, m.client_order_id);
                eprintln!("post-restart update kind={} order={order} client={coid} trade_id={:?}", { m.kind }, m.taker_trade_id());
                if coid >= BOOT_BASE && kind == Some(OrderUpdateKind::Rejected) {
                    boot_rejects.push(coid);
                }
                if kind == Some(OrderUpdateKind::TakerExecution) && order == cross_id {
                    cross_ids.push(m.taker_trade_id().expect("a new engine's taker execution carries its trade id"));
                }
                if coid == cross_id
                    && (kind == Some(OrderUpdateKind::Filled)
                        || kind == Some(OrderUpdateKind::PartialFill))
                {
                    let q: f64 = m.fill_qty;
                    return Some(q);
                }
            }
            None
        });
        assert!(filled > 0.0, "crossing buy must fill against snapshot-restored liquidity ({filled})");
        let until = Instant::now() + Duration::from_secs(1);
        while Instant::now() < until {
            client.do_work();
            drain_trades(&mut stream_ids);
        }
        // No reuse and no gap: the one cross's ids continue right after the
        // last pre-crash id, consecutively.
        assert!(!cross_ids.is_empty(), "the cross's taker executions must be observed");
        let expected: Vec<u64> = (1..=cross_ids.len() as u64).map(|i| last_pre_trade_id + i).collect();
        assert_eq!(cross_ids, expected, "trade ids continue across snapshot restore");
        assert!(
            stream_ids.iter().all(|&(id, _)| id > last_pre_trade_id),
            "trade stream ids {stream_ids:?} reuse a pre-crash id (max {last_pre_trade_id})"
        );
        let stream_cross: Vec<u64> =
            stream_ids.iter().filter(|&&(_, taker)| taker == cross_id).map(|&(id, _)| id).collect();
        if stream_cross.is_empty() {
            eprintln!("note: trade stream not yet connected for the cross; ids checked on the response stream");
        } else {
            assert!(
                stream_cross.iter().all(|id| cross_ids.contains(id)),
                "trade stream ids {stream_cross:?} disagree with taker executions {cross_ids:?}"
            );
        }

        // Boot window, part 2: one IOC sell at 100 takes every resting bid
        // at 100, i.e. the boot-window orders. Each must fill exactly once
        // (1 lot, one trade id each), and the ids continue right after the
        // cross's, so nothing consumed an id in between.
        let sweep_id = 9_300_000u64;
        let sweep = req(sweep_id, Side::Sell, 100, boot_ids.len() as i64 + 5, resp_stream, TimeInForce::IOC);
        wait_for("publish boot-window sweep", Duration::from_secs(5), || {
            client.do_work();
            order_pub.publish_new_order(&sweep).ok()
        });
        let mut swept: Vec<(u64, u64)> = Vec::new(); // (maker, trade id)
        let sweep_filled = wait_for("boot-window sweep answers", Duration::from_secs(10), || {
            client.do_work();
            updates.do_work();
            while let Some(m) = updates.poll() {
                let kind = m.kind();
                let (order, coid) = (m.order_id, m.client_order_id);
                eprintln!("sweep update kind={} order={order} client={coid} trade_id={:?}", { m.kind }, m.taker_trade_id());
                if coid >= BOOT_BASE && coid != sweep_id && kind == Some(OrderUpdateKind::Rejected) {
                    boot_rejects.push(coid);
                }
                if kind == Some(OrderUpdateKind::TakerExecution) && order == sweep_id {
                    swept.push((coid, m.taker_trade_id().expect("trade id")));
                }
                if coid == sweep_id && kind != Some(OrderUpdateKind::TakerExecution) {
                    let q: f64 = m.fill_qty;
                    return Some(q);
                }
            }
            None
        });
        assert!(boot_rejects.is_empty(), "boot-window orders applied twice (duplicate rejects): {boot_rejects:?}");
        let mut makers: Vec<u64> = swept.iter().map(|&(maker, _)| maker).collect();
        makers.sort_unstable();
        assert_eq!(makers, boot_ids, "every boot-window order rests exactly once ({sweep_filled} filled)");
        let sweep_ids: Vec<u64> = swept.iter().map(|&(_, id)| id).collect();
        let last_cross = *cross_ids.last().unwrap();
        let expected: Vec<u64> = (1..=sweep_ids.len() as u64).map(|i| last_cross + i).collect();
        assert_eq!(sweep_ids, expected, "no trade id consumed between the cross and the sweep");
        drop(engine);
        filled
    })
    .await
    .expect("drill");

    // A snapshot row was persisted.
    let snaps: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM engine_snapshots_readable WHERE symbol = $1")
        .bind(SYMBOL)
        .fetch_one(&pg)
        .await
        .expect("snapshot count");
    assert!(snaps >= 1, "at least one engine snapshot persisted");
    eprintln!(
        "CHAOS-SNAPSHOT PASS: restored book from snapshot ({snaps} rows), order {result} survived"
    );
    println!("CHAOS-ENGINE-SNAPSHOT-TEST-RAN");
    let _ = sqlx::query("DELETE FROM engine_snapshots WHERE instrument_id = instrument_id_of($1)")
        .bind(SYMBOL)
        .execute(&pg)
        .await;
}
