//! Black-box test of the query service: a user's own funding and trading
//! accounts, positions, orders, trades and transfers read from PostgreSQL,
//! page by page; token revocation through Redis; and the private paths
//! gone from lightning-data.
//!
//! The revocation cases need a Redis at QUERY_TEST_REDIS_URL (default
//! redis://127.0.0.1:16379); without one they are skipped with a message.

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
const USER_A: i64 = 990450001;
const USER_B: i64 = 990450002;
/// Many orders, for paging.
const USER_C: i64 = 990450003;
/// Revoked during the test.
const USER_R: i64 = 990450004;

/// Fixed rows with fixed ids and times; inserting twice changes nothing.
/// Orders and trades are written back to their seeded state on a
/// conflict: other tests close open orders, and a reused database must
/// not keep this test's ones closed.
const SEED: &[&str] = &[
    r#"INSERT INTO users (id,email,password_hash,created_at,updated_at) VALUES
 (990450001,'qs-a@query.test','x','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z'),
 (990450002,'qs-b@query.test','x','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z'),
 (990450003,'qs-c@query.test','x','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z'),
 (990450004,'qs-r@query.test','x','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z') ON CONFLICT DO NOTHING"#,
    r#"INSERT INTO accounts (id,user_id,asset,balance_atoms,frozen_atoms,updated_at) VALUES
 (990450011,990450001,'USDT',1234500000000,34500000000,'2026-01-02T00:00:00Z'),
 (990450012,990450001,'BTC',150000000,0,'2026-01-02T00:00:00Z'),
 (990450013,990450002,'USDT',77700000000,0,'2026-01-02T00:00:00Z') ON CONFLICT DO NOTHING"#,
    // Codes: side buy 1 / sell 2, order_type limit 1 / market 2, status
    // pending 1 / partially_filled 3 / filled 4 / canceled 5 / rejected 6.
    // 990450102 has filled 0.06, the sum of trades 302 and 303: an OMS
    // boot restores the open orders it finds and checks fills against trades.
    r#"INSERT INTO orders (id,user_id,instrument_id,side,order_type,time_in_force,source,status,reason,created_at,updated_at,client_order_id,price_atoms,quantity_atoms,filled_atoms) VALUES
 (990450101,990450001,instrument_id_of('BTC_USDT'),1,1,1,1,1,NULL,'2026-01-03T00:00:01Z','2026-01-03T00:00:01Z','qs-1',6000000000000,10000000,0),
 (990450102,990450001,instrument_id_of('BTC_USDT'),2,1,1,1,3,NULL,'2026-01-03T00:00:02Z','2026-01-03T00:00:02Z',NULL,6100000000000,20000000,6000000),
 (990450103,990450001,instrument_id_of('BTC_USDT'),1,1,1,1,4,NULL,'2026-01-03T00:00:03Z','2026-01-03T00:00:03Z',NULL,6050000000000,30000000,30000000),
 (990450104,990450001,instrument_id_of('ETH_USDT'),2,1,1,1,5,1,'2026-01-03T00:00:04Z','2026-01-03T00:00:04Z',NULL,300000000000,100000000,0),
 (990450105,990450001,instrument_id_of('ETH_USDT'),1,2,2,1,6,31,'2026-01-03T00:00:05Z','2026-01-03T00:00:05Z',NULL,NULL,100000000,0),
 (990450201,990450002,instrument_id_of('BTC_USDT'),2,1,1,1,4,NULL,'2026-01-03T00:00:06Z','2026-01-03T00:00:06Z',NULL,6050000000000,30000000,30000000)
 ON CONFLICT (id) DO UPDATE SET user_id = EXCLUDED.user_id, instrument_id = EXCLUDED.instrument_id, side = EXCLUDED.side,
   order_type = EXCLUDED.order_type, time_in_force = EXCLUDED.time_in_force, source = EXCLUDED.source,
   status = EXCLUDED.status, reason = EXCLUDED.reason, created_at = EXCLUDED.created_at,
   updated_at = EXCLUDED.updated_at, client_order_id = EXCLUDED.client_order_id,
   price_atoms = EXCLUDED.price_atoms, quantity_atoms = EXCLUDED.quantity_atoms, filled_atoms = EXCLUDED.filled_atoms"#,
    r#"INSERT INTO trades (trade_id,instrument_id,buy_order_id,sell_order_id,taker_side,created_at,price_atoms,quantity_atoms) VALUES
 (990450301,instrument_id_of('BTC_USDT'),990450103,990450201,1,'2026-01-03T00:01:00Z',6050000000000,30000000),
 (990450302,instrument_id_of('BTC_USDT'),990450201,990450102,2,'2026-01-03T00:02:00Z',6100000000000,5000000),
 (990450303,instrument_id_of('BTC_USDT'),990450103,990450102,1,'2026-01-03T00:03:00Z',6050000000000,1000000)
 ON CONFLICT (instrument_id, trade_id) DO UPDATE SET buy_order_id = EXCLUDED.buy_order_id,
   sell_order_id = EXCLUDED.sell_order_id, taker_side = EXCLUDED.taker_side, created_at = EXCLUDED.created_at,
   price_atoms = EXCLUDED.price_atoms, quantity_atoms = EXCLUDED.quantity_atoms"#,
    // The fills of those trades: one per side, the taker side by trade
    // (liquidity maker 1 / taker 2); 303 is a self-trade of user A.
    r#"INSERT INTO fills (instrument_id,trade_id,liquidity,order_id,user_id,side,price_atoms,quantity_atoms,fee_atoms,realized_pnl_atoms,created_at) VALUES
 (instrument_id_of('BTC_USDT'),990450301,2,990450103,990450001,1,6050000000000,30000000,907500000,0,'2026-01-03T00:01:00Z'),
 (instrument_id_of('BTC_USDT'),990450301,1,990450201,990450002,2,6050000000000,30000000,-363000000,150000000,'2026-01-03T00:01:00Z'),
 (instrument_id_of('BTC_USDT'),990450302,2,990450102,990450001,2,6100000000000,5000000,152500000,0,'2026-01-03T00:02:00Z'),
 (instrument_id_of('BTC_USDT'),990450302,1,990450201,990450002,1,6100000000000,5000000,0,-250000000,'2026-01-03T00:02:00Z'),
 (instrument_id_of('BTC_USDT'),990450303,2,990450103,990450001,1,6050000000000,1000000,30250000,0,'2026-01-03T00:03:00Z'),
 (instrument_id_of('BTC_USDT'),990450303,1,990450102,990450001,2,6050000000000,1000000,12100000,0,'2026-01-03T00:03:00Z')
 ON CONFLICT (instrument_id, trade_id, liquidity) DO UPDATE SET order_id = EXCLUDED.order_id, user_id = EXCLUDED.user_id,
   side = EXCLUDED.side, price_atoms = EXCLUDED.price_atoms, quantity_atoms = EXCLUDED.quantity_atoms,
   fee_atoms = EXCLUDED.fee_atoms, realized_pnl_atoms = EXCLUDED.realized_pnl_atoms, created_at = EXCLUDED.created_at"#,
    // User C: 45 orders; every two share a created_at so the id breaks
    // the tie; every third is canceled, the rest open (30 open, 15
    // history).
    r#"INSERT INTO orders (id,user_id,instrument_id,side,order_type,time_in_force,source,status,reason,created_at,updated_at,price_atoms,quantity_atoms,filled_atoms)
 SELECT 990451000 + i, 990450003, instrument_id_of('BTC_USDT'), 1, 1, 1, 1,
        CASE WHEN i % 3 = 0 THEN 5 ELSE 2 END,
        CASE WHEN i % 3 = 0 THEN 1 END,
        TIMESTAMPTZ '2026-01-04T00:00:00Z' + (i / 2) * INTERVAL '1 second',
        TIMESTAMPTZ '2026-01-04T00:00:00Z', 6000000000000, 10000000, 0
 FROM generate_series(1, 45) AS i
 ON CONFLICT (id) DO UPDATE SET user_id = EXCLUDED.user_id, instrument_id = EXCLUDED.instrument_id, side = EXCLUDED.side,
   order_type = EXCLUDED.order_type, time_in_force = EXCLUDED.time_in_force, source = EXCLUDED.source,
   status = EXCLUDED.status, reason = EXCLUDED.reason, created_at = EXCLUDED.created_at,
   updated_at = EXCLUDED.updated_at, price_atoms = EXCLUDED.price_atoms, quantity_atoms = EXCLUDED.quantity_atoms, filled_atoms = EXCLUDED.filled_atoms"#,
    r#"INSERT INTO positions (user_id,instrument_id,side,qty_lots,entry_price_ticks,leverage,used_margin_atoms,updated_at) VALUES
 (990450001,instrument_id_of('BTC_USDT'),'long',2500,6000000,10,1500000000,'2026-01-05T00:00:00Z'),
 (990450001,instrument_id_of('ETH_USDT'),'short',30,300000,5,180000000,'2026-01-05T00:00:00Z'),
 (990450002,instrument_id_of('BTC_USDT'),'short',1000,6100000,20,305000000,'2026-01-05T00:00:00Z') ON CONFLICT DO NOTHING"#,
    "INSERT INTO symbols (symbol, base_asset, quote_asset, active) VALUES ('ZZZ_USDT', 'X', 'USDT', FALSE) ON CONFLICT (symbol) DO NOTHING",
    // A position in a symbol this build does not list.
    r#"INSERT INTO positions (user_id,instrument_id,side,qty_lots,entry_price_ticks,leverage,used_margin_atoms,updated_at) VALUES
 (990450003,instrument_id_of('ZZZ_USDT'),'long',7,100,3,50000000,'2026-01-05T00:00:00Z') ON CONFLICT DO NOTHING"#,
    // More transfers than lists count: 10001.
    r#"INSERT INTO transfers (id,user_id,trading_account_no,asset,direction,amount_atoms,status,reject_reason,client_transfer_id,created_at,finished_at)
 SELECT 990460000 + i, 990450003, 0, 'USDT', 1, 100, 2, NULL, 'qs-c-' || i, TIMESTAMPTZ '2026-01-07T00:00:00Z', TIMESTAMPTZ '2026-01-07T00:00:00Z'
 FROM generate_series(1, 10001) AS i ON CONFLICT DO NOTHING"#,
    r#"INSERT INTO risk_accounts (user_id,equity_atoms,cash_atoms,used_margin_atoms,order_margin_atoms,status,updated_at) VALUES
 (990450001,10500000000,10000000000,1680000000,320000000,'margin_call','2026-01-05T00:00:01Z') ON CONFLICT DO NOTHING"#,
    r#"INSERT INTO transfers (id,user_id,trading_account_no,asset,direction,amount_atoms,status,reject_reason,client_transfer_id,created_at,finished_at) VALUES
 (990450401,990450001,0,'USDT',1,5000000000,2,NULL,'qs-t1','2026-01-06T00:00:01Z','2026-01-06T00:00:02Z'),
 (990450402,990450001,0,'USDT',2,99900000000,3,2,'qs-t2','2026-01-06T00:00:03Z','2026-01-06T00:00:04Z'),
 (990450403,990450001,0,'USDT',2,100000000,1,NULL,'qs-t3','2026-01-06T00:00:05Z',NULL),
 (990450404,990450002,0,'USDT',1,700000000,2,NULL,'qs-t4','2026-01-06T00:00:06Z','2026-01-06T00:00:07Z') ON CONFLICT DO NOTHING"#,
];

const POSITIONS_CLEANUP: &str =
    "DELETE FROM positions WHERE user_id BETWEEN 990450001 AND 990450003";

fn token(user_id: i64) -> &'static str {
    let t = jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &json!({"sub": user_id, "email": "qs@query.test", "exp": 4102444800u64}),
        &jsonwebtoken::EncodingKey::from_secret(JWT.as_bytes()),
    )
    .unwrap();
    Box::leak(t.into_boxed_str())
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// How the spawned service gets REDIS_URL.
#[derive(Clone, Copy)]
enum Redis<'a> {
    /// Set to empty: revocation check off.
    Off,
    /// Not set: the service's default, redis://127.0.0.1:6379/0.
    Unset,
    Url(&'a str),
}

async fn spawn(
    bin: &'static str,
    port_var: &str,
    ready_path: &str,
    redis: Redis<'_>,
) -> (ProcGuard, u16) {
    let port = free_port();
    let mut cmd = Command::new(service_bin::path(bin));
    cmd.env("DATABASE_URL", pg_url())
        .env(port_var, port.to_string())
        .env("EXCHANGE_JWT_SECRET", JWT)
        .env("RUST_LOG", "warn")
        .env_remove("EXCHANGE_JWT_SECRET_FILE")
        .env_remove("EXCHANGE_ENV")
        .env_remove("JWT_SECRET")
        .env_remove("REDIS_URL")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match redis {
        Redis::Off => {
            cmd.env("REDIS_URL", "");
        }
        Redis::Unset => {}
        Redis::Url(url) => {
            cmd.env("REDIS_URL", url);
        }
    }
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
                return (guard, port);
            }
        }
        assert!(std::time::Instant::now() < deadline, "{bin} never came up");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn get(
    http: &reqwest::Client,
    port: u16,
    path: &str,
    token: Option<&str>,
) -> (StatusCode, Value) {
    let mut req = http.get(format!("http://127.0.0.1:{port}{path}"));
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    let r = req.send().await.expect("request");
    let status = r.status();
    (status, r.json().await.unwrap_or(Value::Null))
}

fn ids(body: &Value) -> Vec<i64> {
    body["items"]
        .as_array()
        .expect("items array")
        .iter()
        .map(|r| r["id"].as_i64().unwrap())
        .collect()
}

/// The `order_id` (a decimal string) of every order item.
fn order_ids(body: &Value) -> Vec<i64> {
    body["items"]
        .as_array()
        .expect("items array")
        .iter()
        .map(|r| {
            r["order_id"]
                .as_str()
                .expect("order_id string")
                .parse()
                .unwrap()
        })
        .collect()
}

/// The paging fields and the constant freshness fields of a list body.
fn assert_page(body: &Value, page: i64, page_size: i64, total: i64, total_pages: i64) {
    assert_eq!(body["page"], page, "{body}");
    assert_eq!(body["page_size"], page_size, "{body}");
    assert_eq!(body["total"], total, "{body}");
    assert_eq!(body["total_pages"], total_pages, "{body}");
    assert_eq!(body["total_capped"], false, "{body}");
    assert_fresh(body);
}

fn assert_fresh(body: &Value) {
    assert!(body["as_of"].is_string(), "{body}");
    assert_eq!(body["source"], "postgres");
    assert_eq!(
        body["lag_note"],
        "written by pg-writer asynchronously; may trail the live OMS by seconds"
    );
}

async fn redis_connection() -> Option<redis::aio::MultiplexedConnection> {
    let url =
        std::env::var("QUERY_TEST_REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:16379".into());
    let client = redis::Client::open(url).ok()?;
    tokio::time::timeout(
        Duration::from_secs(2),
        client.get_multiplexed_async_connection(),
    )
    .await
    .ok()?
    .ok()
}

#[tokio::test]
async fn query_service_serves_a_users_own_data() {
    let Some(pg) = db::create_pool_sized(&pg_url(), 2).await.ok() else {
        eprintln!("skip: no PG");
        return;
    };
    // Tests that boot an OMS close open orders before they start; hold the
    // drill lock so none runs between this seed and the assertions.
    let _drill = DrillGuard::acquire();
    db::run_migrations(&pg).await.expect("migrations");
    sqlx::query(POSITIONS_CLEANUP)
        .execute(&pg)
        .await
        .expect("positions cleanup");
    for sql in SEED {
        sqlx::query(sql).execute(&pg).await.expect(sql);
    }

    let (_query, port) = spawn("query-service", "QUERY_PORT", "/health", Redis::Off).await;
    let http = reqwest::Client::new();
    let (a, b, c) = (token(USER_A), token(USER_B), token(USER_C));
    let q = |path: String, t: &'static str| {
        let http = http.clone();
        async move { get(&http, port, &path, Some(t)).await }
    };

    let (status, body) = get(&http, port, "/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"status": "ok", "service": "query-service"}));

    // Funding account: every wallet row of the caller, coins included;
    // available = balance - frozen. /api/accounts is the same answer.
    for path in ["/api/funding-account", "/api/accounts"] {
        let (status, body) = q(path.into(), a).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert_page(&body, 1, 20, 2, 1);
        // Amounts are decimal strings with no `_atoms` field left.
        let rows: Vec<(String, String, String, String)> = body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                assert_eq!(r["user_id"], USER_A);
                assert!(
                    r.as_object()
                        .unwrap()
                        .keys()
                        .all(|k| !k.ends_with("_atoms")),
                    "{r}"
                );
                let text = |k: &str| {
                    r[k].as_str()
                        .unwrap_or_else(|| panic!("{k}: {r}"))
                        .to_string()
                };
                (
                    text("asset"),
                    text("balance"),
                    text("frozen"),
                    text("available"),
                )
            })
            .collect();
        let row = |a: &str, b: &str, f: &str, v: &str| {
            (a.to_string(), b.to_string(), f.to_string(), v.to_string())
        };
        assert_eq!(
            rows,
            [
                row("BTC", "1.5", "0", "1.5"),
                row("USDT", "12345", "345", "12000")
            ],
            "{path}"
        );
    }
    let (_, body) = q("/api/funding-account".into(), b).await;
    assert_eq!(ids(&body), [990450013]);
    let (_, body) = q("/api/funding-account".into(), c).await;
    assert_page(&body, 1, 20, 0, 0);

    // Trading account: the stored snapshot; available as the OMS
    // restores it (cash - used - order margin).
    let (status, body) = q("/api/trading-account".into(), a).await;
    assert_eq!(status, StatusCode::OK);
    assert_fresh(&body);
    assert_eq!(body["margin_asset"], "USDT");
    assert_eq!(body["snapshot"], true);
    // Decimal strings named like the OMS's GET /api/trading-account.
    assert_eq!(body["equity"], "105");
    assert_eq!(body["cash"], "100");
    assert_eq!(body["used_margin"], "16.8");
    assert_eq!(body["order_margin"], "3.2");
    assert_eq!(body["available"], "80");
    assert!(
        body.as_object()
            .unwrap()
            .keys()
            .all(|k| !k.ends_with("_atoms")),
        "{body}"
    );
    assert_eq!(body["status"], "margin_call");
    assert!(
        body["snapshot_note"]
            .as_str()
            .unwrap()
            .contains("unrealised PnL")
    );
    // No row: zeros and 'normal' as a default, flagged as no snapshot.
    let (status, body) = q("/api/trading-account".into(), b).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["snapshot"], false);
    assert_eq!(body["equity"], "0");
    assert_eq!(body["available"], "0");
    assert_eq!(body["status"], "normal");

    // Positions: one row per symbol, raw units and display units.
    let (status, body) = q("/api/positions".into(), a).await;
    assert_eq!(status, StatusCode::OK);
    assert_page(&body, 1, 20, 2, 1);
    assert_eq!(body["margin_asset"], "USDT");
    assert!(body["mark_based_fields"].is_string());
    let items = body["items"].as_array().unwrap();
    assert_eq!(items[0]["symbol"], "BTC_USDT");
    assert_eq!(items[0]["side"], "long");
    assert_eq!(items[0]["qty_lots"], 2500);
    assert_eq!(items[0]["entry_price_ticks"], 6000000);
    assert_eq!(items[0]["leverage"], 10);
    assert!(items[0].get("used_margin_atoms").is_none());
    assert_eq!(items[0]["quantity"], "0.0025");
    assert_eq!(items[0]["entry_price"], "60000");
    assert_eq!(items[0]["used_margin"], "15");
    assert_eq!(items[1]["symbol"], "ETH_USDT");
    assert_eq!(items[1]["side"], "short");
    assert_eq!(items[1]["quantity"], "0.003");
    assert_eq!(items[1]["entry_price"], "3000");
    assert!(items[0].get("unrealized_pnl").is_none());
    // Unknown symbol: raw fields, null display fields, no failure.
    let (status, body) = q("/api/positions".into(), c).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["items"][0]["symbol"], "ZZZ_USDT");
    assert_eq!(body["items"][0]["qty_lots"], 7);
    assert_eq!(body["items"][0]["quantity"], Value::Null);
    assert_eq!(body["items"][0]["entry_price"], Value::Null);
    assert_eq!(body["items"][0]["used_margin"], "0.5");
    let (_, body) = q("/api/positions".into(), b).await;
    assert_eq!(body["total"], 1);
    assert_eq!(body["items"][0]["side"], "short");
    // Other tests in this database hydrate every stored position, which
    // refuses a symbol the build does not list: remove the fixture positions.
    sqlx::query(POSITIONS_CLEANUP)
        .execute(&pg)
        .await
        .expect("positions cleanup");

    // Transfers: newest first, codes decoded, a rejected one with reason.
    let (status, body) = q("/api/transfers".into(), a).await;
    assert_eq!(status, StatusCode::OK);
    assert_page(&body, 1, 20, 3, 1);
    assert_eq!(ids(&body), [990450403, 990450402, 990450401]);
    let t = &body["items"];
    assert_eq!(t[0]["status"], "pending");
    assert_eq!(t[0]["direction"], "to_funding");
    assert_eq!(t[0]["finished_at"], Value::Null);
    assert_eq!(t[1]["status"], "rejected");
    assert_eq!(t[1]["reject_reason"], "insufficient_transferable");
    assert_eq!(t[1]["amount"], "999");
    assert_eq!(t[1]["client_transfer_id"], "qs-t2");
    assert_eq!(t[2]["status"], "done");
    assert_eq!(t[2]["direction"], "to_trading");
    assert_eq!(t[2]["reject_reason"], Value::Null);
    assert_eq!(t[2]["asset"], "USDT");
    let (_, body) = q("/api/transfers?page_size=1&page=2".into(), a).await;
    assert_eq!(ids(&body), [990450402]);
    assert_page(&body, 2, 1, 3, 3);
    let (_, body) = q("/api/transfers".into(), b).await;
    assert_eq!(ids(&body), [990450404]);
    // Past 10000 rows the total stops and says so; a page starting past
    // the cap is empty; the last reachable page is full.
    let (_, body) = q("/api/transfers".into(), c).await;
    assert_eq!(body["total"], 10_000);
    assert_eq!(body["total_capped"], true);
    assert_eq!(body["total_pages"], 500);
    assert_eq!(ids(&body)[0], 990470001);
    let (_, body) = q("/api/transfers?page=500".into(), c).await;
    assert_eq!(ids(&body).len(), 20);
    assert_eq!(*ids(&body).last().unwrap(), 990460002);
    let (status, body) = q("/api/transfers?page=501".into(), c).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ids(&body), Vec::<i64>::new());
    assert_eq!(body["total"], 10_000);
    assert_eq!(body["total_capped"], true);

    // Orders: newest first, status aliases, symbol filter, page size.
    let (_, body) = q("/api/orders".into(), a).await;
    assert_eq!(
        order_ids(&body),
        [990450105, 990450104, 990450103, 990450102, 990450101]
    );
    assert_page(&body, 1, 20, 5, 1);
    let (_, body) = q("/api/orders?status=open".into(), a).await;
    assert_eq!(order_ids(&body), [990450102, 990450101]);
    assert_eq!(body["total"], 2);
    let (_, body) = q("/api/orders?status=history".into(), a).await;
    assert_eq!(order_ids(&body), [990450105, 990450104, 990450103]);
    assert_eq!(body["total"], 3);
    let (_, body) = q("/api/orders?status=canceled".into(), a).await;
    assert_eq!(order_ids(&body), [990450104]);
    assert_eq!(
        (&body["items"][0]["status"], &body["items"][0]["reason"]),
        (&json!("canceled"), &json!("user_canceled"))
    );
    let (status, body) = q("/api/orders?status=CANCELED".into(), a).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "an unknown status name is refused"
    );
    assert!(body["error"].is_string());
    let (_, body) = q("/api/orders?symbol=ETH_USDT".into(), a).await;
    assert_eq!(order_ids(&body), [990450105, 990450104]);
    assert_eq!(body["total"], 2);
    let (_, body) = q("/api/orders?limit=2".into(), a).await;
    assert_eq!(order_ids(&body), [990450105, 990450104]);
    assert_page(&body, 1, 2, 5, 3);
    let (_, body) = q(
        "/api/orders?symbol=ETH_USDT&status=history&page_size=1".into(),
        a,
    )
    .await;
    assert_eq!(order_ids(&body), [990450105]);
    assert_page(&body, 1, 1, 2, 2);

    // Paging over 45 orders, pairs sharing a created_at: pages are
    // disjoint, ordered newest first with the id breaking ties, and
    // together they are every order once.
    let all: Vec<i64> = (1..=45).rev().map(|i| 990451000 + i).collect();
    let mut seen = Vec::new();
    for (page, len) in [(1, 20), (2, 20), (3, 5)] {
        let (status, body) = q(format!("/api/orders?page={page}"), c).await;
        assert_eq!(status, StatusCode::OK);
        assert_page(&body, page, 20, 45, 3);
        assert_eq!(order_ids(&body).len(), len);
        seen.extend(order_ids(&body));
    }
    assert_eq!(seen, all);
    let (status, body) = q("/api/orders?page=4".into(), c).await;
    assert_eq!(status, StatusCode::OK);
    assert_page(&body, 4, 20, 45, 3);
    assert_eq!(order_ids(&body), Vec::<i64>::new());
    let (_, body) = q("/api/orders?page_size=200".into(), c).await;
    assert_eq!(order_ids(&body), all);
    let open: Vec<i64> = all
        .iter()
        .copied()
        .filter(|id| (id - 990451000) % 3 != 0)
        .collect();
    let (_, p1) = q("/api/orders?status=open&page_size=25".into(), c).await;
    let (_, p2) = q("/api/orders?status=open&page_size=25&page=2".into(), c).await;
    assert_page(&p1, 1, 25, 30, 2);
    assert_eq!([order_ids(&p1), order_ids(&p2)].concat(), open);
    let (_, body) = q("/api/orders?status=history&page_size=10&page=2".into(), c).await;
    assert_page(&body, 2, 10, 15, 2);
    assert_eq!(order_ids(&body).len(), 5);

    // Refused paging parameters: 400 with a JSON error, never clamped.
    for bad in [
        "page_size=0",
        "page_size=201",
        "limit=100000",
        "page=0",
        "page=abc",
        "page_size=5&limit=5",
    ] {
        for list in [
            "/api/orders",
            "/api/fills",
            "/api/trades",
            "/api/transfers",
            "/api/positions",
            "/api/funding-account",
        ] {
            let (status, body) = q(format!("{list}?{bad}"), a).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{list}?{bad}");
            assert!(body["error"].is_string(), "{list}?{bad}: {body}");
        }
    }

    // One order by `order_id=`: the owner gets it as the single item; another
    // user's id is an empty page, exactly like an id that does not exist.
    let (status, body) = q("/api/orders?order_id=990450101".into(), a).await;
    assert_eq!(status, StatusCode::OK);
    assert_page(&body, 1, 20, 1, 1);
    assert_eq!(order_ids(&body), [990450101]);
    let order = &body["items"][0];
    assert_eq!(order["client_order_id"], "qs-1");
    assert_eq!(order["order_id"], "990450101");
    assert_eq!(order["price"], "60000");
    assert_eq!(order["quantity"], "0.1");
    assert_eq!(order["filled_quantity"], "0");
    assert_eq!(
        (&order["side"], &order["status"], &order["reason"]),
        (&json!("buy"), &json!("pending"), &Value::Null)
    );
    assert_eq!(
        (&order["type"], &order["time_in_force"], &order["source"]),
        (&json!("limit"), &json!("gtc"), &json!("api_rest"))
    );
    assert!(order.get("user_id").is_none(), "no user_id: {order}");
    let (status, foreign) = q("/api/orders?order_id=990450201".into(), a).await;
    assert_eq!(status, StatusCode::OK);
    let (status, missing) = q("/api/orders?order_id=990459999".into(), a).await;
    assert_eq!(status, StatusCode::OK);
    for body in [&foreign, &missing] {
        assert_page(body, 1, 20, 0, 0);
        assert_eq!(order_ids(body), Vec::<i64>::new());
    }
    let (_, body) = q("/api/orders?order_id=990450201".into(), b).await;
    assert_eq!(order_ids(&body), [990450201]);
    let (_, body) = q("/api/orders?order_id=990450101&status=history".into(), a).await;
    assert_eq!(body["total"], 0, "order_id combines with the other filters");
    for bad in ["abc", "0", "-1"] {
        let (status, body) = q(format!("/api/orders?order_id={bad}"), a).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "order_id={bad}");
        assert!(body["error"].is_string());
    }
    // No path parameters: the old single-order path is not a route.
    let (status, _) = q("/api/orders/990450101".into(), a).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Fills: one per side of each trade, newest first; /api/trades is the
    // same handler. The self-trade 303 lists both of user A's fills.
    let trade_ids = |body: &Value| -> Vec<(i64, String)> {
        body["items"]
            .as_array()
            .expect("items array")
            .iter()
            .map(|r| {
                (
                    r["trade_id"]
                        .as_str()
                        .expect("trade_id string")
                        .parse()
                        .unwrap(),
                    r["liquidity"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    };
    let (_, body) = q("/api/fills".into(), a).await;
    let expected_a = [
        (990450303, "maker".to_string()),
        (990450303, "taker".to_string()),
        (990450302, "taker".to_string()),
        (990450301, "taker".to_string()),
    ];
    assert_eq!(trade_ids(&body), expected_a);
    assert_page(&body, 1, 20, 4, 1);
    let (_, trades) = q("/api/trades".into(), a).await;
    assert_eq!(trades["items"], body["items"]);
    let f = &body["items"][3];
    assert_eq!(
        (
            &f["symbol"],
            &f["order_id"],
            &f["side"],
            &f["price"],
            &f["quantity"]
        ),
        (
            &json!("BTC_USDT"),
            &json!("990450103"),
            &json!("buy"),
            &json!("60500"),
            &json!("0.3")
        )
    );
    assert_eq!(
        (&f["fee"], &f["fee_asset"], &f["realized_pnl"]),
        (&json!("9.075"), &json!("USDT"), &json!("0"))
    );
    assert_eq!(f["time"], 1_767_398_460_000i64);
    assert!(
        f["client_order_id"].is_null() && f.get("user_id").is_none(),
        "{f}"
    );
    let (_, body) = q("/api/fills?symbol=BTC_USDT&limit=1".into(), a).await;
    assert_eq!(trade_ids(&body), [(990450303, "maker".to_string())]);
    assert_page(&body, 1, 1, 4, 4);
    let (_, body) = q("/api/fills?page_size=3&page=2".into(), a).await;
    assert_eq!(trade_ids(&body), [(990450301, "taker".to_string())]);
    let (_, body) = q("/api/fills?order_id=990450102".into(), a).await;
    assert_eq!(
        trade_ids(&body),
        [
            (990450303, "maker".to_string()),
            (990450302, "taker".to_string())
        ]
    );
    let (_, body) = q("/api/fills".into(), b).await;
    assert_eq!(
        trade_ids(&body),
        [
            (990450302, "maker".to_string()),
            (990450301, "maker".to_string())
        ]
    );
    assert_eq!(body["items"][0]["side"], "buy");
    assert_eq!(body["items"][1]["realized_pnl"], "1.5");
    assert_eq!(body["items"][1]["fee"], "-3.63");
    let (status, body) = q("/api/fills?order_id=abc".into(), a).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].is_string());

    // No token, a malformed token, and a token signed with another secret.
    let dev_default = jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &json!({"sub": USER_A, "email": "qs@query.test", "exp": 4102444800u64}),
        &jsonwebtoken::EncodingKey::from_secret(b"exchange_jwt_secret_change_in_prod"),
    )
    .unwrap();
    let private = [
        "/api/funding-account",
        "/api/accounts",
        "/api/trading-account",
        "/api/positions",
        "/api/orders",
        "/api/orders?order_id=990450101",
        "/api/fills",
        "/api/trades",
        "/api/transfers",
    ];
    for path in private {
        let (status, _) = get(&http, port, path, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} without a token");
        let (status, _) = get(&http, port, path, Some("bad.token.x")).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{path} with a malformed token"
        );
        let (status, _) = get(&http, port, path, Some(&dev_default)).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{path} with a foreign token"
        );
    }

    // Revocation, against a real Redis.
    match redis_connection().await {
        None => println!("skip: no Redis at QUERY_TEST_REDIS_URL, revocation not tested"),
        Some(mut redis) => {
            let url = std::env::var("QUERY_TEST_REDIS_URL")
                .unwrap_or_else(|_| "redis://127.0.0.1:16379".into());
            let (_checked, checked_port) =
                spawn("query-service", "QUERY_PORT", "/health", Redis::Url(&url)).await;
            let r = token(USER_R);
            let key = lightning_domain::user::user_service::REDIS_REVOKED_KEY;
            let _: () = redis::cmd("SREM")
                .arg(key)
                .arg(USER_R)
                .query_async(&mut redis)
                .await
                .unwrap();
            for path in private {
                let (status, _) = get(&http, checked_port, path, Some(r)).await;
                assert_ne!(
                    status,
                    StatusCode::UNAUTHORIZED,
                    "{path} before the revocation"
                );
            }
            let _: () = redis::cmd("SADD")
                .arg(key)
                .arg(USER_R)
                .query_async(&mut redis)
                .await
                .unwrap();
            for path in private {
                let (status, body) = get(&http, checked_port, path, Some(r)).await;
                assert_eq!(
                    status,
                    StatusCode::UNAUTHORIZED,
                    "{path} after the revocation"
                );
                assert_eq!(body["error"], "token revoked");
            }
            // Others are unaffected.
            let (status, _) = get(&http, checked_port, "/api/orders", Some(a)).await;
            assert_eq!(status, StatusCode::OK);
            let _: () = redis::cmd("SREM")
                .arg(key)
                .arg(USER_R)
                .query_async(&mut redis)
                .await
                .unwrap();
            let (status, _) = get(&http, checked_port, "/api/orders", Some(r)).await;
            assert_eq!(status, StatusCode::OK, "revocation lifted");
            println!("QUERY-SERVICE-REVOCATION-RAN");
        }
    }

    // A Redis that cannot be reached: 503, not a pass.
    let dead = format!("redis://127.0.0.1:{}", free_port());
    let (_dead, dead_port) =
        spawn("query-service", "QUERY_PORT", "/health", Redis::Url(&dead)).await;
    let (status, _) = get(&http, dead_port, "/api/orders", Some(a)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (status, _) = get(&http, dead_port, "/api/orders", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "no token is still 401");

    // REDIS_URL unset means the local default, not "off": with nothing
    // listening there the answer is 503 too.
    let default_up = std::net::TcpStream::connect_timeout(
        &"127.0.0.1:6379".parse().unwrap(),
        Duration::from_millis(300),
    )
    .is_ok();
    if default_up {
        println!("skip: something listens on 127.0.0.1:6379, unset-REDIS_URL case not tested");
    } else {
        let (_unset, unset_port) =
            spawn("query-service", "QUERY_PORT", "/health", Redis::Unset).await;
        let (status, _) = get(&http, unset_port, "/api/orders", Some(a)).await;
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "unset REDIS_URL fails closed"
        );
        println!("QUERY-SERVICE-REDIS-DEFAULT-RAN");
    }

    // The private paths are gone from lightning-data.
    let (_data, data_port) =
        spawn("lightning-data", "DATA_PORT", "/api/symbols", Redis::Unset).await;
    for path in [
        "/api/accounts",
        "/api/orders",
        "/api/orders/990450101",
        "/api/fills",
        "/api/trades",
        "/api/positions",
    ] {
        let (status, _) = get(&http, data_port, path, Some(a)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "lightning-data {path}");
    }
    println!("QUERY-SERVICE-TEST-RAN");
}
