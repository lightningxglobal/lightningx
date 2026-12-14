//! Task 8 — the OMS management port end to end: matching engine, pg-writer
//! and one split-mode OMS shard (0 of 2), driven over HTTP only. Transfers
//! run on the owning order worker; a transfer whose frame is stuck behind a
//! stopped pg-writer, across an OMS SIGKILL + immediate restart, credits
//! the wallet once and debits the trading account once.

#[path = "../service_bin/mod.rs"]
mod service_bin;

#[path = "../common/mod.rs"]
mod common;

use std::process::{Command, Stdio};
use std::time::Duration;

use common::*;
use lightning_domain::money::AmountAtoms;
use lightning_infra::db;
use serde_json::{Value, json};
use sqlx::PgPool;

static CONTROL_PORT: common::LazyPort = common::LazyPort::new();
static MGMT_PORT: common::LazyPort = common::LazyPort::new();
const SYMBOL: &str = "BTC_USDT";
const TOKEN: &str = "oms-mgmt-transfer-token-0123456789abcdef0123456789";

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
        .env("OMS_SHARD_COUNT", "2")
        .env("PG_RECONCILE_SECS", "0")
        .env("RUST_LOG", "warn")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (key, value) in extra {
        cmd.env(key, value);
    }
    ProcGuard::spawn(name, &mut cmd).expect(name)
}

fn spawn_oms(aeron_dir: &str, control: &str) -> ProcGuard {
    spawn(
        "oms",
        aeron_dir,
        control,
        &[
            ("OMS_SHARD_ID", "0".into()),
            ("OMS_GATEWAY_IDS", "7".into()),
            ("MGMT_ADDR", format!("127.0.0.1:{MGMT_PORT}")),
            ("OMS_MGMT_TOKEN", TOKEN.into()),
        ],
    )
}

fn signal(proc: &ProcGuard, sig: &str) {
    let pid = proc.pid().expect("process running").to_string();
    let status = Command::new("kill")
        .args([sig, &pid])
        .status()
        .expect("kill");
    assert!(status.success(), "kill {sig} {pid}");
}

fn url(path: &str) -> String {
    format!("http://127.0.0.1:{MGMT_PORT}{path}")
}

async fn wait_mgmt_up(http: &reqwest::Client) {
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(r) = http
            .get(url("/mgmt/v1/health"))
            .bearer_auth(TOKEN)
            .send()
            .await
            && r.status().is_success()
        {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "OMS management port never came up"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn transfer(
    http: &reqwest::Client,
    user: i64,
    direction: &str,
    amount: i64,
    client: &str,
) -> Value {
    let body = json!({"user_id": user, "direction": direction, "amount_atoms": amount, "client_transfer_id": client});
    let response = http
        .post(url("/mgmt/v1/transfers"))
        .bearer_auth(TOKEN)
        .json(&body)
        .send()
        .await
        .expect("post");
    assert!(
        response.status().is_success(),
        "transfer {client}: {}",
        response.status()
    );
    response.json().await.expect("transfer json")
}

async fn equity(http: &reqwest::Client, user: i64) -> i64 {
    let account: Value = http
        .get(url(&format!("/mgmt/v1/trading-account?user_id={user}")))
        .bearer_auth(TOKEN)
        .send()
        .await
        .expect("trading account")
        .json()
        .await
        .expect("trading account json");
    let equity = account["equity"]
        .as_str()
        .expect("equity is a decimal string");
    AmountAtoms::from_decimal_str(equity)
        .expect("equity decimal")
        .atoms()
}

async fn wallet(pg: &PgPool, user: i64) -> i64 {
    sqlx::query_scalar("SELECT balance_atoms FROM accounts WHERE user_id = $1 AND asset = 'USDT'")
        .bind(user)
        .fetch_one(pg)
        .await
        .expect("wallet")
}

/// Wallet plus trading cash as stored, in one snapshot. A Pending transfer
/// out has changed neither, so this sum stays at what was paid in.
async fn wallet_plus_cash(pg: &PgPool, user: i64) -> i64 {
    sqlx::query_scalar(
        "SELECT (SELECT balance_atoms FROM accounts WHERE user_id = $1 AND asset = 'USDT')
              + COALESCE((SELECT cash_atoms FROM risk_accounts WHERE user_id = $1), 0)",
    )
    .bind(user)
    .fetch_one(pg)
    .await
    .expect("wallet plus cash")
}

async fn status(pg: &PgPool, id: i64) -> i16 {
    sqlx::query_scalar("SELECT status FROM transfers WHERE id = $1")
        .bind(id)
        .fetch_one(pg)
        .await
        .expect("transfer row")
}

async fn wait_done(pg: &PgPool, id: i64, within: Duration) {
    let deadline = std::time::Instant::now() + within;
    while status(pg, id).await != i16::from(lightning_model::TransferStatus::Done.code()) {
        assert!(
            std::time::Instant::now() < deadline,
            "transfer {id} never turned Done"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// A fresh user on OMS shard 0 (even id) with `atoms` in the wallet.
async fn shard0_user(pg: &PgPool, run: &str, atoms: i64) -> i64 {
    for i in 0..8 {
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO users (email, password_hash) VALUES ($1, 'x') RETURNING id",
        )
        .bind(format!("oms_mgmt_{run}_{i}@lightning.test"))
        .fetch_one(pg)
        .await
        .expect("user");
        if id % 2 == 0 {
            sqlx::query("INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms) VALUES ($1, 'USDT', $2, 0)")
                .bind(id)
                .bind(atoms)
                .execute(pg)
                .await
                .expect("wallet");
            return id;
        }
    }
    panic!("no even user id in 8 tries");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transfers_over_the_management_port() {
    let Some(jar) = jar_path() else {
        eprintln!("skip: aeron-all jar not found");
        return;
    };
    let Some(pg) = db::create_pool_sized(&pg_url(), 4).await.ok() else {
        eprintln!("skip: no PG");
        return;
    };
    db::run_migrations(&pg).await.expect("migrations");
    let _drill_guard = DrillGuard::acquire();
    let Ok(driver) = start_archiving_driver(&jar, CONTROL_PORT.get()) else {
        eprintln!("skip: cannot start ArchivingMediaDriver");
        return;
    };
    let (aeron_dir, control) = (driver.aeron_dir.clone(), driver.control_channel.clone());
    // Shared database: this run's engine starts order ids at 1 again, and
    // the OMS boot matches open orders to trades by bare order id, so an
    // open order another test left behind would meet that test's trades
    // and stop the boot. Close leftovers; orders are never deleted.
    // Only this test's symbol (its stack's single SYMBOLS value): other
    // symbols' open orders belong to other tests.
    sqlx::query("UPDATE orders SET status = 5, reason = 2, updated_at = NOW() WHERE status IN (1, 2, 3) AND instrument_id = instrument_id_of($1)")
        .bind(SYMBOL)
        .execute(&pg)
        .await
        .expect("close leftover open orders");

    let _engine = spawn(
        "exchange-engine",
        &aeron_dir,
        &control,
        &[("ENGINE_IDLE_SPINS", "1000".into())],
    );
    let mut pg_writer = spawn("pg-writer", &aeron_dir, &control, &[]);
    let mut oms = spawn_oms(&aeron_dir, &control);
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    wait_mgmt_up(&http).await;

    // Created after the OMS booted; its trading account starts at zero.
    let run = uuid::Uuid::new_v4().simple().to_string();
    let user = shard0_user(&pg, &run, 1_000_000).await;

    // Token required.
    let anonymous = http
        .get(url("/mgmt/v1/health"))
        .send()
        .await
        .expect("health")
        .status();
    assert_eq!(anonymous, reqwest::StatusCode::UNAUTHORIZED);
    let health: Value = http
        .get(url("/mgmt/v1/health"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        health,
        json!({"status": "ok", "service": "oms", "shard": 0, "marks_fresh": false})
    );
    let no_token = http
        .post(url("/mgmt/v1/transfers"))
        .json(&json!({"user_id": user, "direction": "to_trading", "amount_atoms": 1, "client_transfer_id": "x"}))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(no_token, reqwest::StatusCode::UNAUTHORIZED);

    // A user of shard 1.
    let misdirected = http
        .post(url("/mgmt/v1/transfers"))
        .bearer_auth(TOKEN)
        .json(&json!({"user_id": user + 1, "direction": "to_trading", "amount_atoms": 1, "client_transfer_id": "x"}))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(misdirected, reqwest::StatusCode::MISDIRECTED_REQUEST);

    // In: arrives in the trading account; a repeat changes nothing.
    let first = transfer(&http, user, "to_trading", 600_000, "in-1").await;
    let id_in = first["transfer_id"].as_i64().unwrap();
    wait_done(&pg, id_in, Duration::from_secs(10)).await;
    let again = transfer(&http, user, "to_trading", 600_000, "in-1").await;
    assert_eq!(
        (again["transfer_id"].as_i64(), again["status"].as_str()),
        (Some(id_in), Some("done"))
    );
    assert_eq!(
        (wallet(&pg, user).await, equity(&http, user).await),
        (400_000, 600_000)
    );
    assert_eq!(wallet_plus_cash(&pg, user).await, 1_000_000);

    // Out while pg-writer is stopped: applied in memory, the row stays
    // Pending. The OMS dies and restarts at once while pg-writer is still
    // stopped: its hydrate snapshot has the pre-transfer account and the
    // Pending row, so boot re-applies the transfer. The dead process's
    // frame may then land after ours or before: either way the wallet is
    // credited once and the trading account debited once.
    signal(&pg_writer, "-STOP");
    let out = transfer(&http, user, "to_funding", 200_000, "out-1").await;
    let id_out = out["transfer_id"].as_i64().unwrap();
    assert_eq!(out["status"], "pending");
    assert_eq!(equity(&http, user).await, 400_000);
    // A client that timed out retries with the same id: the worker answers
    // from the outcome it recorded and moves nothing a second time.
    let retry = transfer(&http, user, "to_funding", 200_000, "out-1").await;
    assert_eq!(
        (retry["transfer_id"].as_i64(), retry["status"].as_str()),
        (Some(id_out), Some("pending"))
    );
    assert_eq!(
        equity(&http, user).await,
        400_000,
        "a retry must not debit again"
    );
    assert_eq!(
        wallet_plus_cash(&pg, user).await,
        1_000_000,
        "a Pending transfer out moved nothing in PG"
    );
    oms.kill9();
    oms = spawn_oms(&aeron_dir, &control);
    wait_mgmt_up(&http).await;
    signal(&pg_writer, "-CONT");
    tokio::time::sleep(Duration::from_secs(2)).await;
    if !pg_writer.is_running() {
        // Its Aeron client may have timed out while stopped; a restarted
        // pg-writer replays the journal instead.
        pg_writer = spawn("pg-writer", &aeron_dir, &control, &[]);
    }
    wait_done(&pg, id_out, Duration::from_secs(60)).await;
    assert_eq!(
        wallet(&pg, user).await,
        600_000,
        "wallet credited exactly once"
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(wallet(&pg, user).await, 600_000, "no second credit");
    assert_eq!(
        equity(&http, user).await,
        400_000,
        "trading account debited exactly once"
    );
    let retry = transfer(&http, user, "to_funding", 200_000, "out-1").await;
    assert_eq!(
        (retry["transfer_id"].as_i64(), retry["status"].as_str()),
        (Some(id_out), Some("done"))
    );
    assert_eq!(
        (wallet(&pg, user).await, equity(&http, user).await),
        (600_000, 400_000)
    );
    assert_eq!(
        wallet_plus_cash(&pg, user).await,
        1_000_000,
        "wallet plus trading cash unchanged"
    );

    for sql in [
        "DELETE FROM transfers WHERE user_id = $1",
        "DELETE FROM risk_accounts WHERE user_id = $1",
        "DELETE FROM accounts WHERE user_id = $1",
    ] {
        let _ = sqlx::query(sql).bind(user).execute(&pg).await;
    }
    let _ = sqlx::query("DELETE FROM users WHERE email LIKE $1")
        .bind(format!("oms_mgmt_{run}_%"))
        .execute(&pg)
        .await;
    drop((oms, pg_writer));
    println!("OMS-MGMT-TRANSFER-TEST-RAN");
}
