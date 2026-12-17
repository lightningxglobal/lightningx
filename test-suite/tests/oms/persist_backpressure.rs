//! D12 live drill (single desk): both writers stop for longer than the
//! Aeron liveness timeouts while orders keep coming, then restart.
//!
//! The driver runs with a 64 KiB IPC term, so stalled writers back-pressure
//! the persist stream after a few hundred frames, and the desk runs with
//! `PERSIST_QUEUE_CAP=256` (admission gate at 128 queued frames). Expected:
//!
//!   * some orders are answered `system_busy` (503) and have no row: they
//!     were refused before getting an id;
//!   * no process panics or exits (the drain thread's publication stays
//!     driven);
//!   * after the writers restart (journal catch-up), every other order has
//!     a row: no row is lost.

#[path = "../service_bin/mod.rs"]
mod service_bin;

#[path = "../common/mod.rs"]
mod common;

use std::collections::BTreeMap;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use common::*;
use lightning_infra::db;
use serde_json::json;

const SYMBOL: &str = "BTC_USDT";
const JWT: &str = "persist-backpressure-secret-0123456789abcdef0123456789abcd";
const STALL: Duration = Duration::from_secs(12);
const SENDERS: usize = 16;

fn log_file(name: &str) -> Stdio {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(std::env::temp_dir().join(format!("persist-bp-{name}-{}.log", std::process::id())))
        .map(Stdio::from)
        .unwrap_or(Stdio::null())
}

fn redis_url() -> String {
    std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/0".into())
}

fn spawn(
    name: &'static str,
    aeron_dir: &str,
    control: &str,
    extra: &[(&str, String)],
) -> ProcGuard {
    let mut cmd = Command::new(service_bin::path(name));
    cmd.env("DATABASE_URL", pg_url())
        .env("REDIS_URL", redis_url())
        .env("AERON_DIR", aeron_dir)
        .env("EXCHANGE_ARCHIVE_CONTROL", control)
        .env("SYMBOLS", SYMBOL)
        .env("EXCHANGE_JWT_SECRET", JWT)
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

fn signal(proc: &ProcGuard, sig: &str) {
    let pid = proc.pid().expect("process running").to_string();
    let status = Command::new("kill")
        .args([sig, &pid])
        .status()
        .expect("kill");
    assert!(status.success(), "kill {sig} {pid}");
}

/// What the desk answered one order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Answer {
    Placed,
    SystemBusy,
    Other(u16),
    NoAnswer,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writers_stopped_then_restarted_lose_no_row() {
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
    let (control_port, desk_port) = (free_port(), free_port());
    let Ok(driver) = start_archiving_driver_with(
        &jar,
        control_port,
        &["-Daeron.ipc.term.buffer.length=65536"],
    ) else {
        eprintln!("skip: cannot start ArchivingMediaDriver");
        return;
    };
    // Shared database: close what other runs left open (see
    // order_lifecycle_rows); orders are never deleted.
    // Only this test's symbol (its stack's single SYMBOLS value): other
    // symbols' open orders belong to other tests.
    sqlx::query("UPDATE orders SET status = 5, reason = 2, updated_at = NOW() WHERE status IN (1, 2, 3) AND instrument_id = instrument_id_of($1)")
        .bind(SYMBOL)
        .execute(&pg)
        .await
        .expect("close leftover open orders");
    let (aeron_dir, control) = (driver.aeron_dir.clone(), driver.control_channel.clone());

    let mut engine = spawn("exchange-engine", &aeron_dir, &control, &[]);
    let mut pg_writer = spawn("pg-writer", &aeron_dir, &control, &[]);
    let mut redis_writer = spawn("redis-writer", &aeron_dir, &control, &[]);
    let mut desk = spawn(
        "desk-server",
        &aeron_dir,
        &control,
        &[
            ("DESK_ID", "0".into()),
            ("DESK_PORT", desk_port.to_string()),
            ("PERSIST_QUEUE_CAP", "256".into()),
        ],
    );
    let rest = format!("http://127.0.0.1:{desk_port}");
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !http
        .get(format!("{rest}/api/tickers"))
        .send()
        .await
        .is_ok_and(|r| r.status().is_success())
    {
        assert!(Instant::now() < deadline, "desk REST never came up");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    // One desk-owned (shard 0 of 4) funded user.
    let run = uuid::Uuid::new_v4().simple().to_string();
    let mut user = None;
    for i in 0..16 {
        let email = format!("persist_bp_{run}_{i}@lightning.test");
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO users (email, password_hash) VALUES ($1, 'x') RETURNING id",
        )
        .bind(&email)
        .fetch_one(&pg)
        .await
        .expect("user");
        if id % 4 != 0 {
            continue;
        }
        sqlx::query("INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms) VALUES ($1, 'USDT', $2, 0)")
            .bind(id)
            .bind(1_000_000_000_000_i64)
            .execute(&pg)
            .await
            .expect("wallet");
        let exp = (chrono::Utc::now().timestamp() + 3_600) as usize;
        let token = jsonwebtoken::encode(
            &jsonwebtoken::Header::default(),
            &json!({"sub": id, "email": email, "exp": exp}),
            &jsonwebtoken::EncodingKey::from_secret(JWT.as_bytes()),
        )
        .expect("jwt");
        transfer_to_trading(&http, &rest, &token, 1_000_000_000_000).await;
        user = Some((id, token));
        break;
    }
    let (user_id, token) = user.expect("a shard-0 user");

    // Writers stopped; orders keep coming from SENDERS concurrent clients.
    signal(&pg_writer, "-STOP");
    signal(&redis_writer, "-STOP");
    let stall_end = Instant::now() + STALL;
    let mut senders = Vec::new();
    for sender in 0..SENDERS {
        let (http, rest, token) = (http.clone(), rest.clone(), token.clone());
        senders.push(tokio::spawn(async move {
            let mut answers = Vec::new();
            let mut n = 0;
            while Instant::now() < stall_end {
                let coid = format!("bp{sender}x{n}");
                n += 1;
                let answer = match http
                    .post(format!("{rest}/api/orders"))
                    .bearer_auth(&token)
                    .json(&json!({
                        "symbol": SYMBOL, "side": "buy", "order_type": "limit", "margin_mode": "cross",
                        "price": "10000", "quantity": "0.001", "client_order_id": coid,
                    }))
                    .send()
                    .await
                {
                    Ok(r) if r.status().is_success() => Answer::Placed,
                    Ok(r) if r.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE => {
                        let body = r.text().await.unwrap_or_default();
                        if body.contains("system_busy") {
                            Answer::SystemBusy
                        } else {
                            Answer::Other(503)
                        }
                    }
                    Ok(r) => Answer::Other(r.status().as_u16()),
                    Err(_) => Answer::NoAnswer,
                };
                answers.push((coid, answer));
            }
            answers
        }));
    }
    let mut answers = Vec::new();
    for sender in senders {
        answers.extend(sender.await.unwrap());
    }
    let mut tally = BTreeMap::new();
    for (_, answer) in &answers {
        *tally.entry(*answer).or_insert(0) += 1;
    }
    eprintln!("persist-bp: answers while the writers were stopped: {tally:?}");

    // Nothing died while the writers were stopped.
    for (name, proc) in [("engine", &mut engine), ("desk", &mut desk)] {
        assert!(
            proc.is_running(),
            "{name} exited while the writers were stopped"
        );
    }
    assert!(
        tally.get(&Answer::SystemBusy).copied().unwrap_or(0) > 0,
        "the admission gate never refused an order: {tally:?}"
    );

    // Restart both writers (journal catch-up).
    pg_writer.kill9();
    redis_writer.kill9();
    let _pg_writer = spawn("pg-writer", &aeron_dir, &control, &[]);
    let _redis_writer = spawn("redis-writer", &aeron_dir, &control, &[]);

    // Refused orders have no row; every order that got an id has one: the
    // placed ones, which now include those whose engine answer timed out or
    // whose command could not be queued (both 200 with the order; 502/504
    // only from an older OMS). Other answers (4xx, a 503 other than
    // system_busy) refuse before the id.
    let owed: Vec<&str> = answers
        .iter()
        .filter(|(_, a)| matches!(a, Answer::Placed | Answer::Other(502 | 504)))
        .map(|(coid, _)| coid.as_str())
        .collect();
    let busy: Vec<&str> = answers
        .iter()
        .filter(|(_, a)| *a == Answer::SystemBusy)
        .map(|(coid, _)| coid.as_str())
        .collect();
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let stored: Vec<String> = sqlx::query_scalar(
            "SELECT client_order_id FROM orders WHERE user_id = $1 AND client_order_id IS NOT NULL",
        )
        .bind(user_id)
        .fetch_all(&pg)
        .await
        .expect("rows");
        let stored: std::collections::HashSet<&str> = stored.iter().map(String::as_str).collect();
        assert!(
            busy.iter().all(|coid| !stored.contains(coid)),
            "an order refused as system busy has a row"
        );
        let missing: Vec<&&str> = owed
            .iter()
            .filter(|coid| !stored.contains(**coid))
            .collect();
        if missing.is_empty() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "{} of {} answered orders have no row after the restart, e.g. {:?}",
            missing.len(),
            owed.len(),
            &missing[..missing.len().min(5)],
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    for (name, proc) in [("engine", &mut engine), ("desk", &mut desk)] {
        assert!(
            proc.is_running(),
            "{name} exited after the writers restarted"
        );
    }
    println!(
        "PERSIST-BACKPRESSURE-TEST-RAN owed={} busy={}",
        owed.len(),
        busy.len()
    );
}
