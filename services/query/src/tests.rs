//! Order history over PostgreSQL, with the rows written by pg-writer's
//! batch from persist frames. Order rows are permanent: pg-writer closes
//! them (canceled / filled / rejected) instead of deleting them, so
//! history and the fills list see closed orders. Skips without
//! PostgreSQL at DATABASE_URL.
use super::*;
use lightning_infra::db;
use lightning_storage::pg::pg_store::PgWriteBatch;
use lightning_transport::wire::persist_event::{
    OrderFillV2Payload, OrderUpsertV2Payload, PersistFrame, pack_str,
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

/// A BTC_USDT limit GTC order of 0.01 at 50,000. `side` and `status` are
/// model codes (buy 1, sell 2; open 2, filled 4, rejected 6, ...).
fn upsert(id: i64, user: i64, side: u8, status: u8, reason: u8, filled_atoms: i64) -> PersistFrame {
    PersistFrame::order_upsert_v2(payload(id, user, side, status, reason, filled_atoms))
}

fn payload(
    id: i64,
    user: i64,
    side: u8,
    status: u8,
    reason: u8,
    filled_atoms: i64,
) -> OrderUpsertV2Payload {
    OrderUpsertV2Payload {
        id,
        user_id: user,
        instrument_id: lightning_transport::wire::instruments::ensure(&pack_str("BTC_USDT")),
        trading_account_no: 0,
        side,
        order_type: 1,
        time_in_force: 1,
        flags: 0,
        source: 1,
        status,
        reason,
        client_order_id_len: 0,
        price_atoms: 5_000_000_000_000,
        quantity_atoms: 1_000_000,
        filled_atoms,
        parent_order_id: 0,
        client_order_id: [0; 32],
        created_at_ms: 1_700_000_000_000,
    }
}

/// Apply frames the way pg-writer does, one flush per frame.
async fn write(pg: &PgPool, frames: &[PersistFrame]) {
    for frame in frames {
        let mut batch = PgWriteBatch::new();
        assert!(batch.push(frame));
        batch.flush(pg).await.unwrap();
    }
}

fn bearer(user: i64) -> HeaderMap {
    let token = user_service::refresh_token(&user_service::Claims {
        sub: user,
        email: String::new(),
        exp: 0,
    })
    .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("Authorization", format!("Bearer {token}").parse().unwrap());
    headers
}

/// GET /api/orders with `status=` and `order_id=`; the status and body.
async fn orders(
    pg: &PgPool,
    user: i64,
    status: Option<&str>,
    order_id: Option<&str>,
) -> (StatusCode, Value) {
    let state = State(AppState {
        units: Default::default(),
        db: Arc::new(pg.clone()),
        revocations: None,
    });
    let query = OrderQuery {
        client_order_id: None,
        start_ms: None,
        end_ms: None,
        symbol: None,
        status: status.map(str::to_string),
        order_id: order_id.map(str::to_string),
        paging: PageParams::default(),
    };
    let response = handle_orders(state, bearer(user), Ok(Query(query))).await;
    let status = response.status();
    (status, body_of(response).await)
}

/// GET /api/fills with `symbol=` and `order_id=`; the status and body.
async fn fills(
    pg: &PgPool,
    user: i64,
    symbol: Option<&str>,
    order_id: Option<&str>,
) -> (StatusCode, Value) {
    let state = State(AppState {
        units: Default::default(),
        db: Arc::new(pg.clone()),
        revocations: None,
    });
    let query = FillQuery {
        side: None,
        start_ms: None,
        end_ms: None,
        symbol: symbol.map(str::to_string),
        order_id: order_id.map(str::to_string),
        paging: PageParams::default(),
    };
    let response = handle_fills(state, bearer(user), Ok(Query(query))).await;
    let status = response.status();
    (status, body_of(response).await)
}

/// A `status=` value for GET /api/orders ("" for none).
async fn get(pg: &PgPool, user: i64, status_filter: &str) -> Value {
    let (status, body) = orders(
        pg,
        user,
        (!status_filter.is_empty()).then_some(status_filter),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// One `fills` row. `liquidity` and `side` are model codes; `at_ms` is the
/// fill time.
#[allow(clippy::too_many_arguments)]
async fn fill(
    pg: &PgPool,
    symbol: &str,
    trade_id: i64,
    liquidity: i16,
    order_id: i64,
    user: i64,
    side: i16,
    at_ms: i64,
) {
    sqlx::query(
        "INSERT INTO fills (instrument_id, trade_id, liquidity, order_id, user_id, side, price_atoms,
                            quantity_atoms, fee_atoms, realized_pnl_atoms, created_at)
         VALUES (instrument_id_of($1), $2, $3, $4, $5, $6, 5000000000000, 1000000, -2500, 150000000,
                 to_timestamp($7::double precision / 1000))",
    )
    .bind(symbol)
    .bind(trade_id)
    .bind(liquidity)
    .bind(order_id)
    .bind(user)
    .bind(side)
    .bind(at_ms)
    .execute(pg)
    .await
    .unwrap();
}

/// (order_id, status name, reason name) of every item, sorted by id.
fn ids_and_statuses(rows: &Value) -> Vec<(i64, String, Option<String>)> {
    let mut out: Vec<(i64, String, Option<String>)> = rows["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["order_id"].as_str().unwrap().parse().unwrap(),
                r["status"].as_str().unwrap().to_string(),
                r["reason"].as_str().map(str::to_string),
            )
        })
        .collect();
    out.sort();
    out
}

async fn cleanup(pg: &PgPool, users: &[i64]) {
    for sql in [
        "DELETE FROM fills WHERE user_id = ANY($1)",
        "DELETE FROM trades WHERE buy_order_id IN (SELECT id FROM orders WHERE user_id = ANY($1))",
        "DELETE FROM orders WHERE user_id = ANY($1)",
        "DELETE FROM users WHERE id = ANY($1)",
    ] {
        let _ = sqlx::query(sql).bind(users).execute(pg).await;
    }
}

#[tokio::test]
async fn history_shows_closed_orders_and_fills_keep_their_order() {
    let Some(pg) = try_pg().await else {
        println!("skip: no PostgreSQL");
        return;
    };
    let (trader, maker) = (user(&pg, "trader").await, user(&pg, "maker").await);
    let base = 970_000_000_000 + trader * 10;
    let (open, cancelled, taker, rejected, maker_order) =
        (base, base + 1, base + 2, base + 3, base + 4);
    let cancel = OrderFillV2Payload {
        id: cancelled,
        filled_atoms: 400_000,
        status: 5,
        reason: 1,
        _pad: [0; 6],
    };
    let reject = OrderFillV2Payload {
        id: rejected,
        filled_atoms: 0,
        status: 6,
        reason: 31,
        _pad: [0; 6],
    };
    write(
        &pg,
        &[
            upsert(open, trader, 1, 2, 0, 0),
            upsert(cancelled, trader, 1, 2, 0, 0),
            PersistFrame::order_fill_v2(cancel),
            // A taker filled on arrival: its first frame is the closed row.
            upsert(taker, trader, 1, 4, 0, 1_000_000),
            upsert(rejected, trader, 1, 1, 0, 0),
            PersistFrame::order_fill_v2(reject),
            upsert(maker_order, maker, 2, 3, 0, 1_000_000),
        ],
    )
    .await;
    // The filled taker bought from the maker: trade `taker`, two fills.
    fill(
        &pg,
        "BTC_USDT",
        taker,
        2,
        taker,
        trader,
        1,
        1_700_000_000_000,
    )
    .await;
    fill(
        &pg,
        "BTC_USDT",
        taker,
        1,
        maker_order,
        maker,
        2,
        1_700_000_000_000,
    )
    .await;

    let row = |id, status: &str, reason: Option<&str>| {
        (id, status.to_string(), reason.map(str::to_string))
    };
    let (user_canceled, rejected_reason) = ("user_canceled", "insufficient_margin");
    let history = ids_and_statuses(&get(&pg, trader, "history").await);
    assert_eq!(
        history,
        vec![
            row(cancelled, "canceled", Some(user_canceled)),
            row(taker, "filled", None),
            row(rejected, "rejected", Some(rejected_reason)),
        ]
    );
    let open_rows = ids_and_statuses(&get(&pg, trader, "open").await);
    assert_eq!(open_rows, vec![row(open, "open", None)]);
    assert_eq!(
        ids_and_statuses(&get(&pg, trader, "canceled").await),
        vec![row(cancelled, "canceled", Some(user_canceled))],
        "a status name"
    );
    assert_eq!(
        ids_and_statuses(&get(&pg, trader, "").await).len(),
        4,
        "no filter: every order"
    );

    // The filled taker's order row is there, so its fill is the trader's.
    let (_, trader_fills) = fills(&pg, trader, None, None).await;
    let trader_fills = trader_fills["items"].as_array().unwrap();
    assert_eq!(trader_fills.len(), 1);
    assert_eq!(trader_fills[0]["side"], "buy");
    assert_eq!(trader_fills[0]["liquidity"], "taker");
    let (_, maker_fills) = fills(&pg, maker, None, None).await;
    assert_eq!(maker_fills["items"][0]["side"], "sell");
    assert_eq!(maker_fills["items"][0]["liquidity"], "maker");

    cleanup(&pg, &[trader, maker]).await;
}

/// Fills newest first, in the customer shape, with the order's client id.
#[tokio::test]
async fn fills_newest_first_with_decimal_strings() {
    let Some(pg) = try_pg().await else {
        println!("skip: no PostgreSQL");
        return;
    };
    let trader = user(&pg, "fills").await;
    let base = 973_000_000_000 + trader * 10;
    let order = base;
    write(&pg, &[upsert(order, trader, 1, 4, 0, 1_000_000)]).await;
    sqlx::query("UPDATE orders SET client_order_id = 'coid-1' WHERE id = $1")
        .bind(order)
        .execute(&pg)
        .await
        .unwrap();
    fill(
        &pg,
        "BTC_USDT",
        base + 1,
        2,
        order,
        trader,
        1,
        1_700_000_000_000,
    )
    .await;
    fill(
        &pg,
        "BTC_USDT",
        base + 2,
        2,
        order,
        trader,
        1,
        1_700_000_002_000,
    )
    .await;
    fill(
        &pg,
        "BTC_USDT",
        base + 3,
        2,
        order,
        trader,
        1,
        1_700_000_001_000,
    )
    .await;

    let (status, body) = fills(&pg, trader, None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().unwrap();
    let ids: Vec<&str> = items
        .iter()
        .map(|i| i["trade_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [base + 2, base + 3, base + 1].map(|t| t.to_string()),
        "newest first"
    );
    assert_eq!(
        items[0],
        json!({
            "trade_id": (base + 2).to_string(),
            "symbol": "BTC_USDT",
            "order_id": order.to_string(),
            "client_order_id": "coid-1",
            "side": "buy",
            "liquidity": "taker",
            "price": "50000",
            "quantity": "0.01",
            "fee": "-0.000025",
            "margin_mode": null, "fee_asset": "USDT",
            "realized_pnl": "1.5",
            "time": 1_700_000_002_000i64,
        })
    );
    for key in [
        "items",
        "page",
        "page_size",
        "total",
        "total_capped",
        "total_pages",
        "source",
        "lag_note",
    ] {
        assert!(body.get(key).is_some(), "the page envelope keeps {key}");
    }
    assert_eq!(body["total"], 3);

    cleanup(&pg, &[trader]).await;
}

/// A trade between two orders of one user lists both fills.
#[tokio::test]
async fn self_trade_returns_both_fills() {
    let Some(pg) = try_pg().await else {
        println!("skip: no PostgreSQL");
        return;
    };
    let trader = user(&pg, "self").await;
    let base = 974_000_000_000 + trader * 10;
    let (buy, sell, trade) = (base, base + 1, base + 2);
    write(
        &pg,
        &[
            upsert(buy, trader, 1, 4, 0, 1_000_000),
            upsert(sell, trader, 2, 4, 0, 1_000_000),
        ],
    )
    .await;
    fill(
        &pg,
        "BTC_USDT",
        trade,
        1,
        sell,
        trader,
        2,
        1_700_000_000_000,
    )
    .await;
    fill(&pg, "BTC_USDT", trade, 2, buy, trader, 1, 1_700_000_000_000).await;

    let (_, body) = fills(&pg, trader, None, None).await;
    let mut got: Vec<(String, String, String)> = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            (
                i["trade_id"].as_str().unwrap().to_string(),
                i["liquidity"].as_str().unwrap().to_string(),
                i["side"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    got.sort();
    let trade = trade.to_string();
    assert_eq!(
        got,
        [
            (trade.clone(), "maker".into(), "sell".into()),
            (trade, "taker".into(), "buy".into())
        ]
    );

    cleanup(&pg, &[trader]).await;
}

#[tokio::test]
async fn fills_filter_by_symbol_and_order_id() {
    let Some(pg) = try_pg().await else {
        println!("skip: no PostgreSQL");
        return;
    };
    let (trader, other) = (user(&pg, "filter").await, user(&pg, "filter_other").await);
    let base = 975_000_000_000 + trader * 10;
    let (a, b) = (base, base + 1);
    fill(
        &pg,
        "BTC_USDT",
        base + 2,
        2,
        a,
        trader,
        1,
        1_700_000_000_000,
    )
    .await;
    fill(
        &pg,
        "ETH_USDT",
        base + 3,
        2,
        b,
        trader,
        1,
        1_700_000_001_000,
    )
    .await;
    fill(&pg, "BTC_USDT", base + 4, 2, b, other, 1, 1_700_000_002_000).await;

    let trade_ids = |body: &Value| -> Vec<String> {
        body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["trade_id"].as_str().unwrap().to_string())
            .collect()
    };
    let (_, all) = fills(&pg, trader, None, None).await;
    assert_eq!(
        trade_ids(&all),
        [base + 3, base + 2].map(|t| t.to_string()),
        "only the caller's"
    );
    let (_, by_symbol) = fills(&pg, trader, Some("BTC_USDT"), None).await;
    assert_eq!(trade_ids(&by_symbol), [(base + 2).to_string()]);
    let (_, by_order) = fills(&pg, trader, None, Some(&b.to_string())).await;
    assert_eq!(trade_ids(&by_order), [(base + 3).to_string()]);
    let (_, both) = fills(&pg, trader, Some("BTC_USDT"), Some(&b.to_string())).await;
    assert!(trade_ids(&both).is_empty());
    let (_, foreign) = fills(&pg, trader, None, Some(&(base + 99).to_string())).await;
    assert!(trade_ids(&foreign).is_empty());
    for bad in ["x", "0", "-1", ""] {
        let (status, body) = fills(&pg, trader, None, Some(bad)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad:?}: {body}");
        assert!(body["error"].is_string());
    }

    cleanup(&pg, &[trader, other]).await;
}

/// Both paths are served by the fills handler.
#[tokio::test]
async fn trades_route_serves_fills() {
    use tower_service::Service;
    let Some(pg) = try_pg().await else {
        println!("skip: no PostgreSQL");
        return;
    };
    let trader = user(&pg, "route").await;
    let base = 976_000_000_000 + trader * 10;
    fill(&pg, "BTC_USDT", base, 1, base, trader, 2, 1_700_000_000_000).await;

    let mut app = router(AppState {
        units: Default::default(),
        db: Arc::new(pg.clone()),
        revocations: None,
    });
    let mut get = async |uri: &str| {
        let mut request = axum::http::Request::builder()
            .uri(uri)
            .body(axum::body::Body::empty())
            .unwrap();
        *request.headers_mut() = bearer(trader);
        let response = app.call(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        body_of(response).await
    };
    let (fills_body, trades_body) = (get("/api/fills").await, get("/api/trades").await);
    assert_eq!(fills_body["items"], trades_body["items"]);
    assert_eq!(fills_body["items"][0]["trade_id"], base.to_string());
    assert_eq!(fills_body["items"][0]["liquidity"], "maker");

    cleanup(&pg, &[trader]).await;
}

/// The list reads the (user_id, created_at, ...) index, not the table; the
/// planner is steered off a sequential scan so a small test table cannot
/// hide a missing index.
#[tokio::test]
async fn user_fills_plan_uses_user_index() {
    use sqlx::Row;
    let Some(pg) = try_pg().await else {
        println!("skip: no PostgreSQL");
        return;
    };
    let mut tx = pg.begin().await.unwrap();
    sqlx::query("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    let plan = sqlx::query(&format!(
        "EXPLAIN (FORMAT JSON) {}",
        lightning_storage::pg::fills::LIST_SQL
    ))
    .bind(1_i64)
    .bind(None::<String>)
    .bind(None::<i64>)
    .bind(None::<i16>)
    .bind(None::<i64>)
    .bind(None::<i64>)
    .bind(20_i64)
    .bind(0_i64)
    .fetch_one(&mut *tx)
    .await
    .unwrap()
    .try_get::<Value, _>(0)
    .unwrap();
    // The tiers' partitions name the index after its columns.
    let plan = plan.to_string();
    assert!(plan.contains("_user_id_created_at_instrument_id_trade_id_idx"), "{plan}");
    assert!(!plan.contains("Seq Scan"), "{plan}");
}

/// A query string serde refuses (a repeated key) is a JSON 400 on every
/// list, not axum's plain-text one. Needs no database.
#[tokio::test]
async fn refused_query_string_is_a_json_400() {
    let lazy = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://unused@127.0.0.1:1/unused")
        .unwrap();
    let state = AppState {
        units: Default::default(),
        db: Arc::new(lazy),
        revocations: None,
    };
    let uri: axum::http::Uri = "/x?symbol=A&symbol=B".parse().unwrap();
    let fills = handle_fills(State(state.clone()), bearer(1), Query::try_from_uri(&uri)).await;
    let orders = handle_orders(State(state.clone()), bearer(1), Query::try_from_uri(&uri)).await;
    let (funding, positions, transfers) = (
        handle_funding_account(
            State(state.clone()),
            bearer(1),
            Query::try_from_uri(&"/x?page=1&page=2".parse().unwrap()),
        )
        .await,
        handle_positions(
            State(state.clone()),
            bearer(1),
            Query::try_from_uri(&"/x?page=1&page=2".parse().unwrap()),
        )
        .await,
        handle_transfers(
            State(state),
            bearer(1),
            Query::try_from_uri(&"/x?page=1&page=2".parse().unwrap()),
        )
        .await,
    );
    for response in [fills, orders, funding, positions, transfers] {
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(body_of(response).await["error"].is_string());
    }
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
    let ok = |p: PageParams| {
        Paging::parse(&p)
            .ok()
            .map(|p| (p.page, p.page_size, p.offset()))
    };
    assert_eq!(ok(params(None, None, None)), Some((1, 20, 0)));
    assert_eq!(
        ok(params(Some("3"), Some("200"), None)),
        Some((3, 200, 400))
    );
    assert_eq!(
        ok(params(None, None, Some("7"))),
        Some((1, 7, 0)),
        "limit is an alias"
    );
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
    let p = Paging {
        page: 2,
        page_size: 20,
    };
    let body = page_body(vec![], p, 41);
    assert_eq!(body["total_pages"], 3);
    assert_eq!(body["source"], "postgres");
    assert_eq!(page_body(vec![], p, 0)["total_pages"], 0);
    assert_eq!(page_body(vec![], p, 41)["total_capped"], false);
    // The count reads at most COUNT_CAP + 1 rows; one more than the cap
    // means "more than the cap".
    let capped = page_body(
        vec![],
        Paging {
            page: 1,
            page_size: 200,
        },
        COUNT_CAP + 1,
    );
    assert_eq!(capped["total"], COUNT_CAP);
    assert_eq!(capped["total_capped"], true);
    assert_eq!(capped["total_pages"], 50);
    let exact = page_body(
        vec![],
        Paging {
            page: 1,
            page_size: 200,
        },
        COUNT_CAP,
    );
    assert_eq!(exact["total_capped"], false);
}

#[test]
fn pages_past_the_cap_read_nothing() {
    assert_eq!(
        Paging {
            page: 50,
            page_size: 200
        }
        .read_limit(),
        200
    );
    assert_eq!(
        Paging {
            page: 51,
            page_size: 200
        }
        .read_limit(),
        0
    );
    assert_eq!(
        Paging {
            page: 500,
            page_size: 20
        }
        .read_limit(),
        20
    );
    assert_eq!(
        Paging {
            page: 501,
            page_size: 20
        }
        .read_limit(),
        0
    );
    // A page that straddles the cap stops at row 10000.
    assert_eq!(
        Paging {
            page: 334,
            page_size: 30
        }
        .read_limit(),
        10
    );
    assert_eq!(
        Paging {
            page: 335,
            page_size: 30
        }
        .read_limit(),
        0
    );
}

async fn body_of(response: Response) -> Value {
    serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap()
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
    let timeout: String = sqlx::query_scalar("SHOW statement_timeout")
        .fetch_one(&pg)
        .await
        .unwrap();
    assert_eq!(timeout, "50ms");

    let slow = sqlx::query("SELECT pg_sleep(1)")
        .execute(&pg)
        .await
        .unwrap_err();
    let response = db_error(slow);
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = body_of(response).await;
    assert_eq!(body, json!({"error": "query timed out"}));

    let broken = sqlx::query("SELECT no_such_column FROM orders")
        .execute(&pg)
        .await
        .unwrap_err();
    let response = db_error(broken);
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body_of(response).await, json!({"error": "internal error"}));
}

#[test]
fn unknown_symbol_warns_once_a_minute() {
    let t0 = std::time::Instant::now();
    assert!(should_warn("TEST_WARN_X", t0));
    assert!(!should_warn(
        "TEST_WARN_X",
        t0 + std::time::Duration::from_secs(59)
    ));
    assert!(should_warn("TEST_WARN_Y", t0), "per symbol");
    assert!(should_warn(
        "TEST_WARN_X",
        t0 + std::time::Duration::from_secs(60)
    ));
}

/// A pool with no free connection gives up after the acquire timeout,
/// and that is a 503; so is an unreachable database (I/O error).
#[tokio::test]
async fn pool_exhaustion_and_io_errors_are_503() {
    let url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
    // The acquire timeout also bounds the first connect: at 100 ms a loaded
    // machine (parallel test run) reported "no PostgreSQL". 1 s still makes
    // the starved acquire below fail well inside its 2 s bound.
    let Ok(pg) = pool_options(2000, 1000)
        .max_connections(1)
        .connect(&url)
        .await
    else {
        println!("skip: no PostgreSQL");
        return;
    };
    let read_only: String = sqlx::query_scalar("SHOW default_transaction_read_only")
        .fetch_one(&pg)
        .await
        .unwrap();
    assert_eq!(read_only, "on");
    let write = sqlx::query("CREATE TEMP TABLE query_pool_probe (x int)")
        .execute(&pg)
        .await;
    assert!(write.is_err(), "the pool is read-only");

    let held = pg.acquire().await.unwrap();
    let started = std::time::Instant::now();
    let starved = pg.acquire().await.unwrap_err();
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    assert!(matches!(starved, sqlx::Error::PoolTimedOut), "{starved:?}");
    let response = db_error(starved);
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body_of(response).await,
        json!({"error": "database unavailable"})
    );
    drop(held);

    let io = sqlx::Error::Io(std::io::Error::new(
        std::io::ErrorKind::ConnectionReset,
        "reset",
    ));
    assert_eq!(db_error(io).status(), StatusCode::SERVICE_UNAVAILABLE);
}

/// The customer shape: names, decimal strings, string ids, no user id.
#[tokio::test]
async fn orders_json_uses_names_and_decimal_strings() {
    let Some(pg) = try_pg().await else {
        println!("skip: no PostgreSQL");
        return;
    };
    let trader = user(&pg, "json").await;
    let id = 971_000_000_000 + trader * 10;
    let mut p = payload(id, trader, 2, 3, 0, 250_000);
    p.price_atoms = 6_500_000_000_000;
    p.quantity_atoms = 1_000_000;
    write(&pg, &[PersistFrame::order_upsert_v2(p)]).await;

    let (status, body) = orders(&pg, trader, None, None).await;
    assert_eq!(status, StatusCode::OK);
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    let o = &items[0];
    assert_eq!(o["order_id"], id.to_string());
    assert_eq!(o["price"], "65000");
    assert_eq!(o["quantity"], "0.01");
    assert_eq!(o["filled_quantity"], "0.0025");
    assert_eq!(o["status"], "partially_filled");
    assert_eq!(o["side"], "sell");
    assert_eq!(o["type"], "limit");
    assert_eq!(o["time_in_force"], "gtc");
    assert_eq!(o["source"], "api_rest");
    assert_eq!(o["reduce_only"], false);
    assert_eq!(o["created_at"], 1_700_000_000_000i64);
    assert!(o.get("user_id").is_none(), "no user_id: {o}");
    assert!(o.get("freeze_price").is_none());
    for key in [
        "id",
        "price_atoms",
        "quantity_atoms",
        "filled_atoms",
        "order_type",
        "flags",
    ] {
        assert!(o.get(key).is_none(), "no {key}: {o}");
    }
    for key in [
        "items",
        "page",
        "page_size",
        "total",
        "total_capped",
        "total_pages",
        "source",
        "lag_note",
    ] {
        assert!(body.get(key).is_some(), "the page envelope keeps {key}");
    }

    cleanup(&pg, &[trader]).await;
}

/// `open` / `history` aliases and exact status names select by status.
#[tokio::test]
async fn orders_status_filter_aliases_and_names() {
    let Some(pg) = try_pg().await else {
        println!("skip: no PostgreSQL");
        return;
    };
    let trader = user(&pg, "status").await;
    let base = 972_000_000_000 + trader * 10;
    let (pending, open, partial, filled, canceled) = (base, base + 1, base + 2, base + 3, base + 4);
    write(
        &pg,
        &[
            upsert(pending, trader, 1, 1, 0, 0),
            upsert(open, trader, 1, 2, 0, 0),
            upsert(partial, trader, 1, 3, 0, 500_000),
            upsert(filled, trader, 1, 4, 0, 1_000_000),
            upsert(canceled, trader, 1, 2, 0, 0),
            PersistFrame::order_fill_v2(OrderFillV2Payload {
                id: canceled,
                filled_atoms: 0,
                status: 5,
                reason: 1,
                _pad: [0; 6],
            }),
        ],
    )
    .await;
    let ids = |body: &Value| {
        ids_and_statuses(body)
            .into_iter()
            .map(|r| r.0)
            .collect::<Vec<i64>>()
    };
    assert_eq!(
        ids(&get(&pg, trader, "open").await),
        vec![pending, open, partial]
    );
    assert_eq!(
        ids(&get(&pg, trader, "history").await),
        vec![filled, canceled]
    );
    assert_eq!(
        ids(&get(&pg, trader, "partially_filled").await),
        vec![partial]
    );
    assert_eq!(ids(&get(&pg, trader, "pending").await), vec![pending]);
    assert_eq!(ids(&get(&pg, trader, "filled").await), vec![filled]);
    assert!(ids(&get(&pg, trader, "untriggered").await).is_empty());
    assert_eq!(ids(&get(&pg, trader, "").await).len(), 5);

    cleanup(&pg, &[trader]).await;
}

/// A status that is neither an alias nor a status name is refused, and so
/// is a malformed order id, before any database read (the pool here
/// points nowhere).
#[tokio::test]
async fn orders_unknown_status_is_400() {
    let pg = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://unused@127.0.0.1:1/unused")
        .unwrap();
    for bad in ["CANCELED", "cancelled", "3", "all", ""] {
        let (status, body) = orders(&pg, 1, Some(bad), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "status={bad:?}");
        assert!(body["error"].is_string(), "{body}");
    }
    for bad in ["abc", "0", "-5", "", "1.5"] {
        let (status, body) = orders(&pg, 1, None, Some(bad)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "order_id={bad:?}");
        assert!(body["error"].is_string(), "{body}");
    }
}

/// `order_id=` selects one of the caller's orders; another user's order
/// and a missing id give an empty page; a malformed id is a 400.
#[tokio::test]
async fn orders_order_id_selects_one_and_hides_others() {
    let Some(pg) = try_pg().await else {
        println!("skip: no PostgreSQL");
        return;
    };
    let (a, b) = (user(&pg, "ida").await, user(&pg, "idb").await);
    let base = 973_000_000_000 + a * 10;
    let (mine, also_mine, theirs) = (base, base + 1, base + 2);
    let labelled = |id, user, status, filled| {
        let mut row = payload(id, user, 1, status, 0, filled);
        row.client_order_id = pack_str("all");
        row.client_order_id_len = 3;
        PersistFrame::order_upsert_v2(row)
    };
    write(
        &pg,
        &[
            labelled(mine, a, 2, 0),
            labelled(also_mine, a, 4, 1_000_000),
            labelled(theirs, b, 2, 0),
            upsert(base + 3, a, 1, 2, 0, 0),
        ],
    )
    .await;

    for (page, expected) in [(1, also_mine), (2, mine)] {
        let state = State(AppState {
            units: Default::default(),
            db: Arc::new(pg.clone()),
            revocations: None,
        });
        let query = OrderQuery {
            client_order_id: Some("all".into()),
            start_ms: None,
            end_ms: None,
            symbol: None,
            status: None,
            order_id: None,
            paging: PageParams {
                page: Some(page.to_string()),
                page_size: Some("1".into()),
                limit: None,
            },
        };
        let body = body_of(handle_orders(state, bearer(a), Ok(Query(query))).await).await;
        assert_eq!(body["total"], 2);
        assert_eq!(body["items"][0]["order_id"], expected.to_string());
    }

    let (status, body) = orders(&pg, a, None, Some(&mine.to_string())).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        ids_and_statuses(&body),
        vec![(mine, "open".to_string(), None)]
    );
    assert_eq!(body["total"], 1);

    let (status, body) = orders(&pg, a, None, Some(&theirs.to_string())).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body["items"].as_array().unwrap().is_empty(),
        "another user's order is hidden"
    );
    assert_eq!(body["total"], 0);
    let (_, body) = orders(&pg, b, None, Some(&theirs.to_string())).await;
    assert_eq!(
        body["items"].as_array().unwrap().len(),
        1,
        "its owner sees it"
    );

    let (_, body) = orders(&pg, a, Some("history"), Some(&mine.to_string())).await;
    assert!(
        body["items"].as_array().unwrap().is_empty(),
        "filters combine"
    );
    let (_, body) = orders(&pg, a, Some("history"), Some(&also_mine.to_string())).await;
    assert_eq!(body["items"][0]["order_id"], also_mine.to_string());

    for bad in ["abc", "0", "-5", "", "1.5"] {
        let (status, _) = orders(&pg, a, None, Some(bad)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "order_id={bad:?}");
    }

    cleanup(&pg, &[a, b]).await;
}

#[tokio::test]
async fn funding_payments_require_auth_and_filter_by_owner_and_symbol() {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        return;
    };
    // Session-local fixtures disappear even if the assertions panic.
    let pg = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .unwrap();
    db::run_migrations(&pg).await.unwrap();
    sqlx::raw_sql(
        "CREATE TEMP TABLE users (LIKE public.users INCLUDING DEFAULTS);
         INSERT INTO users(id,email,password_hash) VALUES (11, 'test@example.invalid', 'x'),
             (12, 'old@example.invalid', 'x');
         CREATE TEMP TABLE funding_history (LIKE public.funding_history);
         CREATE TEMP TABLE funding_payments (LIKE public.funding_payments);
         INSERT INTO funding_history
           (id,instrument_id,settled_at,rate_e9,mark_price_ticks,long_paid_atoms,short_received_atoms,fund_residue_atoms)
         VALUES (1,instrument_id_of('BTC_USDT'),to_timestamp(123),100000,123,7,7,0);
         INSERT INTO funding_payments (user_id,instrument_id,settled_at,side,qty_lots,amount_atoms,margin_mode)
         VALUES (11,instrument_id_of('BTC_USDT'),to_timestamp(123),'long',2,-7,1),
                (11,instrument_id_of('BTC_USDT'),to_timestamp(123),'short',2,7,2),
                (12,instrument_id_of('BTC_USDT'),to_timestamp(123),'short',2,7,0)",
    )
    .execute(&pg)
    .await
    .unwrap();
    let state = AppState { units: Default::default(), db: Arc::new(pg.clone()), revocations: None };
    let get = async |headers: HeaderMap, path: &str| {
        activity::payments(
            State(state.clone()), headers, Query::try_from_uri(&path.parse().unwrap()),
        ).await
    };
    let denied = get(HeaderMap::new(), "/api/funding-payments").await;
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    let page = body_of(get(bearer(11), "/api/funding-payments?page_size=1").await).await;
    assert_eq!(page["total"], 2);
    assert_eq!(page["items"][0]["margin_mode"], "cross");
    let both = body_of(get(bearer(11), "/api/funding-payments").await).await;
    assert_eq!(both["items"][1]["margin_mode"], "isolated");
    let response = get(bearer(12), "/api/funding-payments").await;
    assert_eq!(response.status(), StatusCode::OK);
    let old = body_of(response).await;
    assert_eq!(old["total"], 1);
    assert_eq!(old["items"][0].get("margin_mode"), Some(&serde_json::Value::Null));
    assert_eq!(page["items"][0]["amount_atoms"], "-7");
    assert_eq!(page["items"][0]["side"], "long");
    let empty = body_of(get(bearer(11), "/api/funding-payments?symbol=ETH_USDT").await).await;
    assert_eq!(empty["total"], 0);
    pg.close().await;
}

#[tokio::test]
async fn dual_margin_position_pages_keep_same_direction_legs_separate() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let uid = user(&pg, "dual-margin").await;
    sqlx::query("INSERT INTO positions(user_id,instrument_id,margin_mode,side,qty_lots,entry_price_ticks,leverage,used_margin_atoms,cost_atoms)
                 VALUES ($1,instrument_id_of('BTC_USDT'),2,'long',2,100,10,20,200),
                        ($1,instrument_id_of('BTC_USDT'),1,'long',1,100,10,10,100)")
        .bind(uid).execute(&pg).await.unwrap();
    let state = AppState { units: Default::default(), db: Arc::new(pg.clone()), revocations: None };
    for (page, mode) in [(1, "cross"), (2, "isolated")] {
        let uri = format!("/x?page={page}&page_size=1").parse().unwrap();
        let response = handle_positions(State(state.clone()), bearer(uid), Query::try_from_uri(&uri)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_of(response).await;
        assert_eq!(body["items"][0]["margin_mode"], mode);
        assert_eq!(body["items"][0]["qty_lots"], page);
    }
    sqlx::query("DELETE FROM positions WHERE user_id=$1").bind(uid).execute(&pg).await.unwrap();
    cleanup(&pg, &[uid]).await;
}
