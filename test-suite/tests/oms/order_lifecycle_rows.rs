//! Task 5 (D5, D7) — every order that got an id has a row in `orders` with
//! the model status, reason and source, in both deployment modes:
//!
//!   * `single_desk_rows`: engine + pg-writer + desk-server;
//!   * `split_rows`: engine + pg-writer + one `oms` shard + one gateway.
//!
//! One scenario, BTC_USDT, engine price band 10 %:
//!   1. REST GTC buy rests, REST cancel → canceled / user_canceled;
//!   2. WS IOC buy on an empty book → canceled / ioc_remainder;
//!   3. REST sell rests, REST buy crosses it → both filled;
//!   4. WS buy 20 % above the last trade → rejected / price_out_of_band.
//!
//! Every row has its source (REST 1, WS 2) and a price, and its
//! `created_at` (the OMS receive time) is no later than the engine's first
//! event for the order (`matching_events.ts_ns`, the engine clock).

#[path = "../service_bin/mod.rs"]
mod service_bin;
mod catalog_fixture;

#[path = "../common/mod.rs"]
mod common;

use std::process::{Command, Stdio};
use std::time::Duration;

use common::*;
use lightning_infra::db;
use lightning_model::{OrderReason, OrderSource, OrderStatus};
use serde_json::{Value, json};
use sqlx::PgPool;

const SYMBOL: &str = "BTC_USDT";
const JWT: &str = "order-lifecycle-rows-secret-0123456789abcdef0123456789abcdef";
const MGMT_TOKEN: &str = "order-lifecycle-rows-mgmt-0123456789abcdef0123456789";
const WALLET_ATOMS: i64 = 1_000_000_000_000;

fn log_file(name: &str) -> Stdio {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(std::env::temp_dir().join(format!("order-rows-{name}-{}.log", std::process::id())))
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
        .env("EXCHANGE_JWT_SECRET", JWT)
        .env("PG_RECONCILE_SECS", "0")
        .env("PG_WRITER_FLUSH_MS", "20")
        .env("ENGINE_IDLE_SPINS", "1000")
        .env("ENGINE_PRICE_BAND_BPS", "1000")
        .env("RUST_LOG", "info")
        .stdout(log_file(name))
        .stderr(log_file(name));
    for (key, value) in extra {
        cmd.env(key, value);
    }
    ProcGuard::spawn(name, &mut cmd).expect(name)
}

/// Common start: PG, migrations, an archiving driver and the drill lock.
/// `None` when the machine lacks one of them (the test then skips).
async fn prerequisites(control_port: u16) -> Option<(PgPool, DriverGuard, DrillGuard)> {
    let Some(jar) = jar_path() else {
        eprintln!("skip: aeron-all jar not found");
        return None;
    };
    let Ok(pg) = db::create_pool_sized(&pg_url(), 4).await else {
        eprintln!("skip: no PG");
        return None;
    };
    // Before migrating: the two tests of this binary never migrate (or
    // run) at the same time.
    let guard = DrillGuard::acquire();
    db::run_migrations(&pg).await.expect("migrations");
    let Ok(driver) = start_archiving_driver(&jar, control_port) else {
        eprintln!("skip: cannot start ArchivingMediaDriver");
        return None;
    };
    // Shared database: the engine of this run starts its order ids again,
    // and the OMS boot matches open orders to trades by order id. Close
    // what other runs left open; orders are never deleted.
    // Only this test's symbol (its stack's single SYMBOLS value): other
    // symbols' open orders belong to other tests.
    sqlx::query("UPDATE orders SET status = 5, reason = 2, updated_at = NOW() WHERE status IN (1, 2, 3) AND instrument_id = instrument_id_of($1)")
        .bind(SYMBOL)
        .execute(&pg)
        .await
        .expect("close leftover open orders");
    // The engine of this run also starts its response sequences again, and
    // pg-writer keeps the first row per (response_stream_id, sequence): a
    // row an earlier run left on stream 200 (shard 0, both modes) would
    // make this run's event with the same sequence vanish. Test-DB-only
    // action, under the drill lock; tests that write matching events
    // themselves use streams no service uses (9998, 9999).
    sqlx::query("DELETE FROM matching_events WHERE response_stream_id = 200")
        .execute(&pg)
        .await
        .expect("clear earlier runs' shard-0 matching events");
    Some((pg, driver, guard))
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}

async fn wait_ok(http: &reqwest::Client, url: &str, bearer: Option<&str>) {
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let mut request = http.get(url);
        if let Some(token) = bearer {
            request = request.bearer_auth(token);
        }
        if let Ok(r) = request.send().await
            && r.status().is_success()
        {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "{url} never came up");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// A user with a USDT wallet of `WALLET_ATOMS` and a JWT for them.
async fn seeded_user(pg: &PgPool, email: &str) -> (i64, String) {
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO users (email, password_hash) VALUES ($1, 'x') RETURNING id",
    )
    .bind(email)
    .fetch_one(pg)
    .await
    .expect("user");
    sqlx::query("INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms) VALUES ($1, 'USDT', $2, 0)")
        .bind(id)
        .bind(WALLET_ATOMS)
        .execute(pg)
        .await
        .expect("wallet");
    let exp = (chrono::Utc::now().timestamp() + 3_600) as usize;
    let token = jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &json!({"sub": id, "email": email, "exp": exp}),
        &jsonwebtoken::EncodingKey::from_secret(JWT.as_bytes()),
    )
    .expect("jwt");
    (id, token)
}

/// The stored row of an order, codes as stored.
#[derive(Debug, Clone, PartialEq)]
struct Row {
    id: i64,
    status: i16,
    reason: Option<i16>,
    source: i16,
    price_atoms: Option<i64>,
    quantity_atoms: i64,
    filled_atoms: i64,
    created_at_ms: i64,
}

const ROW_SQL: &str =
    "SELECT id, status, reason, source, price_atoms, quantity_atoms, filled_atoms,
        (EXTRACT(EPOCH FROM created_at) * 1000)::bigint
    FROM orders";

type RowTuple = (i64, i16, Option<i16>, i16, Option<i64>, i64, i64, i64);

fn row_of(t: RowTuple) -> Row {
    Row {
        id: t.0,
        status: t.1,
        reason: t.2,
        source: t.3,
        price_atoms: t.4,
        quantity_atoms: t.5,
        filled_atoms: t.6,
        created_at_ms: t.7,
    }
}

enum Key<'a> {
    Id(i64),
    ClientOrderId(i64, &'a str),
}

async fn fetch_row(pg: &PgPool, key: &Key<'_>) -> Option<Row> {
    let row: Option<RowTuple> = match key {
        Key::Id(id) => sqlx::query_as(&format!("{ROW_SQL} WHERE id = $1"))
            .bind(id)
            .fetch_optional(pg)
            .await
            .expect("row by id"),
        Key::ClientOrderId(user, coid) => sqlx::query_as(&format!(
            "{ROW_SQL} WHERE user_id = $1 AND client_order_id = $2"
        ))
        .bind(user)
        .bind(coid)
        .fetch_optional(pg)
        .await
        .expect("row by client order id"),
    };
    row.map(row_of)
}

/// Waits until the row has `status` and `reason`, then checks what every
/// row must carry: its source, a price, and a created_at no later than the
/// engine's first event for it at or after `since_ns` (this run's start;
/// other runs' events can carry the same order id).
async fn expect_row(
    pg: &PgPool,
    since_ns: i64,
    what: &str,
    key: Key<'_>,
    status: OrderStatus,
    reason: Option<OrderReason>,
    source: OrderSource,
) -> Row {
    let want = (
        i16::from(status.code()),
        reason.map(|r| i16::from(r.code())),
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let row = loop {
        let row = fetch_row(pg, &key).await;
        if let Some(row) = &row
            && (row.status, row.reason) == want
        {
            break row.clone();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{what}: want (status, reason) {want:?}, row is {row:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(row.source, i16::from(source.code()), "{what}: source");
    assert!(
        row.price_atoms.is_some_and(|p| p > 0),
        "{what}: price {row:?}"
    );

    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let engine_ns = loop {
        let first: Option<i64> = sqlx::query_scalar(
            "SELECT MIN(ts_ns) FROM matching_events
              WHERE response_stream_id = 200 AND client_order_id = $1 AND ts_ns >= $2",
        )
        .bind(row.id)
        .bind(since_ns)
        .fetch_one(pg)
        .await
        .expect("engine events");
        if let Some(ns) = first {
            break ns;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{what}: no engine event for order {}",
            row.id
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(
        row.created_at_ms <= engine_ns / 1_000_000,
        "{what}: created_at {} ms is after the engine's first event {} ms",
        row.created_at_ms,
        engine_ns / 1_000_000,
    );
    eprintln!("order-rows: {what}: {row:?}");
    row
}

async fn rest_place(
    http: &reqwest::Client,
    rest: &str,
    token: &str,
    side: &str,
    price: f64,
) -> i64 {
    let response = http
        .post(format!("{rest}/orders"))
        .bearer_auth(token)
        .json(&json!({
            "symbol": SYMBOL, "side": side, "order_type": "limit", "margin_mode": "cross", "price": price.to_string(), "quantity": "0.01",
        }))
        .send()
        .await
        .expect("place");
    let status = response.status();
    let body: Value = response.json().await.expect("place json");
    assert!(
        status.is_success(),
        "REST {side} @ {price}: {status} {body}"
    );
    body["order_id"]
        .as_str()
        .and_then(|id| id.parse().ok())
        .unwrap_or_else(|| panic!("no order id in {body}"))
}

async fn ws_place(socket: &mut WsSocket, client_order_id: &str, time_in_force: &str, price: f64) {
    let message = json!({
        "type": "place_order", "client_order_id": client_order_id, "symbol": SYMBOL,
        "side": "buy", "order_type": "limit", "margin_mode": "cross", "time_in_force": time_in_force,
        "price": price.to_string(), "qty": "0.01",
    });
    socket
        .write_frame(fastwebsockets::Frame::text(
            message.to_string().into_bytes().into(),
        ))
        .await
        .expect("ws place");
}

/// The scenario of the module docs. `maker` and `taker` are funded
/// `(user_id, token)` pairs; `rest` is the REST base URL, `ws_port` the
/// WebSocket port.
async fn scenario(
    pg: &PgPool,
    rest: &str,
    ws_port: u16,
    maker: &(i64, String),
    taker: &(i64, String),
) {
    let http = http_client();
    let run = &uuid::Uuid::new_v4().simple().to_string()[..12];
    let since_ns = chrono::Utc::now().timestamp_nanos_opt().expect("ns clock");

    // 1. REST GTC rests, then a REST cancel.
    let resting = rest_place(&http, rest, &maker.1, "buy", 40_000.0).await;
    expect_row(
        pg,
        since_ns,
        "REST GTC",
        Key::Id(resting),
        OrderStatus::Open,
        None,
        OrderSource::ApiRest,
    )
    .await;
    let cancel = http
        .delete(format!("{rest}/orders?order_id={resting}"))
        .bearer_auth(&maker.1)
        .send()
        .await
        .expect("cancel");
    assert!(cancel.status().is_success(), "cancel: {}", cancel.status());
    expect_row(
        pg,
        since_ns,
        "REST cancel",
        Key::Id(resting),
        OrderStatus::Canceled,
        Some(OrderReason::UserCanceled),
        OrderSource::ApiRest,
    )
    .await;

    // 2. WS IOC with no ask in the book.
    let path = if rest.ends_with("/api") { "/ws" } else { "/api/pri/v1/ws" };
    let mut socket = ws_connect_path(ws_port, &taker.1, path).await;
    let ioc = format!("ioc-{run}");
    ws_place(&mut socket, &ioc, "ioc", 50_000.0).await;
    expect_row(
        pg,
        since_ns,
        "WS IOC",
        Key::ClientOrderId(taker.0, &ioc),
        OrderStatus::Canceled,
        Some(OrderReason::IocRemainder),
        OrderSource::ApiWs,
    )
    .await;

    // 3. REST cross: the maker's sell rests, the taker's buy takes it.
    let sell = rest_place(&http, rest, &maker.1, "sell", 50_000.0).await;
    expect_row(
        pg,
        since_ns,
        "REST maker",
        Key::Id(sell),
        OrderStatus::Open,
        None,
        OrderSource::ApiRest,
    )
    .await;
    let buy = rest_place(&http, rest, &taker.1, "buy", 50_000.0).await;
    for (what, id) in [("REST taker", buy), ("REST maker filled", sell)] {
        let row = expect_row(
            pg,
            since_ns,
            what,
            Key::Id(id),
            OrderStatus::Filled,
            None,
            OrderSource::ApiRest,
        )
        .await;
        assert_eq!(row.filled_atoms, row.quantity_atoms, "{what}: fully filled");
    }

    // 4. WS limit 20 % above the last trade, the band is 10 %.
    let band = format!("band-{run}");
    ws_place(&mut socket, &band, "gtc", 60_000.0).await;
    let rejected = expect_row(
        pg,
        since_ns,
        "WS out of band",
        Key::ClientOrderId(taker.0, &band),
        OrderStatus::Rejected,
        Some(OrderReason::PriceOutOfBand),
        OrderSource::ApiWs,
    )
    .await;
    assert_eq!(rejected.filled_atoms, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn single_desk_rows() {
    let control_port = free_port();
    let desk_port = free_port();
    let Some((pg, driver, _guard)) = prerequisites(control_port).await else {
        return;
    };
    let (aeron_dir, control) = (driver.aeron_dir.clone(), driver.control_channel.clone());
    let _engine = spawn("exchange-engine", &aeron_dir, &control, &[]);
    let _pg_writer = spawn("pg-writer", &aeron_dir, &control, &[]);
    let redis = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/0".into());
    let _desk = spawn(
        "desk-server",
        &aeron_dir,
        &control,
        &[
            ("DESK_ID", "0".into()),
            ("DESK_PORT", desk_port.to_string()),
            ("REDIS_URL", redis),
            ("DESK_PUBLIC_MARKET_DATA", "1".into()),
        ],
    );
    let rest = format!("http://127.0.0.1:{desk_port}");
    let http = http_client();
    wait_ok(&http, &format!("{rest}/api/tickers"), None).await;

    // Two users the desk (shard 0 of 4) owns.
    let run = uuid::Uuid::new_v4().simple().to_string();
    let mut users = Vec::new();
    for i in 0..16 {
        let user = seeded_user(&pg, &format!("order_rows_desk_{run}_{i}@lightning.test")).await;
        if user.0 % 4 == 0 {
            transfer_to_trading(&http, &rest, &user.1, WALLET_ATOMS).await;
            users.push(user);
            if users.len() == 2 {
                break;
            }
        }
    }
    assert_eq!(users.len(), 2, "need two shard-0 users");

    scenario(&pg, &format!("{rest}/api"), desk_port, &users[0], &users[1]).await;
    println!("ORDER-LIFECYCLE-ROWS-TEST-RAN single_desk_rows");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_rows() {
    let mut stack = catalog_fixture::Fixture::start();
    let pg = db::create_pool_sized(&stack.env["DATABASE_URL"], 4).await.unwrap();
    for (key, value) in [
        ("SYMBOLS", SYMBOL), ("EXCHANGE_JWT_SECRET", JWT), ("PG_WRITER_FLUSH_MS", "20"),
        ("ENGINE_IDLE_SPINS", "1000"), ("ENGINE_PRICE_BAND_BPS", "1000"),
    ] {
        stack.env.insert(key.to_owned(), value.to_owned());
    }
    let gateway_port = free_port();
    let mgmt_port = free_port();
    // One OMS shard owns every user.
    let one_shard = ("OMS_SHARD_COUNT", "1".to_string());
    let _engine = stack.spawn(
        "exchange-engine",
        &[one_shard.clone()],
    );
    let _pg_writer = stack.spawn("pg-writer", &[one_shard.clone()]);
    let _oms = stack.spawn(
        "oms",
        &[
            one_shard.clone(),
            ("OMS_SHARD_ID", "0".into()),
            ("OMS_GATEWAY_IDS", "7".into()),
            ("MGMT_ADDR", format!("127.0.0.1:{mgmt_port}")),
            ("OMS_MGMT_TOKEN", MGMT_TOKEN.into()),
        ],
    );
    let http = http_client();
    let mgmt = format!("http://127.0.0.1:{mgmt_port}");
    wait_ok(&http, &format!("{mgmt}/mgmt/v1/health"), Some(MGMT_TOKEN)).await;
    let _gateway = stack.spawn(
        "gateway",
        &[
            one_shard,
            ("GATEWAY_ID", "7".into()),
            ("GATEWAY_ADDR", format!("127.0.0.1:{gateway_port}")),
        ],
    );
    let rest = format!("http://127.0.0.1:{gateway_port}");
    wait_ok(&http, &format!("{rest}/health"), None).await;

    // Users created after the OMS booted, funded through the management port.
    let run = uuid::Uuid::new_v4().simple().to_string();
    let mut users = Vec::new();
    for i in 0..2 {
        let user = seeded_user(&pg, &format!("order_rows_split_{run}_{i}@lightning.test")).await;
        let reply: Value = http
            .post(format!("{mgmt}/mgmt/v1/transfers"))
            .bearer_auth(MGMT_TOKEN)
            .json(&json!({
                "user_id": user.0, "direction": "to_trading", "amount_atoms": WALLET_ATOMS,
                "client_transfer_id": format!("rows-{i}"),
            }))
            .send()
            .await
            .expect("transfer")
            .json()
            .await
            .expect("transfer json");
        let transfer = reply["transfer_id"]
            .as_i64()
            .unwrap_or_else(|| panic!("transfer: {reply}"));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let status: i16 = sqlx::query_scalar("SELECT status FROM transfers WHERE id = $1")
                .bind(transfer)
                .fetch_one(&pg)
                .await
                .expect("transfer row");
            if status == i16::from(lightning_model::TransferStatus::Done.code()) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "transfer {transfer} never turned Done"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        users.push(user);
    }

    scenario(&pg, &format!("{rest}/api/pri/v1"), gateway_port, &users[0], &users[1]).await;
    println!("ORDER-LIFECYCLE-ROWS-TEST-RAN split_rows");
}
