use super::*;
use lightning_domain::user::models::DbOrder;

#[derive(Deserialize)]
pub(super) struct OrderQuery {
    pub(super) symbol: Option<String>,
    pub(super) status: Option<String>,
    #[serde(flatten)]
    pub(super) paging: PageParams,
}

/// GET /api/orders — newest first (created_at, then id). `status=open`
/// (PENDING, TRADING) and `status=history` (COMPLETED, CANCELED, REJECTED)
/// are written as literals so the open filter matches the partial index
/// `idx_orders_open`; any other value is an exact status.
pub(super) async fn handle_orders(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<OrderQuery>,
) -> Response {
    let user_id = match auth_user(&s, &headers).await {
        Ok(id) => id,
        Err(e) => return e,
    };
    let paging = match Paging::parse(&q.paging) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let (alias_clause, exact) = match q.status.as_deref() {
        Some("open") => (" AND status IN ('PENDING', 'TRADING')", None),
        Some("history") => (" AND status IN ('COMPLETED', 'CANCELED', 'REJECTED')", None),
        other => ("", other),
    };
    let filter = format!(
        "WHERE user_id = $1 AND ($2::text IS NULL OR symbol = $2)
           AND ($3::text IS NULL OR status = $3){alias_clause}"
    );
    let count_sql = format!("SELECT COUNT(*) FROM orders {filter}");
    let page_sql =
        format!("SELECT * FROM orders {filter} ORDER BY created_at DESC, id DESC LIMIT $4 OFFSET $5");

    let total = sqlx::query_scalar::<_, i64>(&count_sql)
        .bind(user_id)
        .bind(&q.symbol)
        .bind(exact)
        .fetch_one(s.db.as_ref())
        .await;
    let rows = sqlx::query_as::<_, DbOrder>(&page_sql)
        .bind(user_id)
        .bind(&q.symbol)
        .bind(exact)
        .bind(paging.page_size)
        .bind(paging.offset())
        .fetch_all(s.db.as_ref())
        .await;

    match (total, rows) {
        (Ok(total), Ok(rows)) => {
            let items = rows.iter().map(|o| json!(o)).collect();
            (StatusCode::OK, Json(page_body(items, paging, total))).into_response()
        }
        (Err(e), _) | (_, Err(e)) => db_error(e),
    }
}

pub(super) async fn handle_order(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(order_id): Path<i64>,
) -> Response {
    let user_id = match auth_user(&s, &headers).await {
        Ok(id) => id,
        Err(e) => return e,
    };

    let row = sqlx::query_as::<_, DbOrder>("SELECT * FROM orders WHERE id = $1 AND user_id = $2")
        .bind(order_id)
        .bind(user_id)
        .fetch_optional(s.db.as_ref())
        .await;

    match row {
        Ok(Some(order)) => (StatusCode::OK, Json(detail_body(json!(order)))).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "Order not found"),
        Err(e) => db_error(e),
    }
}

#[derive(Deserialize)]
pub(super) struct TradeQuery {
    pub(super) symbol: Option<String>,
    #[serde(flatten)]
    pub(super) paging: PageParams,
}

/// The caller's trades, one row per trade. DISTINCT ON (t.id) collapses
/// self-trades (same user on both sides) to a single row; ORDER BY t.id,
/// o.id picks deterministically.
const USER_TRADES: &str = "SELECT DISTINCT ON (t.id)
         t.id, t.symbol, t.price, t.quantity, t.created_at,
         CASE WHEN o.id = t.buy_order_id THEN 'buy' ELSE 'sell' END AS side
     FROM trades t
     JOIN orders o ON o.id = t.buy_order_id OR o.id = t.sell_order_id
     WHERE o.user_id = $1
       AND ($2::text IS NULL OR t.symbol = $2)
     ORDER BY t.id, o.id";

/// GET /api/trades — newest first (created_at, then id).
pub(super) async fn handle_trades(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TradeQuery>,
) -> Response {
    let user_id = match auth_user(&s, &headers).await {
        Ok(id) => id,
        Err(e) => return e,
    };
    let paging = match Paging::parse(&q.paging) {
        Ok(p) => p,
        Err(e) => return e,
    };

    let total = sqlx::query_scalar::<_, i64>(&format!("SELECT COUNT(*) FROM ({USER_TRADES}) sub"))
        .bind(user_id)
        .bind(&q.symbol)
        .fetch_one(s.db.as_ref())
        .await;
    let trades = sqlx::query(&format!(
        "SELECT * FROM ({USER_TRADES}) sub ORDER BY created_at DESC, id DESC LIMIT $3 OFFSET $4"
    ))
    .bind(user_id)
    .bind(&q.symbol)
    .bind(paging.page_size)
    .bind(paging.offset())
    .fetch_all(s.db.as_ref())
    .await;

    match (total, trades) {
        (Ok(total), Ok(rows)) => {
            use sqlx::Row;
            let items = rows
                .iter()
                .map(|r| {
                    let price = r.get::<f64, _>("price");
                    let quantity = r.get::<f64, _>("quantity");
                    json!({
                        "id": r.get::<i64, _>("id"),
                        "symbol": r.get::<String, _>("symbol"),
                        "price": price,
                        "quantity": quantity,
                        "value": price * quantity,
                        "created_at": r.get::<chrono::DateTime<chrono::Utc>, _>("created_at"),
                        "side": r.get::<String, _>("side"),
                    })
                })
                .collect();
            (StatusCode::OK, Json(page_body(items, paging, total))).into_response()
        }
        (Err(e), _) | (_, Err(e)) => db_error(e),
    }
}
