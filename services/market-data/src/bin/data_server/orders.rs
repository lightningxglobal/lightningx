use super::*;

#[derive(Deserialize)]
pub(super) struct OrderQuery {
    pub(super) symbol: Option<String>,
    pub(super) status: Option<String>,
    pub(super) limit: Option<i64>,
}

pub(super) async fn handle_orders(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<OrderQuery>,
) -> impl IntoResponse {
    let user_id = match auth_user(&headers, &s.jwt_secret) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    let limit = q.limit.unwrap_or(50).min(500);

    // Translate frontend virtual status aliases to DB status values.
    let status_filter: Option<Vec<&str>> = match q.status.as_deref() {
        Some("open") => Some(vec!["PENDING", "TRADING"]),
        Some("history") => Some(vec!["COMPLETED", "CANCELED", "REJECTED"]),
        Some(s) => Some(vec![s]),
        None => None,
    };

    use lightning_domain::user::models::DbOrder;
    let orders = match status_filter {
        Some(statuses) => {
            sqlx::query_as::<_, DbOrder>(
                "SELECT * FROM orders
             WHERE user_id = $1
               AND ($2::text IS NULL OR symbol = $2)
               AND status = ANY($3)
             ORDER BY created_at DESC LIMIT $4",
            )
            .bind(user_id)
            .bind(&q.symbol)
            .bind(&statuses)
            .bind(limit)
            .fetch_all(s.db.as_ref())
            .await
        }
        None => {
            sqlx::query_as::<_, DbOrder>(
                "SELECT * FROM orders
             WHERE user_id = $1
               AND ($2::text IS NULL OR symbol = $2)
             ORDER BY created_at DESC LIMIT $3",
            )
            .bind(user_id)
            .bind(&q.symbol)
            .bind(limit)
            .fetch_all(s.db.as_ref())
            .await
        }
    };

    match orders {
        Ok(rows) => (StatusCode::OK, Json(json!(rows))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

pub(super) async fn handle_order(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(order_id): Path<i64>,
) -> impl IntoResponse {
    let user_id = match auth_user(&headers, &s.jwt_secret) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };

    use lightning_domain::user::models::DbOrder;
    let row = sqlx::query_as::<_, DbOrder>("SELECT * FROM orders WHERE id = $1 AND user_id = $2")
        .bind(order_id)
        .bind(user_id)
        .fetch_optional(s.db.as_ref())
        .await;

    match row {
        Ok(Some(order)) => (StatusCode::OK, Json(json!(order))).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Order not found"})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub(super) struct TradeQuery {
    pub(super) symbol: Option<String>,
    pub(super) limit: Option<i64>,
}

pub(super) async fn handle_trades(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TradeQuery>,
) -> impl IntoResponse {
    let user_id = match auth_user(&headers, &s.jwt_secret) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    let limit = q.limit.unwrap_or(50).min(500);

    // DISTINCT ON (t.id) collapses self-trades (same user on both sides) to a
    // single row; the inner ORDER BY t.id, o.id picks deterministically.
    let trades = sqlx::query(
        "SELECT * FROM (
             SELECT DISTINCT ON (t.id)
                 t.id, t.symbol, t.price, t.quantity, t.created_at,
                 CASE WHEN o.id = t.buy_order_id THEN 'buy' ELSE 'sell' END AS side
             FROM trades t
             JOIN orders o ON o.id = t.buy_order_id OR o.id = t.sell_order_id
             WHERE o.user_id = $1
               AND ($2::text IS NULL OR t.symbol = $2)
             ORDER BY t.id, o.id
         ) sub
         ORDER BY created_at DESC LIMIT $3",
    )
    .bind(user_id)
    .bind(&q.symbol)
    .bind(limit)
    .fetch_all(s.db.as_ref())
    .await;

    match trades {
        Ok(rows) => {
            use sqlx::Row;
            let out: Vec<Value> = rows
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
            (StatusCode::OK, Json(json!(out))).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}
