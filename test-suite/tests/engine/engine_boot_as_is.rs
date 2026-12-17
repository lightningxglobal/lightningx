//! A PG-seeded engine boot loads the stored orders as they are and writes
//! no order row itself (engine + pg-writer + one `oms` shard):
//!
//!   * an open IOC limit, an open market order and a pending IOC (none can
//!     ever rest), and an open GTC priced off the tick grid, are closed
//!     canceled / admin_canceled through the engine's CANCELED update; the
//!     OMS and pg-writer close the rows. The off-grid GTC holds order margin
//!     in the OMS: the user's stored order margin drops when the OMS
//!     releases it, which no direct PG write by the engine could cause;
//!   * a pending GTC row is neither seeded nor closed: it stays pending;
//!   * two open GTC rows that cross halt the symbol: both rows stay open,
//!     the engine logs the halt and counts it. Sent straight to the engine
//!     afterwards, a new order is rejected instrument_not_trading on its
//!     own response stream, a cancel of a crossing order gets no answer
//!     (the row stays open), and no depth is published.
//!
//! The OMS starts first (an OMS that starts later is to catch up from the
//! engine's future Redpanda copy). The engine runs with the default
//! response stream count (4) and the OMS with one shard: the engine
//! publishes each close on every stream, and the one OMS shard owns every
//! user.
//!
//! SOL_USDT, under the drill lock: `fills_rows` uses the same symbol and
//! lock, and no other test seeds it.

#[path = "../service_bin/mod.rs"]
mod service_bin;

#[path = "../common/mod.rs"]
mod common;

use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use aeron_wrapper::AeronClient;
use common::*;
use lightning_infra::db;
use lightning_model::{OrderReason, OrderStatus, OrderUpdateKind};
use lightning_transport::aeron::aeron_channels::{
    DEPTH_STREAM, DEPTH50_STREAM, LEVEL2_STREAM, ORDERS_STREAM_BASE, depth_channel,
    order_update_channel, order_update_stream_for_desk, orders_channel,
};
use lightning_transport::aeron::aeron_transport::{
    DeskDepthSubscriber, DeskOrderPublisher, DeskOrderUpdateSubscriber,
};
use lightning_transport::wire::sbe::{CancelOrderRequest, NewOrderRequest};
use sqlx::PgPool;

const SYMBOL: &str = "SOL_USDT";
const MGMT_TOKEN: &str = "engine-boot-as-is-mgmt-0123456789abcdef0123456789";
/// 150 SOL_USDT and 1 SOL in atoms.
const PRICE: i64 = 15_000_000_000;
const QTY: i64 = 100_000_000;

fn log_file(name: &str) -> Stdio {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(std::env::temp_dir().join(format!("engine-boot-{name}-{}.log", std::process::id())))
        .map(Stdio::from)
        .unwrap_or(Stdio::null())
}

fn spawn(
    name: &'static str,
    aeron_dir: &str,
    control: &str,
    extra: &[(&str, String)],
) -> ProcGuard {
    let mut cmd = Command::new(service_bin::path(name));
    cmd.env("DATABASE_URL", pg_url())
        .env("AERON_DIR", aeron_dir)
        .env("EXCHANGE_ARCHIVE_CONTROL", control)
        .env("SYMBOLS", SYMBOL)
        .env("PG_RECONCILE_SECS", "0")
        .env("PG_WRITER_FLUSH_MS", "20")
        .env("ENGINE_IDLE_SPINS", "1000")
        .env("RUST_LOG", "info")
        .stdout(log_file(name))
        .stderr(log_file(name));
    for (key, value) in extra {
        cmd.env(key, value);
    }
    ProcGuard::spawn(name, &mut cmd).expect(name)
}

async fn status_reason(pg: &PgPool, id: i64) -> (i16, Option<i16>) {
    sqlx::query_as("SELECT status, reason FROM orders WHERE id = $1")
        .bind(id)
        .fetch_one(pg)
        .await
        .expect("order row")
}

/// Sends a new order and a cancel of the crossing bid straight to the
/// halted engine, answered on response stream 202 (no OMS listens there).
/// The order must come back rejected instrument_not_trading on 202; the
/// cancel must get no answer and no depth may be published.
fn probe_halted_symbol(aeron_dir: &str, user: u64, bid: u64) {
    let client = wait_for("aeron client", Duration::from_secs(20), || {
        AeronClient::new(aeron_dir).ok().map(Arc::new)
    });
    let stream = order_update_stream_for_desk(2);
    // The engine runs with SYMBOLS=SOL_USDT alone, so it reads SOL_USDT's
    // orders on the first per-symbol stream. orders_stream_for_symbol here
    // would not match: this process has no SYMBOLS and falls back to the
    // built-in table (SOL_USDT = base + 2).
    let mut orders = DeskOrderPublisher::new(client.clone(), &orders_channel(), ORDERS_STREAM_BASE)
        .expect("order publisher");
    let mut updates =
        DeskOrderUpdateSubscriber::new(client.clone(), &order_update_channel(), stream)
            .expect("update subscriber");
    let mut depth = DeskDepthSubscriber::new(
        client.clone(),
        &depth_channel(),
        DEPTH_STREAM,
        DEPTH50_STREAM,
        LEVEL2_STREAM,
    )
    .expect("depth subscriber");
    let mut depth_seen = 0;
    let order = NewOrderRequest {
        client_order_id: 77_000_001,
        participant_id: user,
        price_ticks: 15_000,
        quantity_lots: 1,
        side: 1,
        time_in_force: 1,
        response_stream_id: stream,
        reduce_only: 0,
        _pad: [0; 9],
        symbol: *b"SOL_USDT\0\0\0\0\0\0\0\0",
    };
    // Resent until the reject arrives: the first sends may precede the
    // publication or subscription linking. Every send is refused alike.
    let reject = wait_for(
        "instrument_not_trading reject on stream 202",
        Duration::from_secs(20),
        || {
            client.do_work();
            let _ = orders.publish_new_order(&order);
            let until = Instant::now() + Duration::from_millis(300);
            while Instant::now() < until {
                client.do_work();
                updates.do_work();
                depth.do_work();
                while depth.poll().is_some() {
                    depth_seen += 1;
                }
                while let Some(msg) = updates.poll() {
                    if msg.client_order_id == order.client_order_id
                        && msg.kind() == Some(OrderUpdateKind::Rejected)
                    {
                        return Some(msg);
                    }
                }
            }
            None
        },
    );
    assert_eq!(
        { reject.exact_reason },
        OrderReason::InstrumentNotTrading.code()
    );
    assert_eq!({ reject.participant_id }, user);

    let cancel = CancelOrderRequest {
        order_id: bid,
        participant_id: user,
        response_stream_id: stream,
        _pad: [0; 4],
    };
    wait_for("cancel published", Duration::from_secs(5), || {
        orders.publish_cancel(&cancel).ok()
    });
    let mut answered = Vec::new();
    let until = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < until {
        client.do_work();
        updates.do_work();
        depth.do_work();
        while depth.poll().is_some() {
            depth_seen += 1;
        }
        while let Some(msg) = updates.poll() {
            if msg.order_id == bid {
                answered.push(msg.kind());
            }
        }
    }
    assert!(
        answered.is_empty(),
        "a halted symbol answered the cancel: {answered:?}"
    );
    assert_eq!(depth_seen, 0, "a halted symbol published depth");
}

async fn order_margin(pg: &PgPool, user: i64) -> i64 {
    sqlx::query_scalar("SELECT order_margin_atoms FROM risk_accounts WHERE user_id = $1")
        .bind(user)
        .fetch_one(pg)
        .await
        .expect("risk account row")
}

async fn metrics(http: &reqwest::Client, url: &str) -> Option<String> {
    http.get(url).send().await.ok()?.text().await.ok()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pg_seed_boot_closes_through_the_oms_and_halts_a_crossed_book() {
    let control_port = free_port();
    let mgmt_port = free_port();
    let metrics_port = free_port();
    let Some(jar) = jar_path() else {
        eprintln!("skip: aeron-all jar not found");
        return;
    };
    let Ok(pg) = db::create_pool_sized(&pg_url(), 4).await else {
        eprintln!("skip: no PG");
        return;
    };
    let _guard = DrillGuard::acquire();
    db::run_migrations(&pg).await.expect("migrations");
    let Ok(driver) = start_archiving_driver(&jar, control_port) else {
        eprintln!("skip: cannot start ArchivingMediaDriver");
        return;
    };
    let (aeron_dir, control) = (driver.aeron_dir.clone(), driver.control_channel.clone());
    // Shared database: close what other runs left open in this symbol (the
    // PG-seeded engine loads every live row of it). Test-DB-only action,
    // under the drill lock; orders are never deleted.
    let close_leftovers = "UPDATE orders SET status = 5, reason = 2, updated_at = NOW()
                            WHERE status IN (1, 2, 3) AND instrument_id = instrument_id_of($1)";
    sqlx::query(close_leftovers)
        .bind(SYMBOL)
        .execute(&pg)
        .await
        .expect("close leftover open orders");

    let email = format!(
        "engine_boot_{}@lightning.test",
        uuid::Uuid::new_v4().simple()
    );
    let user: i64 = sqlx::query_scalar(
        "INSERT INTO users (email, password_hash) VALUES ($1, 'x') RETURNING id",
    )
    .bind(email)
    .fetch_one(&pg)
    .await
    .expect("user");
    // An account the OMS hydrates, with room for every restored order's
    // margin. The OMS boot rebuilds order_margin_atoms from the restored
    // orders and stores it.
    sqlx::query("INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms) VALUES ($1, 'USDT', 0, 0)")
        .bind(user)
        .execute(&pg)
        .await
        .expect("wallet");
    sqlx::query(
        "INSERT INTO risk_accounts (user_id, equity_atoms, used_margin_atoms, order_margin_atoms, cash_atoms)
         VALUES ($1, $2, 0, 0, $2)",
    )
    .bind(user)
    .bind(100_000_000_000_000_i64)
    .execute(&pg)
    .await
    .expect("risk account");
    let base: i64 = 950_000_000_000 + user * 10;
    // (side, order_type, time_in_force, status, price): open IOC, open
    // market, pending GTC, a GTC bid at 151 crossing a GTC ask at 150, and
    // a pending IOC, and a GTC bid priced off the tick grid.
    let rows = [
        (1, 1, 2, 2, Some(PRICE)),
        (1, 2, 2, 2, None),
        (1, 1, 1, 1, Some(PRICE)),
        (1, 1, 1, 2, Some(PRICE + 1_000_000_000)),
        (2, 1, 1, 2, Some(PRICE)),
        (1, 1, 2, 1, Some(PRICE)),
        (1, 1, 1, 2, Some(PRICE + 1)),
    ];
    for (i, (side, order_type, tif, status, price)) in rows.iter().enumerate() {
        sqlx::query(
            "INSERT INTO orders (id, user_id, instrument_id, side, order_type, time_in_force, source, status,
                                 price_atoms, quantity_atoms, filled_atoms, flags)
             VALUES ($1, $2, instrument_id_of($3), $4, $5, $6, 1, $7, $8, $9, 0, 2)",
        )
        .bind(base + i as i64)
        .bind(user)
        .bind(SYMBOL)
        .bind(*side as i16)
        .bind(*order_type as i16)
        .bind(*tif as i16)
        .bind(*status as i16)
        .bind(*price)
        .bind(QTY)
        .execute(&pg)
        .await
        .expect("order row");
    }
    let (ioc, market, pending, bid, ask, pending_ioc, off_grid) = (
        base,
        base + 1,
        base + 2,
        base + 3,
        base + 4,
        base + 5,
        base + 6,
    );
    let open = (i16::from(OrderStatus::Open.code()), None);
    let pending_row = (i16::from(OrderStatus::Pending.code()), None);
    let admin_canceled = (
        i16::from(OrderStatus::Canceled.code()),
        Some(i16::from(OrderReason::AdminCanceled.code())),
    );

    let one_shard = ("OMS_SHARD_COUNT", "1".to_string());
    let _pg_writer = spawn("pg-writer", &aeron_dir, &control, &[one_shard.clone()]);
    let _oms = spawn(
        "oms",
        &aeron_dir,
        &control,
        &[
            one_shard,
            ("OMS_SHARD_ID", "0".into()),
            ("OMS_GATEWAY_IDS", "7".into()),
            ("MGMT_ADDR", format!("127.0.0.1:{mgmt_port}")),
            ("OMS_MGMT_TOKEN", MGMT_TOKEN.into()),
        ],
    );

    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while metrics(
        &http,
        &format!("http://127.0.0.1:{mgmt_port}/mgmt/v1/health"),
    )
    .await
    .is_none()
    {
        assert!(
            std::time::Instant::now() < deadline,
            "the OMS never came up"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    // The OMS boot stores the order margin of the restored orders,
    // off-grid GTC included.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let boot_margin = loop {
        let margin = order_margin(&pg, user).await;
        if margin > 0 {
            break margin;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the OMS boot never stored the restored order margin"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    };

    // Then the engine: PG seed (no archive), default stream count.
    let _engine = spawn(
        "exchange-engine",
        &aeron_dir,
        "",
        &[("ENGINE_METRICS_ADDR", format!("127.0.0.1:{metrics_port}"))],
    );
    let metrics_url = format!("http://127.0.0.1:{metrics_port}/metrics");
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let text = loop {
        if let Some(text) = metrics(&http, &metrics_url).await
            && text.contains("engine_crossed_book_halts_total 1")
        {
            break text;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the engine never reported the crossed book"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    assert!(
        text.contains("engine_boot_pending_orders_total 1"),
        "{text}"
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let closed = [
            status_reason(&pg, ioc).await,
            status_reason(&pg, market).await,
            status_reason(&pg, pending_ioc).await,
            status_reason(&pg, off_grid).await,
        ];
        if closed == [admin_canceled; 4] {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "boot closes never landed: {closed:?}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    // The close went through the OMS: it released the off-grid order's
    // margin and stored the account (the other restored orders keep theirs).
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let margin = order_margin(&pg, user).await;
        if margin < boot_margin {
            assert!(margin > 0, "the seeded orders keep their margin: {margin}");
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the OMS never released the closed order's margin ({margin})"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let probe_dir = aeron_dir.clone();
    tokio::task::spawn_blocking(move || probe_halted_symbol(&probe_dir, user as u64, bid as u64))
        .await
        .expect("halted-symbol probe");
    // Give any stray write time to land, then the untouched rows.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let untouched = [
        status_reason(&pg, pending).await,
        status_reason(&pg, bid).await,
        status_reason(&pg, ask).await,
    ];
    sqlx::query(close_leftovers)
        .bind(SYMBOL)
        .execute(&pg)
        .await
        .expect("close this run's open orders");
    assert_eq!(
        untouched,
        [pending_row, open, open],
        "pending stays pending; the crossed book is left as is"
    );
    println!("ENGINE-BOOT-AS-IS-TEST-RAN");
}
