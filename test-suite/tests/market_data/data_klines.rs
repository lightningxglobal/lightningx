//! lightning-data serves /api/klines from the `klines` table (written by
//! kline-service): the most recent N bars, ascending by time.

#[path = "../service_bin/mod.rs"]
mod service_bin;

#[path = "../common/mod.rs"]
mod common;

use std::process::{Command, Stdio};
use std::time::Duration;

use common::*;
use lightning_infra::db;
use serde_json::Value;

const SYMBOL: &str = "KLT_USDT";
static PORT: common::LazyPort = common::LazyPort::new();

async fn klines(http: &reqwest::Client, query: &str) -> Vec<Value> {
    let r = http
        .get(format!("http://127.0.0.1:{PORT}/api/klines?{query}"))
        .send()
        .await
        .expect("request");
    assert!(r.status().is_success(), "{query}: {}", r.status());
    r.json::<Vec<Value>>().await.expect("json array")
}

fn times(bars: &[Value]) -> Vec<i64> {
    bars.iter().map(|b| b["time"].as_i64().unwrap()).collect()
}

#[tokio::test]
async fn data_klines_reads_the_klines_table() {
    let Some(pg) = db::create_pool_sized(&pg_url(), 2).await.ok() else {
        eprintln!("skip: no PG");
        return;
    };
    db::run_migrations(&pg).await.expect("migrations");
    lightning_infra::db::register_instrument(&pg, SYMBOL).await.expect("register symbol");
    sqlx::query("DELETE FROM klines WHERE instrument_id = instrument_id_of($1)")
        .bind(SYMBOL)
        .execute(&pg)
        .await
        .unwrap();
    for (i, open_time) in [600i64, 660, 720, 780, 840].into_iter().enumerate() {
        let close = (i + 1) as f64;
        sqlx::query(
            "INSERT INTO klines (instrument_id, interval, open_time, open, high, low, close, volume, close_time, trade_count)
             VALUES (instrument_id_of($1), '1m', $2, $3, $3, $3, $3, 1.0, $4, 1)",
        )
        .bind(SYMBOL)
        .bind(open_time)
        .bind(close)
        .bind(open_time + 59)
        .execute(&pg)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO klines (instrument_id, interval, open_time, open, high, low, close, volume, close_time, trade_count)
         VALUES (instrument_id_of($1), '5m', 600, 1.0, 5.0, 1.0, 5.0, 5.0, 899, 5)",
    )
    .bind(SYMBOL)
    .execute(&pg)
    .await
    .unwrap();

    let mut cmd = Command::new(service_bin::path("lightning-data"));
    cmd.env("DATABASE_URL", pg_url())
        .env("DATA_PORT", PORT.to_string())
        .env("RUST_LOG", "warn")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let _server = ProcGuard::spawn("lightning-data", &mut cmd).expect("spawn lightning-data");

    let http = reqwest::Client::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(40);
    loop {
        if let Ok(r) = http
            .get(format!("http://127.0.0.1:{PORT}/api/symbols"))
            .send()
            .await
        {
            if r.status().is_success() {
                break;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "lightning-data never came up"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    // (a) most recent N, ascending
    let bars = klines(&http, &format!("symbol={SYMBOL}&interval=1m&limit=3")).await;
    assert_eq!(times(&bars), vec![720, 780, 840]);
    let closes: Vec<f64> = bars.iter().map(|b| b["close"].as_f64().unwrap()).collect();
    assert_eq!(closes, vec![3.0, 4.0, 5.0]);

    // (b) defaults: interval 1m, limit 200
    let bars = klines(&http, &format!("symbol={SYMBOL}")).await;
    assert_eq!(times(&bars), vec![600, 660, 720, 780, 840]);

    // (c) another stored interval
    let bars = klines(&http, &format!("symbol={SYMBOL}&interval=5m")).await;
    assert_eq!(times(&bars), vec![600]);

    // (d) unsupported interval
    assert!(
        klines(&http, &format!("symbol={SYMBOL}&interval=4h"))
            .await
            .is_empty()
    );

    // (e) limit is clamped
    assert_eq!(
        times(&klines(&http, &format!("symbol={SYMBOL}&limit=0")).await),
        vec![840]
    );
    assert_eq!(
        times(&klines(&http, &format!("symbol={SYMBOL}&limit=-5")).await),
        vec![840]
    );
    assert_eq!(
        klines(&http, &format!("symbol={SYMBOL}&limit=999999"))
            .await
            .len(),
        5
    );

    // (f) unknown symbol
    assert!(klines(&http, "symbol=NOPE_USDT").await.is_empty());

    sqlx::query("DELETE FROM klines WHERE instrument_id = instrument_id_of($1)")
        .bind(SYMBOL)
        .execute(&pg)
        .await
        .unwrap();
}
