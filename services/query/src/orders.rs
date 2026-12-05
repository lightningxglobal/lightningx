use super::*;
use lightning_domain::user::models::DbOrder;

#[derive(Deserialize)]
pub(super) struct OrderQuery {
    pub(super) symbol: Option<String>,
    pub(super) status: Option<String>,
    /// One order by id; another user's id gives an empty page, like an
    /// id that does not exist.
    pub(super) id: Option<String>,
    #[serde(flatten)]
    pub(super) paging: PageParams,
}

/// GET /api/orders — newest first (created_at, then id). `status=open`
/// (codes 1, 2, 3) and `status=history` (4, 5, 6) are written as literals
/// so the open filter matches the partial index `idx_orders_live`; any
/// other value is an exact status name. `id=` selects
/// one order (0 or 1 items).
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
    let id = match q.id.as_deref().map(str::parse::<i64>) {
        None => None,
        Some(Ok(id)) => Some(id),
        Some(Err(_)) => return bad_request("id must be an integer"),
    };
    // `open` / `history` are the live / terminal statuses; any other value
    // is one status name, and a name the model does not know matches no
    // row (code 0 is never stored).
    let (alias_clause, exact) = match q.status.as_deref() {
        Some("open") => (" AND status IN (1, 2, 3)", None),
        Some("history") => (" AND status IN (4, 5, 6)", None),
        Some(name) => ("", Some(lightning_model::OrderStatus::from_name(name).map_or(0, |st| i16::from(st.code())))),
        None => ("", None),
    };
    let filter = format!(
        "WHERE user_id = $1 AND ($2::text IS NULL OR symbol = $2)
           AND ($3::smallint IS NULL OR status = $3)
           AND ($4::bigint IS NULL OR id = $4){alias_clause}"
    );
    let count_sql = capped_count_sql(&format!("SELECT 1 FROM orders {filter}"));
    let page_sql =
        format!("SELECT * FROM orders {filter} ORDER BY created_at DESC, id DESC LIMIT $5 OFFSET $6");

    let read = async {
        let mut tx = snapshot(&s.db).await?;
        let counted = sqlx::query_scalar::<_, i64>(&count_sql)
            .bind(user_id)
            .bind(&q.symbol)
            .bind(exact)
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        let rows = sqlx::query_as::<_, DbOrder>(&page_sql)
            .bind(user_id)
            .bind(&q.symbol)
            .bind(exact)
            .bind(id)
            .bind(paging.read_limit())
            .bind(paging.offset())
            .fetch_all(&mut *tx)
            .await?;
        Ok::<_, sqlx::Error>((counted, rows))
    };
    match read.await {
        Ok((counted, rows)) => {
            let items = rows.iter().map(|o| json!(o)).collect();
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
