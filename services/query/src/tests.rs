//! Order history over PostgreSQL, with the rows written by pg-writer's
//! batch from persist frames. Order rows are permanent: pg-writer closes
//! them (CANCELED / COMPLETED / REJECTED) instead of deleting them, so
//! history and the trades join see closed orders. Skips without
//! PostgreSQL at DATABASE_URL.
use super::*;
use lightning_infra::db;
use lightning_storage::pg::pg_store::PgWriteBatch;
use lightning_transport::wire::persist_event::{
    OrderDeletePayload, OrderFillUpdatePayload, OrderUpsertPayload, PersistFrame, pack_str,
};

async fn try_pg() -> Option<PgPool> {
    let url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
    let pg = db::create_pool_sized(&url, 2).await.ok()?;
    db::run_migrations(&pg).await.ok()?;
    Some(pg)
}

async fn user(pg: &PgPool, tag: &str) -> i64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    sqlx::query_scalar("INSERT INTO users (email, password_hash) VALUES ($1, 'x') RETURNING id")
        .bind(format!("query_{tag}_{nanos}@lightning.test"))
        .fetch_one(pg)
        .await
        .unwrap()
}

fn upsert(id: i64, user: i64, side: u8, status: u8, filled: f64) -> PersistFrame {
    PersistFrame::order_upsert(OrderUpsertPayload {
        id,
        user_id: user,
        symbol: pack_str("BTC_USDT"),
        side,
        status,
        _pad: [0; 6],
        order_type: pack_str("limit"),
        price: 50_000.0,
        qty: 0.01,
        filled,
        freeze_price: 50_000.0,
        client_order_id: pack_str(""),
        created_at_ms: 1_700_000_000_000,
    })
}

/// Apply frames the way pg-writer does, one flush per frame.
async fn write(pg: &PgPool, frames: &[PersistFrame]) {
    for frame in frames {
        let mut batch = PgWriteBatch::new();
        assert!(batch.push(frame));
        batch.flush(pg).await.unwrap();
    }
}

async fn get(pg: &PgPool, user: i64, uri: &str) -> Value {
    let token = user_service::refresh_token(&user_service::Claims {
        sub: user,
        email: String::new(),
        exp: 0,
    })
    .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("Authorization", format!("Bearer {token}").parse().unwrap());
    let state = State(AppState { db: Arc::new(pg.clone()), revocations: None });
    let paging = PageParams::default();
    let response = if uri == "trades" {
        handle_trades(state, headers, Query(TradeQuery { symbol: None, paging })).await
    } else {
        let status = (!uri.is_empty()).then(|| uri.to_string());
        handle_orders(state, headers, Query(OrderQuery { symbol: None, status, id: None, paging })).await
    };
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&body).unwrap()
}

fn ids_and_statuses(rows: &Value) -> Vec<(i64, String)> {
    let mut out: Vec<(i64, String)> = rows["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["id"].as_i64().unwrap(), r["status"].as_str().unwrap().to_string()))
        .collect();
    out.sort();
    out
}

async fn cleanup(pg: &PgPool, users: &[i64]) {
    for sql in [
        "DELETE FROM trades WHERE buy_order_id IN (SELECT id FROM orders WHERE user_id = ANY($1))",
        "DELETE FROM orders WHERE user_id = ANY($1)",
        "DELETE FROM users WHERE id = ANY($1)",
    ] {
        let _ = sqlx::query(sql).bind(users).execute(pg).await;
    }
}

#[tokio::test]
async fn history_shows_closed_orders_and_trades_keep_their_order() {
    let Some(pg) = try_pg().await else {
        println!("skip: no PostgreSQL");
        return;
    };
    let (trader, maker) = (user(&pg, "trader").await, user(&pg, "maker").await);
    let base = 970_000_000_000 + trader * 10;
    let (open, cancelled, taker, rejected, maker_order) = (base, base + 1, base + 2, base + 3, base + 4);
    let cancel = OrderFillUpdatePayload { id: cancelled, filled: 0.004, status: 3, _pad: [0; 7] };
    write(
        &pg,
        &[
            upsert(open, trader, 0, 0, 0.0),
            upsert(cancelled, trader, 0, 0, 0.0),
            PersistFrame::order_fill_update(cancel),
            // A taker filled on arrival: its first frame is the closed row.
            upsert(taker, trader, 0, 2, 0.01),
            upsert(rejected, trader, 0, 0, 0.0),
            PersistFrame::order_delete(OrderDeletePayload { id: rejected }),
            upsert(maker_order, maker, 1, 1, 0.01),
        ],
    )
    .await;
    sqlx::query(
        "INSERT INTO trades (symbol, buy_order_id, sell_order_id, price_atoms, quantity_atoms)
         VALUES ('BTC_USDT', $1, $2, 5000000000000, 1000000)",
    )
    .bind(taker)
    .bind(maker_order)
    .execute(&pg)
    .await
    .unwrap();

    let history = ids_and_statuses(&get(&pg, trader, "history").await);
    assert_eq!(
        history,
        vec![
            (cancelled, "CANCELED".to_string()),
            (taker, "COMPLETED".to_string()),
            (rejected, "REJECTED".to_string()),
        ]
    );
    let open_rows = ids_and_statuses(&get(&pg, trader, "open").await);
    assert_eq!(open_rows, vec![(open, "PENDING".to_string())]);
    assert_eq!(ids_and_statuses(&get(&pg, trader, "").await).len(), 4, "no filter: every order");

    // The filled taker's order row is there, so its trade is the trader's.
    let trades = get(&pg, trader, "trades").await;
    let trades = trades["items"].as_array().unwrap();
    assert_eq!(trades.len(), 1);
    assert_eq!(trades[0]["side"], "buy");
    let maker_trades = get(&pg, maker, "trades").await;
    assert_eq!(maker_trades["items"][0]["side"], "sell");

    cleanup(&pg, &[trader, maker]).await;
}

fn params(page: Option<&str>, page_size: Option<&str>, limit: Option<&str>) -> PageParams {
    PageParams {
        page: page.map(str::to_string),
        page_size: page_size.map(str::to_string),
        limit: limit.map(str::to_string),
    }
}

#[test]
fn paging_defaults_alias_and_refusals() {
    let ok = |p: PageParams| Paging::parse(&p).ok().map(|p| (p.page, p.page_size, p.offset()));
    assert_eq!(ok(params(None, None, None)), Some((1, 20, 0)));
    assert_eq!(ok(params(Some("3"), Some("200"), None)), Some((3, 200, 400)));
    assert_eq!(ok(params(None, None, Some("7"))), Some((1, 7, 0)), "limit is an alias");
    for bad in [
        params(None, Some("0"), None),
        params(None, Some("201"), None),
        params(None, Some("x"), None),
        params(None, None, Some("100000")),
        params(Some("0"), None, None),
        params(Some("-1"), None, None),
        params(Some(&i64::MAX.to_string()), None, None),
        params(None, Some("5"), Some("5")),
    ] {
        let response = Paging::parse(&bad).unwrap_err();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
}

#[test]
fn page_body_counts_pages() {
    let p = Paging { page: 2, page_size: 20 };
    let body = page_body(vec![], p, 41);
    assert_eq!(body["total_pages"], 3);
    assert_eq!(body["source"], "postgres");
    assert_eq!(page_body(vec![], p, 0)["total_pages"], 0);
    assert_eq!(page_body(vec![], p, 41)["total_capped"], false);
    // The count reads at most COUNT_CAP + 1 rows; one more than the cap
    // means "more than the cap".
    let capped = page_body(vec![], Paging { page: 1, page_size: 200 }, COUNT_CAP + 1);
    assert_eq!(capped["total"], COUNT_CAP);
    assert_eq!(capped["total_capped"], true);
    assert_eq!(capped["total_pages"], 50);
    let exact = page_body(vec![], Paging { page: 1, page_size: 200 }, COUNT_CAP);
    assert_eq!(exact["total_capped"], false);
}

#[test]
fn pages_past_the_cap_read_nothing() {
    assert_eq!(Paging { page: 50, page_size: 200 }.read_limit(), 200);
    assert_eq!(Paging { page: 51, page_size: 200 }.read_limit(), 0);
    assert_eq!(Paging { page: 500, page_size: 20 }.read_limit(), 20);
    assert_eq!(Paging { page: 501, page_size: 20 }.read_limit(), 0);
    // A page that straddles the cap stops at row 10000.
    assert_eq!(Paging { page: 334, page_size: 30 }.read_limit(), 10);
    assert_eq!(Paging { page: 335, page_size: 30 }.read_limit(), 0);
}

async fn body_of(response: Response) -> Value {
    serde_json::from_slice(&axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap()
}

/// The service pool cuts statements off; a cut-off statement is a 503 and
/// any other database error a generic 500, the detail only in the log.
#[tokio::test]
async fn statement_timeout_is_503_and_errors_are_generic() {
    let url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
    let Ok(pg) = connect(&url, 50, 1000).await else {
        println!("skip: no PostgreSQL");
        return;
    };
    let timeout: String = sqlx::query_scalar("SHOW statement_timeout").fetch_one(&pg).await.unwrap();
    assert_eq!(timeout, "50ms");

    let slow = sqlx::query("SELECT pg_sleep(1)").execute(&pg).await.unwrap_err();
    let response = db_error(slow);
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = body_of(response).await;
    assert_eq!(body, json!({"error": "query timed out"}));

    let broken = sqlx::query("SELECT no_such_column FROM orders").execute(&pg).await.unwrap_err();
    let response = db_error(broken);
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body_of(response).await, json!({"error": "internal error"}));
}

#[test]
fn unknown_symbol_warns_once_a_minute() {
    let t0 = std::time::Instant::now();
    assert!(should_warn("TEST_WARN_X", t0));
    assert!(!should_warn("TEST_WARN_X", t0 + std::time::Duration::from_secs(59)));
    assert!(should_warn("TEST_WARN_Y", t0), "per symbol");
    assert!(should_warn("TEST_WARN_X", t0 + std::time::Duration::from_secs(60)));
}

/// A pool with no free connection gives up after the acquire timeout,
/// and that is a 503; so is an unreachable database (I/O error).
#[tokio::test]
async fn pool_exhaustion_and_io_errors_are_503() {
    let url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
    let Ok(pg) = pool_options(2000, 100).max_connections(1).connect(&url).await else {
        println!("skip: no PostgreSQL");
        return;
    };
    let read_only: String = sqlx::query_scalar("SHOW default_transaction_read_only")
        .fetch_one(&pg)
        .await
        .unwrap();
    assert_eq!(read_only, "on");
    let write = sqlx::query("CREATE TEMP TABLE query_pool_probe (x int)").execute(&pg).await;
    assert!(write.is_err(), "the pool is read-only");

    let held = pg.acquire().await.unwrap();
    let started = std::time::Instant::now();
    let starved = pg.acquire().await.unwrap_err();
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    assert!(matches!(starved, sqlx::Error::PoolTimedOut), "{starved:?}");
    let response = db_error(starved);
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body_of(response).await, json!({"error": "database unavailable"}));
    drop(held);

    let io = sqlx::Error::Io(std::io::Error::new(std::io::ErrorKind::ConnectionReset, "reset"));
    assert_eq!(db_error(io).status(), StatusCode::SERVICE_UNAVAILABLE);
}
