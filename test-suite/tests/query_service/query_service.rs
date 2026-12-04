//! Black-box test of the query service: a user's own balances, orders and
//! trades read from PostgreSQL, and the same paths gone from lightning-data.

#[path = "../service_bin/mod.rs"]
mod service_bin;

#[path = "../common/mod.rs"]
mod common;

use std::process::{Command, Stdio};
use std::time::Duration;

use common::*;
use lightning_infra::db;
use reqwest::StatusCode;
use serde_json::{Value, json};

const JWT: &str = "query-service-test-secret-0123456789abcdef0123456789abcdef000000";
const QUERY_PORT: u16 = 14950;
const DATA_PORT: u16 = 14951;
const USER_A: i64 = 990450001;
const USER_B: i64 = 990450002;

/// Fixed rows with fixed ids and times; inserting twice changes nothing.
const SEED: &[&str] = &[
    r#"INSERT INTO users (id,email,password_hash,created_at,updated_at) VALUES
 (990450001,'qs-a@query.test','x','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z'),
 (990450002,'qs-b@query.test','x','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z') ON CONFLICT DO NOTHING"#,
    r#"INSERT INTO accounts (id,user_id,asset,balance_atoms,frozen_atoms,updated_at) VALUES
 (990450011,990450001,'USDT',1234500000000,34500000000,'2026-01-02T00:00:00Z'),
 (990450012,990450001,'BTC',150000000,0,'2026-01-02T00:00:00Z'),
 (990450013,990450002,'USDT',77700000000,0,'2026-01-02T00:00:00Z') ON CONFLICT DO NOTHING"#,
    r#"INSERT INTO orders (id,user_id,symbol,side,order_type,status,created_at,updated_at,client_order_id,price_atoms,quantity_atoms,filled_atoms,freeze_price_atoms) VALUES
 (990450101,990450001,'BTC_USDT','BUY','LIMIT','PENDING','2026-01-03T00:00:01Z','2026-01-03T00:00:01Z','qs-1',6000000000000,10000000,0,6000000000000),
 (990450102,990450001,'BTC_USDT','SELL','LIMIT','TRADING','2026-01-03T00:00:02Z','2026-01-03T00:00:02Z',NULL,6100000000000,20000000,5000000,0),
 (990450103,990450001,'BTC_USDT','BUY','LIMIT','COMPLETED','2026-01-03T00:00:03Z','2026-01-03T00:00:03Z',NULL,6050000000000,30000000,30000000,6050000000000),
 (990450104,990450001,'ETH_USDT','SELL','LIMIT','CANCELED','2026-01-03T00:00:04Z','2026-01-03T00:00:04Z',NULL,300000000000,100000000,0,0),
 (990450105,990450001,'ETH_USDT','BUY','MARKET','REJECTED','2026-01-03T00:00:05Z','2026-01-03T00:00:05Z',NULL,NULL,100000000,0,0),
 (990450201,990450002,'BTC_USDT','SELL','LIMIT','COMPLETED','2026-01-03T00:00:06Z','2026-01-03T00:00:06Z',NULL,6050000000000,30000000,30000000,0) ON CONFLICT DO NOTHING"#,
    r#"INSERT INTO trades (id,symbol,buy_order_id,sell_order_id,created_at,price_atoms,quantity_atoms,buy_fee_atoms,sell_fee_atoms) VALUES
 (990450301,'BTC_USDT',990450103,990450201,'2026-01-03T00:01:00Z',6050000000000,30000000,100,200),
 (990450302,'BTC_USDT',990450201,990450102,'2026-01-03T00:02:00Z',6100000000000,5000000,10,20),
 (990450303,'BTC_USDT',990450103,990450102,'2026-01-03T00:03:00Z',6050000000000,1000000,1,2) ON CONFLICT DO NOTHING"#,
];

fn token(user_id: i64) -> String {
    jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &json!({"sub": user_id, "email": "qs@query.test", "exp": 4102444800u64}),
        &jsonwebtoken::EncodingKey::from_secret(JWT.as_bytes()),
    )
    .unwrap()
}

async fn spawn(bin: &'static str, port_var: &str, port: u16, ready_path: &str) -> ProcGuard {
    let mut cmd = Command::new(service_bin::path(bin));
    cmd.env("DATABASE_URL", pg_url())
        .env(port_var, port.to_string())
        .env("EXCHANGE_JWT_SECRET", JWT)
        .env("RUST_LOG", "warn")
        .env_remove("EXCHANGE_JWT_SECRET_FILE")
        .env_remove("EXCHANGE_ENV")
        .env_remove("JWT_SECRET")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let guard = ProcGuard::spawn(bin, &mut cmd).expect("spawn service");
    let http = reqwest::Client::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(40);
    loop {
        if let Ok(r) = http
            .get(format!("http://127.0.0.1:{port}{ready_path}"))
            .send()
            .await
        {
            if r.status().is_success() {
                return guard;
            }
        }
        assert!(std::time::Instant::now() < deadline, "{bin} never came up");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn get(http: &reqwest::Client, port: u16, path: &str, token: Option<&str>) -> (StatusCode, Value) {
    let mut req = http.get(format!("http://127.0.0.1:{port}{path}"));
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    let r = req.send().await.expect("request");
    let status = r.status();
    (status, r.json().await.unwrap_or(Value::Null))
}

fn ids(rows: &Value) -> Vec<i64> {
    rows.as_array()
        .expect("array")
        .iter()
        .map(|r| r["id"].as_i64().unwrap())
        .collect()
}

#[tokio::test]
async fn query_service_serves_a_users_own_data() {
    let Some(pg) = db::create_pool_sized(&pg_url(), 2).await.ok() else {
        eprintln!("skip: no PG");
        return;
    };
    db::run_migrations(&pg).await.expect("migrations");
    for sql in SEED {
        sqlx::query(sql).execute(&pg).await.expect(sql);
    }

    let _query = spawn("query-service", "QUERY_PORT", QUERY_PORT, "/health").await;
    let http = reqwest::Client::new();
    let (a, b) = (token(USER_A), token(USER_B));
    let q = |path: &'static str, t: Option<&'static str>| get(&http, QUERY_PORT, path, t);
    let a: &'static str = Box::leak(a.into_boxed_str());
    let b: &'static str = Box::leak(b.into_boxed_str());

    let (status, body) = q("/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"status": "ok", "service": "query-service"}));

    // Balances: only the caller's rows.
    let (status, body) = q("/api/accounts", Some(a)).await;
    assert_eq!(status, StatusCode::OK);
    let mut assets: Vec<(String, i64, i64)> = body
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            assert_eq!(r["user_id"], USER_A);
            (
                r["asset"].as_str().unwrap().to_string(),
                r["balance_atoms"].as_i64().unwrap(),
                r["frozen_atoms"].as_i64().unwrap(),
            )
        })
        .collect();
    assets.sort();
    assert_eq!(
        assets,
        [
            ("BTC".to_string(), 150000000, 0),
            ("USDT".to_string(), 1234500000000, 34500000000)
        ]
    );
    let (_, body) = q("/api/accounts", Some(b)).await;
    assert_eq!(body.as_array().unwrap().len(), 1);
    assert_eq!(body[0]["balance_atoms"], 77700000000i64);

    // Orders: newest first, status aliases, symbol filter, limit.
    let (_, body) = q("/api/orders", Some(a)).await;
    assert_eq!(ids(&body), [990450105, 990450104, 990450103, 990450102, 990450101]);
    let (_, body) = q("/api/orders?status=open", Some(a)).await;
    assert_eq!(ids(&body), [990450102, 990450101]);
    let (_, body) = q("/api/orders?status=history", Some(a)).await;
    assert_eq!(ids(&body), [990450105, 990450104, 990450103]);
    let (_, body) = q("/api/orders?status=CANCELED", Some(a)).await;
    assert_eq!(ids(&body), [990450104]);
    let (_, body) = q("/api/orders?symbol=ETH_USDT", Some(a)).await;
    assert_eq!(ids(&body), [990450105, 990450104]);
    let (_, body) = q("/api/orders?limit=2", Some(a)).await;
    assert_eq!(ids(&body), [990450105, 990450104]);
    let (_, body) = q("/api/orders?limit=100000", Some(a)).await;
    assert_eq!(ids(&body).len(), 5);

    // One order: the owner sees it, anyone else gets 404.
    let (status, body) = q("/api/orders/990450101", Some(a)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["client_order_id"], "qs-1");
    assert_eq!(body["price"], 60000.0);
    assert_eq!(body["quantity"], 0.1);
    let (status, _) = q("/api/orders/990450201", Some(a)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = q("/api/orders/990450201", Some(b)).await;
    assert_eq!(status, StatusCode::OK);

    // Trades: the caller's side of each trade, newest first.
    let (_, body) = q("/api/trades", Some(a)).await;
    assert_eq!(ids(&body), [990450303, 990450302, 990450301]);
    assert_eq!(body[2]["side"], "buy");
    assert_eq!(body[1]["side"], "sell");
    assert_eq!(body[2]["price"], 60500.0);
    assert_eq!(body[2]["quantity"], 0.3);
    assert_eq!(body[2]["value"], 18150.0);
    let (_, body) = q("/api/trades?symbol=BTC_USDT&limit=1", Some(a)).await;
    assert_eq!(ids(&body), [990450303]);
    let (_, body) = q("/api/trades", Some(b)).await;
    assert_eq!(ids(&body), [990450302, 990450301]);
    assert_eq!(body[1]["side"], "sell");
    assert_eq!(body[0]["side"], "buy");

    // No token, a malformed token, and a token signed with another secret.
    let dev_default = jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &json!({"sub": USER_A, "email": "qs@query.test", "exp": 4102444800u64}),
        &jsonwebtoken::EncodingKey::from_secret(b"exchange_jwt_secret_change_in_prod"),
    )
    .unwrap();
    for path in ["/api/accounts", "/api/orders", "/api/orders/990450101", "/api/trades"] {
        let (status, _) = get(&http, QUERY_PORT, path, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} without a token");
        let (status, _) = get(&http, QUERY_PORT, path, Some("bad.token.x")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} with a malformed token");
        let (status, _) = get(&http, QUERY_PORT, path, Some(&dev_default)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} with a foreign token");
    }

    // The private paths are gone from lightning-data.
    let _data = spawn("lightning-data", "DATA_PORT", DATA_PORT, "/api/symbols").await;
    for path in [
        "/api/accounts",
        "/api/orders",
        "/api/orders/990450101",
        "/api/trades",
        "/api/positions",
    ] {
        let (status, _) = get(&http, DATA_PORT, path, Some(a)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "lightning-data {path}");
    }
    println!("QUERY-SERVICE-TEST-RAN");
}
