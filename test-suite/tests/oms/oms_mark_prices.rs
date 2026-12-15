//! A split OMS pulls marks from a fixture risk-feed over gRPC. Transfers
//! require a current mark and are refused after the feed goes away.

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
static FEED_PORT: common::LazyPort = common::LazyPort::new();
const SYMBOL: &str = "BTC_USDT";
const TOKEN: &str = "oms-mark-prices-token-0123456789abcdef0123456789";
const STALE_MS: u64 = 1_000;
const ONE_USDT: i64 = 100_000_000;
const CASH: i64 = 1_000 * ONE_USDT;
/// 0.01 BTC long at 45 000.00, 10x: 45 USDT of position margin.
const ENTRY_TICKS: i64 = 4_500_000;
const QTY_LOTS: i64 = 10_000;
const MARGIN: i64 = 45 * ONE_USDT;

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
        .env_remove("DESK_PUBLIC_MARKET_DATA")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (key, value) in extra {
        cmd.env(key, value);
    }
    ProcGuard::spawn(name, &mut cmd).expect(name)
}

fn url(path: &str) -> String {
    format!("http://127.0.0.1:{MGMT_PORT}{path}")
}

async fn get(http: &reqwest::Client, path: &str) -> Value {
    http.get(url(path))
        .bearer_auth(TOKEN)
        .send()
        .await
        .expect(path)
        .json()
        .await
        .expect(path)
}

/// The `transferable` decimal string of a trading-account view, in atoms.
fn transferable(account: &Value) -> i64 {
    let text = account["transferable"]
        .as_str()
        .unwrap_or_else(|| panic!("transferable: {account}"));
    AmountAtoms::from_decimal_str(text)
        .expect("transferable decimal")
        .atoms()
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

async fn transfer_out(http: &reqwest::Client, user: i64, amount: i64, client: &str) -> Value {
    let body = json!({"user_id": user, "direction": "to_funding", "amount_atoms": amount, "client_transfer_id": client});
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

fn write_marks(fixture: &std::path::Path, history: &mut [Value]) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .unwrap().as_millis() as u64;
    for mark in history.iter_mut().filter(|mark| mark.get("as_of_unix_ms").is_none()) {
        mark["as_of_unix_ms"] = json!(now);
    }
    let writing = fixture.with_extension("new");
    std::fs::write(&writing, serde_json::to_vec(history).unwrap()).unwrap();
    std::fs::rename(writing, fixture).unwrap();
}

async fn wait_mark(http: &reqwest::Client, atoms: i64, fresh: bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let marks = get(http, "/mgmt/v1/mark-prices").await;
        if marks["marks"][0]["price_atoms"] == atoms && marks["marks"][0]["fresh"] == fresh {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "expected mark {atoms} ({fresh}): {marks}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// A shard-0 user (even id) with an empty wallet, a trading account and
/// one BTC long, all seeded before the OMS boots and hydrates them.
async fn seeded_user(pg: &PgPool, run: &str) -> i64 {
    for i in 0..8 {
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO users (email, password_hash) VALUES ($1, 'x') RETURNING id",
        )
        .bind(format!("oms_marks_{run}_{i}@lightning.test"))
        .fetch_one(pg)
        .await
        .expect("user");
        if id % 2 != 0 {
            continue;
        }
        sqlx::query("INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms) VALUES ($1, 'USDT', 0, 0)")
            .bind(id)
            .execute(pg)
            .await
            .expect("wallet");
        sqlx::query(
            "INSERT INTO risk_accounts (user_id, equity_atoms, used_margin_atoms, order_margin_atoms, cash_atoms)
             VALUES ($1, $2, $3, 0, $2)",
        )
        .bind(id)
        .bind(CASH)
        .bind(MARGIN)
        .execute(pg)
        .await
        .expect("risk account");
        sqlx::query(
            "INSERT INTO positions (user_id, instrument_id, side, qty_lots, entry_price_ticks, leverage, used_margin_atoms)
             VALUES ($1, instrument_id_of($2), 'long', $3, $4, 10, $5)",
        )
        .bind(id)
        .bind(SYMBOL)
        .bind(QTY_LOTS)
        .bind(ENTRY_TICKS)
        .bind(MARGIN)
        .execute(pg)
        .await
        .expect("position");
        return id;
    }
    panic!("no even user id in 8 tries");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grpc_marks_gate_transfers_out() {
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
    let run = uuid::Uuid::new_v4().simple().to_string();
    let user = seeded_user(&pg, &run).await;

    let _engine = spawn(
        "exchange-engine",
        &aeron_dir,
        &control,
        &[("ENGINE_IDLE_SPINS", "1000".into())],
    );
    let _pg_writer = spawn("pg-writer", &aeron_dir, &control, &[]);
    let temp = tempfile::tempdir().unwrap();
    let fixture = temp.path().join("marks.json");
    std::fs::write(&fixture, "[]").unwrap();
    let feed_addr = format!("127.0.0.1:{FEED_PORT}");
    let feed_config = [
        ("RISK_FEED_GRPC_ADDR", feed_addr.clone()),
        ("RISK_FEED_TEST_MARKS_FILE", fixture.display().to_string()),
    ];
    let feed = spawn("risk-feed", &aeron_dir, &control, &feed_config);
    // The catalog must give the id the database gives (the OMS refuses to start otherwise).
    let instrument_id: i32 = sqlx::query_scalar("SELECT instrument_id_of($1)")
        .bind(SYMBOL)
        .fetch_one(&pg)
        .await
        .unwrap();
    let catalog = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let catalog_url = format!("http://{}/api/instruments", catalog.local_addr().unwrap());
    let (stop_catalog, stopping_catalog) = tokio::sync::oneshot::channel();
    let catalog = tokio::spawn(async move {
        let router = axum::Router::new().route("/api/instruments", axum::routing::get(move || async move {
            axum::Json(json!([{"instrument_id": instrument_id, "symbol": SYMBOL}]))
        }));
        axum::serve(catalog, router).with_graceful_shutdown(async {
            let _ = stopping_catalog.await;
        }).await.unwrap();
    });
    let _oms = spawn(
        "oms",
        &aeron_dir,
        &control,
        &[
            ("OMS_SHARD_ID", "0".into()),
            ("OMS_GATEWAY_IDS", "7".into()),
            ("MGMT_ADDR", format!("127.0.0.1:{MGMT_PORT}")),
            ("OMS_MGMT_TOKEN", TOKEN.into()),
            ("MARK_STALE_MS", STALE_MS.to_string()),
            ("RISK_FEED_GRPC_URL", format!("http://{feed_addr}")),
            ("MARK_INSTRUMENT_CATALOG_URL", catalog_url),
        ],
    );
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    wait_mgmt_up(&http).await;

    // No mark after boot.
    assert_eq!(get(&http, "/mgmt/v1/health").await["marks_fresh"], false);
    let refused = transfer_out(&http, user, ONE_USDT, "out-unmarked").await;
    assert_eq!(
        (&refused["status"], &refused["reject_reason"]),
        (&json!("rejected"), &json!("no_mark_price"))
    );

    let price_atoms = ENTRY_TICKS * 101 / 100 * 1_000_000;
    let mut history = vec![json!({"symbol": SYMBOL, "price_atoms": price_atoms})];
    write_marks(&fixture, &mut history);
    let path = format!("/mgmt/v1/trading-account?user_id={user}");
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let account = loop {
        let account = get(&http, &path).await;
        if account["mark_available"] == true {
            break account;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "mark never applied: {account}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(get(&http, "/mgmt/v1/health").await["marks_fresh"], true);
    let marks = get(&http, "/mgmt/v1/mark-prices").await;
    assert_eq!(
        (&marks["marks"][0]["source"], &marks["marks"][0]["fresh"]),
        (&json!("risk-feed"), &json!(true))
    );
    // Profit is not transferable: only free cash is.
    assert_eq!(transferable(&account), CASH - MARGIN, "{account}");
    let too_much = transfer_out(&http, user, CASH - MARGIN + 1, "out-too-much").await;
    assert_eq!(too_much["reject_reason"], "insufficient_transferable");
    let out = transfer_out(&http, user, 10 * ONE_USDT, "out-marked").await;
    assert_ne!(out["status"], "rejected", "{out}");

    let far_price = price_atoms * 2;
    history.push(json!({"symbol": SYMBOL, "price_atoms": far_price}));
    write_marks(&fixture, &mut history);
    wait_mark(&http, price_atoms, false).await;
    let disputed = transfer_out(&http, user, ONE_USDT, "out-disputed").await;
    assert_eq!(disputed["reject_reason"], "no_mark_price");

    let reference = url(&format!("/mgmt/v1/mark-prices/{SYMBOL}/reference"));
    let reset = http.delete(&reference).send().await.unwrap();
    assert_eq!(reset.status(), reqwest::StatusCode::UNAUTHORIZED);
    let reset = http.delete(reference).bearer_auth(TOKEN).send().await.unwrap();
    assert_eq!(reset.status(), reqwest::StatusCode::OK);
    // Replaying the rejected seq and then publishing an unavailable quote
    // leaves the release pending for the next valid positive quote.
    history.push(json!({"symbol": SYMBOL, "price_atoms": far_price, "source_sequence": 2}));
    history.push(json!({"symbol": SYMBOL, "price_atoms": 0}));
    write_marks(&fixture, &mut history);
    wait_mark(&http, price_atoms, false).await;
    history.push(json!({"symbol": SYMBOL, "price_atoms": far_price}));
    write_marks(&fixture, &mut history);
    wait_mark(&http, far_price, true).await;

    drop(feed);
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while get(&http, "/mgmt/v1/health").await["marks_fresh"] == true {
        assert!(std::time::Instant::now() < deadline, "lost feed did not invalidate the mark");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(get(&http, "/mgmt/v1/health").await["marks_fresh"], false);
    let account = get(&http, &path).await;
    assert_eq!(
        (&account["mark_available"], transferable(&account)),
        (&json!(false), 0)
    );
    let stale = transfer_out(&http, user, ONE_USDT, "out-stale").await;
    assert_eq!(
        (&stale["status"], &stale["reject_reason"]),
        (&json!("rejected"), &json!("no_mark_price"))
    );
    let _reconnected_feed = spawn("risk-feed", &aeron_dir, &control, &feed_config);
    wait_mark(&http, far_price, true).await;
    // The provider stays responsive with empty deltas. This price must still age out.
    wait_mark(&http, far_price, false).await;
    let unchanged = transfer_out(&http, user, ONE_USDT, "out-unchanged-feed").await;
    assert_eq!(unchanged["reject_reason"], "no_mark_price");

    for sql in [
        "DELETE FROM transfers WHERE user_id = $1",
        "DELETE FROM positions WHERE user_id = $1",
        "DELETE FROM risk_accounts WHERE user_id = $1",
        "DELETE FROM accounts WHERE user_id = $1",
    ] {
        let _ = sqlx::query(sql).bind(user).execute(&pg).await;
    }
    let _ = sqlx::query("DELETE FROM users WHERE email LIKE $1")
        .bind(format!("oms_marks_{run}_%"))
        .execute(&pg)
        .await;
    stop_catalog.send(()).unwrap();
    catalog.await.unwrap();
    println!("OMS-MARK-PRICES-TEST-RAN");
}
