//! Task 11 — every trade has one `trades` row keyed by (symbol, trade_id)
//! and one `fills` row per side, with that side's fee and realized PnL, in
//! both deployment modes:
//!
//!   * `single_desk_fills`: engine + pg-writer + desk-server;
//!   * `split_fills`: engine + pg-writer + two `oms` shards + one gateway,
//!     the maker owned by shard 0 and the taker by shard 1, so each shard
//!     publishes only its own user's fill.
//!
//! One scenario in SOL_USDT, a listed symbol no other test trades or
//! seeds; the test clears its trades and fills first (each test's engine
//! starts an empty journal, so its ids start at 1):
//!   1. A sells 1 @ 150 (rests), B buys it → trade 1: A maker, B taker,
//!      both opening (no PnL); Σ fill fees = insurance-fund delta;
//!   2. A bids 1 @ 153 (rests), B sells into it → trade 2: B closes its
//!      long +3 USDT, A its short −3 USDT;
//!   3. A sells 1 @ 153 (rests) and buys it back itself → trade 3 with two
//!      fills, both A's.
//!
//! The insurance fund grows by exactly the fees of the fills, every trade.
//!
//! Trade 1 also checks the ids customers see: the maker's WS ORDER_UPDATE
//! (both modes, the split one through the gateway) and, single desk only
//! (`DESK_PUBLIC_MARKET_DATA=1`), the public TRADE_MSG, bytes [41..49],
//! carry the `trade_id` of the `fills` row. The split stack has no
//! pub-gateway, so its TRADE_MSG is not checked here.

#[path = "../service_bin/mod.rs"]
mod service_bin;
mod catalog_fixture;

#[path = "../common/mod.rs"]
mod common;

use std::process::{Command, Stdio};
use std::time::Duration;

use common::*;
use fastwebsockets::Frame;
use lightning_infra::db;
use lightning_model::{Liquidity, Side};
use serde_json::{Value, json};
use sqlx::PgPool;

/// Only this test uses it: clearing its trades and fills touches no other
/// test's data.
const SYMBOL: &str = "SOL_USDT";
const JWT: &str = "fills-rows-secret-0123456789abcdef0123456789abcdef0123";
const MGMT_TOKEN: &str = "fills-rows-mgmt-0123456789abcdef0123456789abcdef";
const WALLET_ATOMS: i64 = 1_000_000_000_000;
const ONE_USDT: i64 = 100_000_000;
/// 1 SOL in atoms.
const QTY_ATOMS: i64 = 100_000_000;

fn log_file(name: &str) -> Stdio {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(std::env::temp_dir().join(format!("fills-rows-{name}-{}.log", std::process::id())))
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

/// PG, migrations, an archiving driver and the drill lock; `None` when the
/// machine lacks one of them (the test then skips).
async fn prerequisites(control_port: u16) -> Option<(PgPool, DriverGuard, DrillGuard)> {
    let Some(jar) = jar_path() else {
        eprintln!("skip: aeron-all jar not found");
        return None;
    };
    let Ok(pg) = db::create_pool_sized(&pg_url(), 4).await else {
        eprintln!("skip: no PG");
        return None;
    };
    let guard = DrillGuard::acquire();
    db::run_migrations(&pg).await.expect("migrations");
    let Ok(driver) = start_archiving_driver(&jar, control_port) else {
        eprintln!("skip: cannot start ArchivingMediaDriver");
        return None;
    };
    // Shared database: close what other runs left open in this test's
    // symbol (the only one its engine runs); orders are never deleted.
    // Other symbols' open orders belong to other tests (query_service
    // asserts its own). The OMS boot still restores them, which needs only
    // that their fills agree with their trades.
    sqlx::query(
        "UPDATE orders SET status = 5, reason = 2, updated_at = NOW() WHERE status IN (1, 2, 3) AND instrument_id = instrument_id_of($1)",
    )
    .bind(SYMBOL)
    .execute(&pg)
    .await
    .expect("close leftover open orders");
    // Each test starts its own archiving driver, so its engine boots in
    // journal mode with an empty journal and issues trade ids from 1
    // whatever PostgreSQL holds (a deploy wipes both together, D9). Clear
    // the symbol's trades and fills so this run's ids are free: test-DB-only
    // action, under the drill lock.
    for sql in [
        "DELETE FROM fills WHERE instrument_id = instrument_id_of($1)",
        "DELETE FROM trades WHERE instrument_id = instrument_id_of($1)",
    ] {
        sqlx::query(sql)
            .bind(SYMBOL)
            .execute(&pg)
            .await
            .expect("clear the symbol's trades");
    }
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

/// Funds the user's trading account through its shard's management port.
async fn mgmt_fund(http: &reqwest::Client, pg: &PgPool, mgmt: &str, user: i64) {
    let reply: Value = http
        .post(format!("{mgmt}/mgmt/v1/transfers"))
        .bearer_auth(MGMT_TOKEN)
        .json(&json!({
            "user_id": user, "direction": "to_trading", "amount_atoms": WALLET_ATOMS,
            "client_transfer_id": format!("fills-{user}"),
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
            .fetch_one(pg)
            .await
            .expect("transfer row");
        if status == i16::from(lightning_model::TransferStatus::Done.code()) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "transfer {transfer} never turned Done"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn rest_place(
    http: &reqwest::Client,
    rest: &str,
    token: &str,
    side: &str,
    price: &str,
) -> i64 {
    let response = http
        .post(format!("{rest}/orders"))
        .bearer_auth(token)
        .json(&json!({
            "symbol": SYMBOL, "side": side, "order_type": "limit", "margin_mode": "cross", "price": price, "quantity": "1",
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

/// Waits until order `id` has `status` (an `OrderStatus` code).
async fn wait_status(pg: &PgPool, id: i64, status: lightning_model::OrderStatus) {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let stored: Option<i16> = sqlx::query_scalar("SELECT status FROM orders WHERE id = $1")
            .bind(id)
            .fetch_optional(pg)
            .await
            .expect("order status");
        if stored == Some(i16::from(status.code())) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "order {id}: want {status:?}, status is {stored:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// One stored fill, codes as stored.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Fill {
    liquidity: i16,
    order_id: i64,
    user_id: i64,
    side: i16,
    price_atoms: i64,
    quantity_atoms: i64,
    fee_atoms: i64,
    realized_pnl_atoms: i64,
}

/// The two fills of trade `trade_id` (maker first), once both landed;
/// panics if more than two exist.
async fn fills_of(pg: &PgPool, trade_id: i64) -> [Fill; 2] {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let rows: Vec<(i16, i64, i64, i16, i64, i64, i64, i64)> = sqlx::query_as(
            "SELECT liquidity, order_id, user_id, side, price_atoms, quantity_atoms, fee_atoms, realized_pnl_atoms
               FROM fills_readable WHERE symbol = $1 AND trade_id = $2 ORDER BY liquidity",
        )
        .bind(SYMBOL)
        .bind(trade_id)
        .fetch_all(pg)
        .await
        .expect("fills");
        assert!(rows.len() <= 2, "trade {trade_id}: {rows:?}");
        if rows.len() == 2 {
            let fill = |r: (i16, i64, i64, i16, i64, i64, i64, i64)| Fill {
                liquidity: r.0,
                order_id: r.1,
                user_id: r.2,
                side: r.3,
                price_atoms: r.4,
                quantity_atoms: r.5,
                fee_atoms: r.6,
                realized_pnl_atoms: r.7,
            };
            let fills = [fill(rows[0]), fill(rows[1])];
            eprintln!("fills-rows: trade {trade_id}: {fills:?}");
            return fills;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "trade {trade_id}: fills {rows:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The trade row: (buy order, sell order, taker side, price, quantity).
async fn trade_row(pg: &PgPool, trade_id: i64) -> (i64, i64, i16, i64, i64) {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let row: Option<(i64, i64, i16, i64, i64)> = sqlx::query_as(
            "SELECT buy_order_id, sell_order_id, taker_side, price_atoms, quantity_atoms
               FROM trades_readable WHERE symbol = $1 AND trade_id = $2",
        )
        .bind(SYMBOL)
        .bind(trade_id)
        .fetch_optional(pg)
        .await
        .expect("trade row");
        if let Some(row) = row {
            return row;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no trades row ({SYMBOL}, {trade_id})"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn insurance_fund(pg: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT balance_atoms FROM insurance_fund WHERE id = 1")
        .fetch_one(pg)
        .await
        .expect("insurance fund")
}

/// Waits until the stored insurance fund is `fund_before + fees` (the OMS
/// publishes fund deltas on its own schedule).
async fn expect_fund(pg: &PgPool, fund_before: i64, fees: i64, what: &str) {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let fund = insurance_fund(pg).await;
        if fund - fund_before == fees {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{what}: insurance fund moved {} but the fills' fees add up to {fees}",
            fund - fund_before
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Reads A's socket until the maker's ORDER_UPDATE for `maker_order` that
/// carries a trade id (and, with `public`, a TRADE_MSG of `SYMBOL`) has
/// arrived; the trade ids of the two, `0` when not asked for.
async fn ws_trade_ids(socket: &mut WsSocket, maker_order: i64, public: bool) -> (u64, u64) {
    use lightning_transport::wire::ws_sbe::{
        ORDER_UPDATE, TRADE_MSG, decode_order_update, sym8_to_str,
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let (mut update_id, mut trade_msg_id) = (0, 0);
    while update_id == 0 || (public && trade_msg_id == 0) {
        let frame = tokio::time::timeout_at(deadline, socket.read_frame())
            .await
            .unwrap_or_else(|_| panic!("ws: maker update id {update_id}, first non-zero TRADE_MSG id {trade_msg_id} after 15 s"))
            .expect("ws read");
        let payload = &frame.payload[..];
        match payload.first() {
            Some(&ORDER_UPDATE) => {
                if let Some(u) = decode_order_update(payload)
                    && u.order_id == maker_order as u64
                    && u.trade_id != 0
                {
                    update_id = u.trade_id;
                }
            }
            Some(&TRADE_MSG) if payload.len() == 49 && sym8_to_str(&payload[33..41]) == SYMBOL => {
                // A frame without an id (0) is not the trade's frame: skip it.
                let id = u64::from_le_bytes(payload[41..49].try_into().unwrap());
                if trade_msg_id == 0 {
                    trade_msg_id = id;
                }
            }
            _ => {}
        }
    }
    (update_id, trade_msg_id)
}

/// The scenario of the module docs: A (maker) and B are funded
/// `(user_id, token)` pairs, `rest` the REST base URL, `ws_port` the port
/// of the WS endpoint (`public`: it also serves public market data).
async fn scenario(
    pg: &PgPool,
    rest: &str,
    ws_port: u16,
    public: bool,
    a: &(i64, String),
    b: &(i64, String),
) {
    let http = http_client();
    let fund_before = insurance_fund(pg).await;
    let maker = i16::from(Liquidity::Maker.code());
    let taker = i16::from(Liquidity::Taker.code());
    let (buy, sell) = (i16::from(Side::Buy.code()), i16::from(Side::Sell.code()));

    // 1. A rests a sell, B takes it: both open a position.
    let path = if rest.ends_with("/api") { "/ws" } else { "/api/pri/v1/ws" };
    let mut socket = ws_connect_path(ws_port, &a.1, path).await;
    if public {
        let subscribe =
            json!({"type": "subscribe", "channels": [format!("trades.{SYMBOL}")]}).to_string();
        socket
            .write_frame(Frame::text(subscribe.into_bytes().into()))
            .await
            .expect("ws subscribe");
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let a_sell = rest_place(&http, rest, &a.1, "sell", "150").await;
    wait_status(pg, a_sell, lightning_model::OrderStatus::Open).await;
    let b_buy = rest_place(&http, rest, &b.1, "buy", "150").await;
    let first = 1;
    let [m, t] = fills_of(pg, first).await;
    assert_eq!(
        (m.liquidity, m.order_id, m.user_id, m.side),
        (maker, a_sell, a.0, sell),
        "{m:?}"
    );
    assert_eq!(
        (t.liquidity, t.order_id, t.user_id, t.side),
        (taker, b_buy, b.0, buy),
        "{t:?}"
    );
    for fill in [m, t] {
        assert_eq!(
            (fill.price_atoms, fill.quantity_atoms),
            (150 * ONE_USDT, QTY_ATOMS),
            "{fill:?}"
        );
        assert_eq!(
            fill.realized_pnl_atoms, 0,
            "an opening fill realizes nothing: {fill:?}"
        );
    }
    assert!(t.fee_atoms > 0, "the taker pays a fee: {t:?}");
    assert_eq!(
        trade_row(pg, first).await,
        (b_buy, a_sell, buy, 150 * ONE_USDT, QTY_ATOMS)
    );
    let (update_id, trade_msg_id) = ws_trade_ids(&mut socket, a_sell, public).await;
    assert_eq!(
        update_id, first as u64,
        "the maker's ORDER_UPDATE carries the fills row's trade id"
    );
    if public {
        assert_eq!(
            trade_msg_id, first as u64,
            "TRADE_MSG carries the fills row's trade id"
        );
    }
    let mut fees = m.fee_atoms + t.fee_atoms;
    expect_fund(pg, fund_before, fees, "trade 1").await;

    // 2. A bids higher, B sells into it: both close, B with a profit.
    let a_buy = rest_place(&http, rest, &a.1, "buy", "153").await;
    wait_status(pg, a_buy, lightning_model::OrderStatus::Open).await;
    let b_sell = rest_place(&http, rest, &b.1, "sell", "153").await;
    let second = 2;
    let [m, t] = fills_of(pg, second).await;
    assert_eq!(
        (m.liquidity, m.order_id, m.user_id, m.side),
        (maker, a_buy, a.0, buy),
        "{m:?}"
    );
    assert_eq!(
        (t.liquidity, t.order_id, t.user_id, t.side),
        (taker, b_sell, b.0, sell),
        "{t:?}"
    );
    // 1 × (153 − 150) = 3 USDT.
    assert_eq!(
        t.realized_pnl_atoms,
        3 * ONE_USDT,
        "B closes its long: {t:?}"
    );
    assert_eq!(
        m.realized_pnl_atoms,
        -3 * ONE_USDT,
        "A closes its short: {m:?}"
    );
    assert_eq!(
        trade_row(pg, second).await,
        (a_buy, b_sell, sell, 153 * ONE_USDT, QTY_ATOMS)
    );
    fees += m.fee_atoms + t.fee_atoms;
    expect_fund(pg, fund_before, fees, "trade 2").await;

    // 3. A trades with itself: still one fill per side.
    let a_rest = rest_place(&http, rest, &a.1, "sell", "153").await;
    wait_status(pg, a_rest, lightning_model::OrderStatus::Open).await;
    let a_take = rest_place(&http, rest, &a.1, "buy", "153").await;
    let third = 3;
    let [m, t] = fills_of(pg, third).await;
    assert_eq!(
        (m.liquidity, m.order_id, m.user_id, m.side),
        (maker, a_rest, a.0, sell),
        "{m:?}"
    );
    assert_eq!(
        (t.liquidity, t.order_id, t.user_id, t.side),
        (taker, a_take, a.0, buy),
        "{t:?}"
    );
    assert_eq!(
        trade_row(pg, third).await,
        (a_take, a_rest, buy, 153 * ONE_USDT, QTY_ATOMS)
    );
    fees += m.fee_atoms + t.fee_atoms;
    expect_fund(pg, fund_before, fees, "trade 3").await;

    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM fills_readable WHERE symbol = $1")
        .bind(SYMBOL)
        .fetch_one(pg)
        .await
        .expect("fill count");
    assert_eq!(rows, 6, "two fills per trade, three trades");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn single_desk_fills() {
    let (control_port, desk_port) = (free_port(), free_port());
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
        let user = seeded_user(&pg, &format!("fills_rows_desk_{run}_{i}@lightning.test")).await;
        if user.0 % 4 == 0 {
            transfer_to_trading(&http, &rest, &user.1, WALLET_ATOMS).await;
            users.push(user);
            if users.len() == 2 {
                break;
            }
        }
    }
    assert_eq!(users.len(), 2, "need two shard-0 users");

    scenario(&pg, &format!("{rest}/api"), desk_port, true, &users[0], &users[1]).await;
    println!("FILLS-ROWS-TEST-RAN single_desk_fills");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_fills() {
    let mut stack = catalog_fixture::Fixture::start();
    let pg = db::create_pool_sized(&stack.env["DATABASE_URL"], 4).await.unwrap();
    for (key, value) in [
        ("SYMBOLS", SYMBOL), ("EXCHANGE_JWT_SECRET", JWT), ("PG_WRITER_FLUSH_MS", "20"),
        ("ENGINE_IDLE_SPINS", "1000"), ("ENGINE_PRICE_BAND_BPS", "1000"),
    ] {
        stack.env.insert(key.to_owned(), value.to_owned());
    }
    let gateway_port = free_port();
    let mgmt_ports = [free_port(), free_port()];
    // Two OMS shards: even user ids on shard 0, odd ones on shard 1.
    let two_shards = ("OMS_SHARD_COUNT", "2".to_string());
    let _engine = stack.spawn(
        "exchange-engine",
        &[two_shards.clone()],
    );
    let _pg_writer = stack.spawn("pg-writer", &[two_shards.clone()]);
    let http = http_client();
    let mut shards = Vec::new();
    for (shard, port) in mgmt_ports.iter().enumerate() {
        shards.push(stack.spawn(
            "oms",
            &[
                two_shards.clone(),
                ("OMS_SHARD_ID", shard.to_string()),
                ("OMS_GATEWAY_IDS", "7".into()),
                ("MGMT_ADDR", format!("127.0.0.1:{port}")),
                ("OMS_MGMT_TOKEN", MGMT_TOKEN.into()),
            ],
        ));
        wait_ok(
            &http,
            &format!("http://127.0.0.1:{port}/mgmt/v1/health"),
            Some(MGMT_TOKEN),
        )
        .await;
    }
    let _gateway = stack.spawn(
        "gateway",
        &[
            two_shards,
            ("GATEWAY_ID", "7".into()),
            ("GATEWAY_ADDR", format!("127.0.0.1:{gateway_port}")),
        ],
    );
    let rest = format!("http://127.0.0.1:{gateway_port}");
    wait_ok(&http, &format!("{rest}/health"), None).await;

    // A on shard 0 (the maker), B on shard 1 (the taker); created after the
    // shards booted, funded through the owner's management port.
    let run = uuid::Uuid::new_v4().simple().to_string();
    let (mut a, mut b) = (None, None);
    for i in 0..8 {
        let user = seeded_user(&pg, &format!("fills_rows_split_{run}_{i}@lightning.test")).await;
        let slot = if user.0 % 2 == 0 { &mut a } else { &mut b };
        if slot.is_none() {
            let mgmt = format!("http://127.0.0.1:{}", mgmt_ports[(user.0 % 2) as usize]);
            mgmt_fund(&http, &pg, &mgmt, user.0).await;
            *slot = Some(user);
        }
        if a.is_some() && b.is_some() {
            break;
        }
    }
    let (a, b) = (a.expect("a shard-0 user"), b.expect("a shard-1 user"));

    scenario(&pg, &format!("{rest}/api/pri/v1"), gateway_port, false, &a, &b).await;
    println!("FILLS-ROWS-TEST-RAN split_fills");
}
