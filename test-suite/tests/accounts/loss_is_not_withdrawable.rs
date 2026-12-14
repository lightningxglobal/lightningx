//! Acceptance for the funding (wallet) / trading (margin) account split,
//! against the real topology: driver+archive → exchange-engine → pg-writer
//! → desk-server (REST + WebSocket).
//!
//! 1. Money lost in the trading account cannot be withdrawn from the
//!    wallet: only what is left there can be transferred back, and only
//!    that can leave the wallet.
//! 2. Unrealised profit is never transferable, also not after the desk is
//!    SIGKILLed and restarted (the restart must not fold it into cash), and
//!    until the first mark arrives after the restart no transfer out is
//!    allowed at all.
//!
//! Skips when java/jar or PG is unavailable.

#[path = "../service_bin/mod.rs"]
mod service_bin;

#[path = "../common/mod.rs"]
mod common;

use std::process::{Command, Stdio};
use std::time::Duration;

use common::*;
use lightning_infra::db;
use serde_json::{Value, json};
use uuid::Uuid;

const SYMBOL: &str = "BTC_USDT";
const QTY: f64 = 0.01;
const JWT: &str = "loss-is-not-withdrawable-secret-0123456789abcdef0123456789abcdef";
const ONE_USDT: i64 = 100_000_000;
/// What registration puts in the wallet.
const WALLET_GRANT: i64 = 10_000 * ONE_USDT;
/// The desk's default flat withdrawal fee (`WITHDRAW_FEE_ATOMS`).
const WITHDRAW_FEE: i64 = ONE_USDT;

struct Stack {
    desk_port: u16,
    aeron_dir: String,
    control: String,
}

impl Stack {
    fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.desk_port)
    }

    fn spawn(&self, name: &'static str, extra: &[(&str, &str)]) -> ProcGuard {
        let mut cmd = Command::new(service_bin::path(name));
        cmd.env("DATABASE_URL", pg_url())
            .env("AERON_DIR", &self.aeron_dir)
            .env("EXCHANGE_ARCHIVE_CONTROL", &self.control)
            .env("SYMBOLS", SYMBOL)
            .env("RUST_LOG", "warn")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for (key, value) in extra {
            cmd.env(key, value);
        }
        ProcGuard::spawn(name, &mut cmd).expect(name)
    }

    /// No public market data (`DESK_PUBLIC_MARKET_DATA` unset): marks come
    /// only from `/api/debug/mark-price`, so nothing races the test.
    /// Maker fills still settle (the trade stream is always consumed by a
    /// single desk).
    fn spawn_desk(&self) -> ProcGuard {
        let log = std::env::temp_dir().join(format!(
            "loss-withdraw-desk-{}-{}.log",
            self.desk_port,
            std::process::id()
        ));
        eprintln!("desk log: {}", log.display());
        let mut cmd = Command::new(service_bin::path("desk-server"));
        cmd.env("DATABASE_URL", pg_url())
            .env(
                "REDIS_URL",
                std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/0".into()),
            )
            .env("AERON_DIR", &self.aeron_dir)
            .env("EXCHANGE_ARCHIVE_CONTROL", &self.control)
            .env("SYMBOLS", SYMBOL)
            .env("DESK_PORT", self.desk_port.to_string())
            .env("DESK_ID", "0")
            .env("EXCHANGE_JWT_SECRET", JWT)
            .env("TEST_ENDPOINTS", "1")
            .env("RUST_LOG", "info")
            .stdout(
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&log)
                    .map(Stdio::from)
                    .unwrap_or(Stdio::null()),
            )
            .stderr(Stdio::null());
        ProcGuard::spawn("desk-server", &mut cmd).expect("desk-server")
    }

    async fn wait_rest_up(&self, http: &reqwest::Client) {
        let deadline = std::time::Instant::now() + Duration::from_secs(40);
        loop {
            if let Ok(r) = http
                .get(format!("{}/api/tickers", self.base()))
                .send()
                .await
                && r.status().is_success()
            {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "desk REST never came up"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
}

/// Starts driver, engine, pg-writer and desk, or `None` to skip. The
/// returned guards keep the processes alive; the drill lock serialises
/// this with the other full-topology drills. Bind them in this order so
/// the processes die before the lock is released.
async fn start(
    control_port: u16,
    desk_port: u16,
) -> Option<(
    sqlx::PgPool,
    Stack,
    DrillGuard,
    DriverGuard,
    Vec<ProcGuard>,
    ProcGuard,
)> {
    let Some(jar) = jar_path() else {
        eprintln!("skip: aeron-all jar not found");
        return None;
    };
    let Some(pg) = db::create_pool_sized(&pg_url(), 4).await.ok() else {
        eprintln!("skip: no PG");
        return None;
    };
    // The two tests of this binary run in parallel and share the database:
    // take the drill lock before anything touches it (concurrent first-time
    // migrations race on creating `_schema_migrations`).
    let drill = DrillGuard::acquire();
    db::run_migrations(&pg).await.expect("migrations");
    let Ok(driver) = start_archiving_driver(&jar, control_port) else {
        eprintln!("skip: cannot start ArchivingMediaDriver");
        return None;
    };
    // Shared database: open orders other tests left behind would be
    // preloaded by the desk, and a persisted funding schedule could settle
    // funding (against other tests' positions) in the middle of this test.
    // Close the former and drop the latter; orders are never deleted.
    // Only this test's symbol (its stack's single SYMBOLS value): other
    // symbols' open orders belong to other tests.
    sqlx::query("UPDATE orders SET status = 5, reason = 2, updated_at = NOW() WHERE status IN (1, 2, 3) AND instrument_id = instrument_id_of($1)")
        .bind(SYMBOL)
        .execute(&pg)
        .await
        .expect("close leftover open orders");
    sqlx::query("DELETE FROM funding_state WHERE instrument_id = instrument_id_of($1)")
        .bind(SYMBOL)
        .execute(&pg)
        .await
        .expect("reset funding schedule");

    let stack = Stack {
        desk_port,
        aeron_dir: driver.aeron_dir.clone(),
        control: driver.control_channel.clone(),
    };
    let engine = stack.spawn("exchange-engine", &[("ENGINE_IDLE_SPINS", "1000")]);
    let pg_writer = stack.spawn(
        "pg-writer",
        &[("PG_RECONCILE_SECS", "0"), ("PG_WRITER_FLUSH_MS", "20")],
    );
    let desk = stack.spawn_desk();
    Some((pg, stack, drill, driver, vec![engine, pg_writer], desk))
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(DRILL_HTTP_TIMEOUT)
        .build()
        .unwrap()
}

async fn register_login(http: &reqwest::Client, base: &str, email: &str) -> String {
    let _ = http
        .post(format!("{base}/api/auth/register"))
        .json(&json!({"email": email, "password": "loss_pw_123456"}))
        .send()
        .await
        .expect("register");
    let resp: Value = http
        .post(format!("{base}/api/auth/login"))
        .json(&json!({"email": email, "password": "loss_pw_123456"}))
        .send()
        .await
        .expect("login")
        .json()
        .await
        .expect("login json");
    resp["token"].as_str().expect("token").to_string()
}

/// Two fresh users owned by desk 0 (`user_id % 4 == 0`): (id, token).
async fn two_desk0_users(
    http: &reqwest::Client,
    pg: &sqlx::PgPool,
    base: &str,
    prefix: &str,
) -> [(i64, String); 2] {
    let run = Uuid::new_v4().simple().to_string();
    let mut owned = Vec::new();
    for i in 0..16 {
        let email = format!("{prefix}_{run}_{i}@lightning.test");
        let token = register_login(http, base, &email).await;
        let uid: i64 = sqlx::query_scalar("SELECT id FROM users WHERE email = $1")
            .bind(&email)
            .fetch_one(pg)
            .await
            .expect("uid");
        if uid % 4 == 0 {
            owned.push((uid, token));
            if owned.len() == 2 {
                let second = owned.pop().unwrap();
                return [owned.pop().unwrap(), second];
            }
        }
    }
    panic!("needed two desk-0 users out of 16 registrations");
}

/// `POST /api/orders` with a limit order; the response status and body.
async fn place_limit(
    http: &reqwest::Client,
    base: &str,
    token: &str,
    side: &str,
    price: f64,
) -> (reqwest::StatusCode, Value) {
    let resp = http
        .post(format!("{base}/api/orders"))
        .bearer_auth(token)
        .json(&json!({"symbol": SYMBOL, "side": side, "order_type": "limit", "price": price.to_string(), "quantity": QTY.to_string()}))
        .send()
        .await
        .expect("place order");
    (resp.status(), resp.json().await.unwrap_or(Value::Null))
}

async fn place_ok(http: &reqwest::Client, base: &str, token: &str, side: &str, price: f64) {
    let (status, body) = place_limit(http, base, token, side, price).await;
    assert!(
        status.is_success(),
        "{side} at {price} rejected: {status} {body}"
    );
}

#[derive(Clone, Copy)]
enum Auth<'a> {
    Bearer(&'a str),
    ApiKey(&'a str),
}

fn authed(req: reqwest::RequestBuilder, auth: Auth<'_>) -> reqwest::RequestBuilder {
    match auth {
        Auth::Bearer(token) => req.bearer_auth(token),
        Auth::ApiKey(key) => req.header("X-API-KEY", key),
    }
}

/// `POST /api/transfers`; the JSON reply (HTTP 200 for every outcome).
async fn transfer(
    http: &reqwest::Client,
    base: &str,
    auth: Auth<'_>,
    direction: &str,
    amount: i64,
    client: &str,
) -> Value {
    let resp = authed(http.post(format!("{base}/api/transfers")), auth)
        .json(&json!({
            "direction": direction,
            "amount": lightning_domain::money::AmountAtoms::from_atoms(amount).to_decimal_string(),
            "client_transfer_id": client,
        }))
        .send()
        .await
        .expect("transfer");
    assert!(
        resp.status().is_success(),
        "transfer {client}: HTTP {}",
        resp.status()
    );
    resp.json().await.expect("transfer json")
}

/// Asserts the transfer was refused with `reason`.
fn assert_rejected(reply: &Value, reason: &str) {
    assert_eq!(
        (reply["status"].as_str(), reply["reject_reason"].as_str()),
        (Some("rejected"), Some(reason)),
        "expected a {reason} refusal: {reply}"
    );
}

/// Waits until `GET /api/transfers` shows `client` as done.
async fn wait_transfer_done(http: &reqwest::Client, base: &str, auth: Auth<'_>, client: &str) {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let listed: Value = authed(http.get(format!("{base}/api/transfers")), auth)
            .send()
            .await
            .expect("list transfers")
            .json()
            .await
            .expect("list transfers json");
        let status = listed["transfers"]
            .as_array()
            .and_then(|rows| rows.iter().find(|r| r["client_transfer_id"] == client))
            .map(|r| r["status"].clone());
        if status.as_ref().is_some_and(|s| s == "done") {
            return;
        }
        assert!(
            status.as_ref().is_none_or(|s| s == "pending"),
            "transfer {client} failed: {listed}"
        );
        assert!(
            std::time::Instant::now() < deadline,
            "transfer {client} not done after 15 s: {listed}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// `GET /api/trading-account` (decimal strings), in atoms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TradingAccount {
    equity: i64,
    available: i64,
    used_margin: i64,
    order_margin: i64,
    unrealized_pnl: i64,
    transferable: i64,
}

async fn trading_account(http: &reqwest::Client, base: &str, auth: Auth<'_>) -> TradingAccount {
    let v: Value = authed(http.get(format!("{base}/api/trading-account")), auth)
        .send()
        .await
        .expect("trading account")
        .json()
        .await
        .expect("trading account json");
    let field = |name: &str| {
        v[name]
            .as_str()
            .and_then(|s| lightning_domain::money::AmountAtoms::from_decimal_str(s).ok())
            .map(|a| a.atoms())
            .unwrap_or_else(|| panic!("{name} missing: {v}"))
    };
    TradingAccount {
        equity: field("equity"),
        available: field("available"),
        used_margin: field("used_margin"),
        order_margin: field("order_margin"),
        unrealized_pnl: field("unrealized_pnl"),
        transferable: field("transferable"),
    }
}

async fn wallet_atoms(pg: &sqlx::PgPool, user: i64) -> i64 {
    sqlx::query_scalar("SELECT balance_atoms FROM accounts WHERE user_id = $1 AND asset = 'USDT'")
        .bind(user)
        .fetch_one(pg)
        .await
        .expect("wallet")
}

async fn position_lots(pg: &sqlx::PgPool, user: i64) -> i64 {
    sqlx::query_scalar("SELECT COALESCE(SUM(qty_lots), 0)::bigint FROM positions_readable WHERE user_id = $1 AND symbol = $2")
        .bind(user)
        .bind(SYMBOL)
        .fetch_one(pg)
        .await
        .expect("position")
}

async fn wait_position(pg: &sqlx::PgPool, user: i64, open: bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while (position_lots(pg, user).await != 0) != open {
        assert!(
            std::time::Instant::now() < deadline,
            "position of {user} never became open={open} in PG"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn withdraw(
    http: &reqwest::Client,
    base: &str,
    token: &str,
    amount: i64,
) -> (reqwest::StatusCode, Value) {
    let resp = http
        .post(format!("{base}/api/withdrawals"))
        .bearer_auth(token)
        .json(&json!({"asset": "USDT", "chain": "test", "to_address": "Ttest",
                      "amount": lightning_domain::money::AmountAtoms::from_atoms(amount).to_decimal_string()}))
        .send()
        .await
        .expect("withdraw");
    (resp.status(), resp.json().await.unwrap_or(Value::Null))
}

async fn force_mark(http: &reqwest::Client, base: &str, price: f64) {
    let r = http
        .post(format!("{base}/api/debug/mark-price"))
        .json(&json!({"symbol": SYMBOL, "price": price}))
        .send()
        .await
        .expect("force mark");
    assert!(
        r.status().is_success(),
        "debug mark rejected: {}",
        r.status()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn realized_loss_is_not_withdrawable() {
    let Some((pg, stack, _drill, _driver, _procs, _desk)) = start(free_port(), free_port()).await
    else {
        return;
    };
    let base = stack.base();
    let http = http_client();
    stack.wait_rest_up(&http).await;

    let [(loser_id, loser), (other_id, other)] =
        two_desk0_users(&http, &pg, &base, "loss_wd").await;
    let run = Uuid::new_v4().simple().to_string();
    assert_eq!(
        wallet_atoms(&pg, loser_id).await,
        WALLET_GRANT,
        "registration funds the wallet"
    );
    let before = funds_on_record(&pg, &[loser_id, other_id]).await;
    assert_eq!(
        before.users_total(),
        2 * WALLET_GRANT,
        "only the registration grants so far: {before:?}"
    );
    let mut socket = ws_connect(stack.desk_port, &loser).await;

    // The wallet does not back orders.
    let (status, body) = place_limit(&http, &base, &loser, "buy", 50_000.0).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (
            reqwest::StatusCode::BAD_REQUEST,
            Some("insufficient_margin")
        ),
        "an order before any transfer must be refused: {body}"
    );

    // Everything in, with an API key (what the tools use).
    let api_key = format!("ak_loss_{run}");
    sqlx::query(
        "INSERT INTO api_keys (api_key, user_id, description) VALUES ($1, $2, 'loss acceptance')",
    )
    .bind(&api_key)
    .bind(loser_id)
    .execute(&pg)
    .await
    .expect("api key");
    let key = Auth::ApiKey(&api_key);
    let client_in = format!("loss-in-{run}");
    let reply = transfer(&http, &base, key, "to_trading", WALLET_GRANT, &client_in).await;
    assert!(
        reply["status"] == "pending" || reply["status"] == "done",
        "transfer in refused: {reply}"
    );
    wait_transfer_done(&http, &base, key, &client_in).await;
    let funded = trading_account(&http, &base, key).await;
    assert_eq!(
        funded,
        trading_account(&http, &base, Auth::Bearer(&loser)).await,
        "API key and JWT see one account"
    );
    assert_eq!(
        (funded.equity, funded.available, funded.transferable),
        (WALLET_GRANT, WALLET_GRANT, WALLET_GRANT)
    );
    assert_eq!(wallet_atoms(&pg, loser_id).await, 0);
    ws_account_update(&mut socket, Duration::from_secs(5), |u| {
        (u.0, u.1) == (funded.equity, funded.available)
    })
    .await;
    eprintln!("loss-wd: transfer in pushed to the WebSocket");

    transfer_to_trading(&http, &base, &other, WALLET_GRANT).await;

    // Open long 0.01 at 50,000, close at 40,000: a 100 USDT realised loss.
    place_ok(&http, &base, &other, "sell", 50_000.0).await; // rests
    place_ok(&http, &base, &loser, "buy", 50_000.0).await; // crosses
    wait_position(&pg, loser_id, true).await;
    place_ok(&http, &base, &loser, "sell", 40_000.0).await; // rests
    place_ok(&http, &base, &other, "buy", 40_000.0).await; // crosses
    wait_position(&pg, loser_id, false).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let closed = loop {
        let view = trading_account(&http, &base, Auth::Bearer(&loser)).await;
        if (view.used_margin, view.order_margin, view.unrealized_pnl) == (0, 0, 0) {
            break view;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "trading account never settled flat: {view:?}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    eprintln!("loss-wd: closed flat: {closed:?}");
    assert_eq!(
        wallet_atoms(&pg, loser_id).await,
        0,
        "fills must not touch the wallet"
    );
    assert_eq!(
        closed.transferable, closed.equity,
        "flat and no orders: all equity is transferable"
    );
    assert!(
        closed.equity <= WALLET_GRANT - 100 * ONE_USDT,
        "the 100 USDT loss (plus fees) must have left the trading account: {closed:?}"
    );
    ws_account_update(&mut socket, Duration::from_secs(5), |u| {
        (u.0, u.1) == (closed.equity, closed.available)
    })
    .await;
    eprintln!("loss-wd: fills pushed to the WebSocket");

    // Back to the wallet: one atom more than is left is refused.
    let left = closed.transferable;
    let reply = transfer(
        &http,
        &base,
        Auth::Bearer(&loser),
        "to_funding",
        left + 1,
        &format!("loss-out-over-{run}"),
    )
    .await;
    assert_rejected(&reply, "insufficient_transferable");
    let client_out = format!("loss-out-{run}");
    let reply = transfer(
        &http,
        &base,
        Auth::Bearer(&loser),
        "to_funding",
        left,
        &client_out,
    )
    .await;
    assert!(
        reply["status"] == "pending" || reply["status"] == "done",
        "transfer out refused: {reply}"
    );
    wait_transfer_done(&http, &base, Auth::Bearer(&loser), &client_out).await;
    assert_eq!(
        wallet_atoms(&pg, loser_id).await,
        left,
        "the wallet holds exactly what the trading account had left"
    );
    assert_eq!(
        trading_account(&http, &base, Auth::Bearer(&loser))
            .await
            .equity,
        0
    );

    // Only that leaves the wallet (the fee comes on top of the amount).
    let (status, body) = withdraw(&http, &base, &loser, left - WITHDRAW_FEE + 1).await;
    assert!(
        !status.is_success(),
        "withdrew more than the wallet holds: {status} {body}"
    );
    let (status, body) = withdraw(&http, &base, &loser, left - WITHDRAW_FEE).await;
    assert!(
        status.is_success(),
        "the whole wallet less the fee must be withdrawable: {status} {body}"
    );

    // Conservation over the two users: what registration paid in is in a
    // wallet (a withdrawal hold is still in the balance), in trading cash,
    // in flight to trading, or in the insurance fund (trading fees). The
    // realised PnL moved from one user's cash to the other's. PG lags
    // memory, so wait for it to converge, then require it exactly.
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let now = funds_on_record(&pg, &[loser_id, other_id]).await;
        let total = now.users_total() + (now.insurance - before.insurance);
        if total == 2 * WALLET_GRANT {
            eprintln!(
                "loss-wd: conserved: {now:?} (insurance before {})",
                before.insurance
            );
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "funds not conserved: {now:?}, insurance before {}, total {total} != {}",
            before.insurance,
            2 * WALLET_GRANT
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    println!("LOSS-WITHDRAW-TEST-RAN");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unrealized_profit_is_not_transferable_after_restart() {
    let Some((pg, stack, _drill, _driver, _procs, mut desk)) =
        start(free_port(), free_port()).await
    else {
        return;
    };
    let base = stack.base();
    let http = http_client();
    stack.wait_rest_up(&http).await;

    let [(buyer_id, buyer), (_, seller)] = two_desk0_users(&http, &pg, &base, "upnl_rs").await;
    let run = Uuid::new_v4().simple().to_string();
    transfer_to_trading(&http, &base, &buyer, WALLET_GRANT).await;
    transfer_to_trading(&http, &base, &seller, WALLET_GRANT).await;

    // Long 0.01 at 50,000, then the mark rises to 55,000: +50 USDT floating.
    place_ok(&http, &base, &seller, "sell", 50_000.0).await;
    place_ok(&http, &base, &buyer, "buy", 50_000.0).await;
    wait_position(&pg, buyer_id, true).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while trading_account(&http, &base, Auth::Bearer(&buyer))
        .await
        .used_margin
        == 0
    {
        assert!(
            std::time::Instant::now() < deadline,
            "the buyer's fill never reached the trading account"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    force_mark(&http, &base, 55_000.0).await;
    let marked = trading_account(&http, &base, Auth::Bearer(&buyer)).await;
    eprintln!("upnl-rs: marked before restart: {marked:?}");
    assert!(
        marked.unrealized_pnl > 0,
        "the mark rise must show a floating profit: {marked:?}"
    );
    assert_eq!(
        marked.transferable, marked.available,
        "floating profit is not transferable: {marked:?}"
    );
    assert_eq!(
        marked.transferable,
        marked.equity - marked.unrealized_pnl - marked.used_margin - marked.order_margin,
        "transferable is cash less margin: {marked:?}"
    );
    let reply = transfer(
        &http,
        &base,
        Auth::Bearer(&buyer),
        "to_funding",
        marked.transferable + 1,
        &format!("upnl-over-1-{run}"),
    )
    .await;
    assert_rejected(&reply, "insufficient_transferable");

    // The cash the restart must restore is durable before the kill.
    let cash = marked.equity - marked.unrealized_pnl;
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let stored: Option<i64> =
            sqlx::query_scalar("SELECT cash_atoms FROM risk_accounts WHERE user_id = $1")
                .bind(buyer_id)
                .fetch_optional(&pg)
                .await
                .expect("risk account")
                .flatten();
        if stored == Some(cash) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "cash {cash} never reached PG (stored {stored:?})"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    desk.kill9();
    tokio::time::sleep(Duration::from_millis(300)).await;
    desk = stack.spawn_desk();
    stack.wait_rest_up(&http).await;

    // No mark since the restart: the floating loss is unknown, nothing leaves.
    let reply = transfer(
        &http,
        &base,
        Auth::Bearer(&buyer),
        "to_funding",
        ONE_USDT,
        &format!("upnl-unmarked-{run}"),
    )
    .await;
    assert_rejected(&reply, "no_mark_price");

    force_mark(&http, &base, 55_000.0).await;
    let after = trading_account(&http, &base, Auth::Bearer(&buyer)).await;
    eprintln!("upnl-rs: marked after restart: {after:?}");
    assert_eq!(
        after, marked,
        "the restart must restore the same account, profit still floating only"
    );
    let reply = transfer(
        &http,
        &base,
        Auth::Bearer(&buyer),
        "to_funding",
        after.transferable + 1,
        &format!("upnl-over-2-{run}"),
    )
    .await;
    assert_rejected(&reply, "insufficient_transferable");
    let client_out = format!("upnl-out-{run}");
    let reply = transfer(
        &http,
        &base,
        Auth::Bearer(&buyer),
        "to_funding",
        after.transferable,
        &client_out,
    )
    .await;
    assert!(
        reply["status"] == "pending" || reply["status"] == "done",
        "transfer out refused: {reply}"
    );
    wait_transfer_done(&http, &base, Auth::Bearer(&buyer), &client_out).await;
    assert_eq!(wallet_atoms(&pg, buyer_id).await, after.transferable);
    drop(desk);
    println!("UPNL-RESTART-TEST-RAN");
}
