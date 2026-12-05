use super::*;
use lightning_domain::user::models::DbOrder;

#[derive(Deserialize)]
pub(super) struct OrderQuery {
    pub(super) symbol: Option<String>,
    pub(super) status: Option<String>,
    /// One order by id; another user's id gives an empty page, like an
    /// id that does not exist.
    pub(super) order_id: Option<String>,
    #[serde(flatten)]
    pub(super) paging: PageParams,
}

/// GET /api/orders — newest first (created_at, then id), each item in the
/// customer shape of `order_json`. `status=` is `open` (codes 1, 2, 3),
/// `history` (4, 5, 6) or one status name; anything else is a 400. The
/// codes are written as literals so the open filter matches the partial
/// index `idx_orders_live`. `order_id=` selects one order (0 or 1 items).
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
    let order_id = match q.order_id.as_deref().map(str::parse::<i64>) {
        None => None,
        Some(Ok(id)) if id > 0 => Some(id),
        Some(_) => return bad_request("order_id must be a positive integer"),
    };
    let status_clause = match q.status.as_deref() {
        None => String::new(),
        Some(name) => match lightning_storage::api_json::parse_status_filter(name) {
            Some(codes) => {
                let list: Vec<String> = codes.iter().map(i16::to_string).collect();
                format!(" AND status IN ({})", list.join(", "))
            }
            None => return bad_request("status must be open, history or an order status name"),
        },
    };
    let filter = format!(
        "WHERE user_id = $1 AND ($2::text IS NULL OR symbol = $2)
           AND ($3::bigint IS NULL OR id = $3){status_clause}"
    );
    let count_sql = capped_count_sql(&format!("SELECT 1 FROM orders {filter}"));
    let page_sql =
        format!("SELECT * FROM orders {filter} ORDER BY created_at DESC, id DESC LIMIT $4 OFFSET $5");

    let read = async {
        let mut tx = snapshot(&s.db).await?;
        let counted = sqlx::query_scalar::<_, i64>(&count_sql)
            .bind(user_id)
            .bind(&q.symbol)
            .bind(order_id)
            .fetch_one(&mut *tx)
            .await?;
        let rows = sqlx::query_as::<_, DbOrder>(&page_sql)
            .bind(user_id)
            .bind(&q.symbol)
            .bind(order_id)
            .bind(paging.read_limit())
            .bind(paging.offset())
            .fetch_all(&mut *tx)
            .await?;
        Ok::<_, sqlx::Error>((counted, rows))
    };
    match read.await {
        Ok((counted, rows)) => {
            let items = rows.iter().map(lightning_storage::api_json::order_json).collect();
            (StatusCode::OK, Json(page_body(items, paging, counted))).into_response()
        }
        Err(e) => db_error(e),
    }
}

#[derive(Deserialize)]
pub(super) struct TradeQuery {
    pub(super) symbol: Option<String>,
    #[serde(flatten)]
    pub(super) paging: PageParams,
}

/// The caller's trades, one row per trade. DISTINCT ON (t.symbol,
/// t.trade_id) collapses self-trades (same user on both sides) to a single
/// row; ORDER BY ..., o.id picks deterministically. `id` is the trade id.
const USER_TRADES: &str = "SELECT DISTINCT ON (t.symbol, t.trade_id)
         t.trade_id AS id, t.symbol, t.price, t.quantity, t.created_at,
         CASE WHEN o.id = t.buy_order_id THEN 'buy' ELSE 'sell' END AS side
     FROM trades t
     JOIN orders o ON o.id = t.buy_order_id OR o.id = t.sell_order_id
     WHERE o.user_id = $1
       AND ($2::text IS NULL OR t.symbol = $2)
     ORDER BY t.symbol, t.trade_id, o.id";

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

    let read = async {
        let mut tx = snapshot(&s.db).await?;
        let counted = sqlx::query_scalar::<_, i64>(&capped_count_sql(&format!(
            "SELECT 1 FROM ({USER_TRADES}) sub"
        )))
        .bind(user_id)
        .bind(&q.symbol)
        .fetch_one(&mut *tx)
        .await?;
        let rows = sqlx::query(&format!(
            "SELECT * FROM ({USER_TRADES}) sub ORDER BY created_at DESC, id DESC LIMIT $3 OFFSET $4"
        ))
        .bind(user_id)
        .bind(&q.symbol)
        .bind(paging.read_limit())
        .bind(paging.offset())
        .fetch_all(&mut *tx)
        .await?;
        Ok::<_, sqlx::Error>((counted, rows))
    };

    match read.await {
        Ok((counted, rows)) => {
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
            (StatusCode::OK, Json(page_body(items, paging, counted))).into_response()
        }
        Err(e) => db_error(e),
    }
}
