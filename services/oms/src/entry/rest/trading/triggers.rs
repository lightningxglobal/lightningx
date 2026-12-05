use super::*;

#[derive(serde::Deserialize)]
pub(crate) struct PlaceTriggerRequest {
    symbol: String,
    side: String,       // "buy" | "sell"
    order_type: String, // "limit" | "market"
    trigger_price: f64,
    price: Option<f64>, // required for limit
    quantity: f64,
    /// "rising" | "falling"; default = stop semantics for the side.
    trigger_when: Option<String>,
}

/// S5 — park a stop/take-profit trigger. It lives at the DESK (not the
/// engine book) until the manipulation-clamped mark crosses
/// trigger_price, then converts into a regular order through the same
/// margin checks as direct order entry.
pub(crate) async fn handle_place_trigger(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<PlaceTriggerRequest>,
) -> impl IntoResponse {
    let user_id = match auth_user(&headers) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = ensure_user_owned_by_this_desk(user_id, s.desk_id) {
        return e.into_response();
    }
    let side: u8 = match req.side.as_str() {
        "buy" => 0,
        "sell" => 1,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "side must be buy|sell"})),
            )
                .into_response();
        }
    };
    let is_market = match req.order_type.as_str() {
        "market" => true,
        "limit" => false,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "order_type must be limit|market"})),
            )
                .into_response();
        }
    };
    let Some(rules) = lightning_domain::symbol_rules::SymbolRules::try_for_symbol(&req.symbol) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "Unknown symbol"})),
        )
            .into_response();
    };
    let Ok(trigger_ticks) = rules.price_to_ticks(req.trigger_price) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "trigger_price off tick"})),
        )
            .into_response();
    };
    let price_ticks = match (is_market, req.price) {
        (true, _) => None,
        (false, Some(p)) => match rules.price_to_ticks(p) {
            Ok(t) => Some(t),
            Err(_) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": "price off tick"})),
                )
                    .into_response();
            }
        },
        (false, None) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "limit trigger requires price"})),
            )
                .into_response();
        }
    };
    let Ok(qty_lots) = rules.quantity_to_lots(req.quantity) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "quantity off step"})),
        )
            .into_response();
    };
    if qty_lots <= 0 || trigger_ticks <= 0 {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "must be positive"})),
        )
            .into_response();
    }
    let when = match req.trigger_when.as_deref() {
        None => crate::risk::trigger::TriggerWhen::default_stop_loss_direction(side),
        Some(w) => match crate::risk::trigger::TriggerWhen::from_db_str(w) {
            Some(w) => w,
            None => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": "trigger_when must be rising|falling"})),
                )
                    .into_response();
            }
        },
    };

    let id = s.next_order_id.fetch_add(1, std::sync::atomic::Ordering::Relaxed) as i64;
    if let Err(e) = sqlx::query(
        "INSERT INTO trigger_orders
            (id, user_id, symbol, side, order_type, trigger_price_ticks, trigger_when,
             price_ticks, qty_lots)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(id)
    .bind(user_id)
    .bind(&req.symbol)
    .bind(if side == 0 { "buy" } else { "sell" })
    .bind(&req.order_type)
    .bind(trigger_ticks)
    .bind(when.as_db_str())
    .bind(price_ticks)
    .bind(qty_lots)
    .execute(s.db.as_ref())
    .await
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response();
    }
    // Memory AFTER durable insert: a crash in between just re-hydrates it.
    s.trigger_books
        .entry(req.symbol.clone())
        .or_default()
        .lock()
        .insert(
            when,
            crate::risk::trigger::PendingTrigger {
                id,
                user_id,
                side,
                is_market,
                trigger_price_ticks: trigger_ticks,
                price_ticks,
                qty_lots,
            },
        );
    (StatusCode::OK, Json(json!({"id": id, "status": "pending"}))).into_response()
}

pub(crate) async fn handle_cancel_trigger(
    State(s): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<i64>,
) -> impl IntoResponse {
    let user_id = match auth_user(&headers) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    // PG decides the race against firing: only a 'pending' row cancels.
    let row: Option<(String, String, i64)> = sqlx::query_as(
        "UPDATE trigger_orders
            SET status = 'cancelled', cancel_reason = 'user'
          WHERE id = $1 AND user_id = $2 AND status = 'pending'
          RETURNING symbol, trigger_when, trigger_price_ticks",
    )
    .bind(id)
    .bind(user_id)
    .fetch_optional(s.db.as_ref())
    .await
    .unwrap_or(None);
    let Some((symbol, when_s, trig)) = row else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "not found, not yours, or already fired"})),
        )
            .into_response();
    };
    if let Some(book) = s.trigger_books.get(&symbol) {
        if let Some(when) = crate::risk::trigger::TriggerWhen::from_db_str(&when_s) {
            book.lock().remove(when, trig, id);
        }
    }
    (
        StatusCode::OK,
        Json(json!({"id": id, "status": "cancelled"})),
    )
        .into_response()
}

pub(crate) async fn handle_list_triggers(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    let user_id = match auth_user(&headers) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    let rows: Vec<(
        i64,
        String,
        String,
        String,
        i64,
        String,
        Option<i64>,
        i64,
        String,
    )> = sqlx::query_as(
        "SELECT id, symbol, side, order_type, trigger_price_ticks, trigger_when,
                    price_ticks, qty_lots, status
               FROM trigger_orders
              WHERE user_id = $1
              ORDER BY created_at DESC LIMIT 200",
        )
        .bind(user_id)
        .fetch_all(s.db.as_ref())
        .await
        .unwrap_or_default();
    let out: Vec<Value> = rows
        .into_iter()
        .map(|(id, symbol, side, ot, trig, when, price, qty, status)| {
            json!({
                "id": id, "symbol": symbol, "side": side, "order_type": ot,
                "trigger_price_ticks": trig, "trigger_when": when,
                "price_ticks": price, "qty_lots": qty, "status": status,
            })
        })
        .collect();
    (StatusCode::OK, Json(json!({"triggers": out}))).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_transport::gateway_link::oms_rpc::{with_principal, Principal};

    /// A trigger on a well-formed but unlisted symbol is a 400, not a panic.
    #[tokio::test]
    async fn trigger_for_an_unlisted_symbol_is_rejected() {
        let state = crate::entry::rest::test_state(7);
        let claims = user_service::Claims { sub: 7, email: String::new(), exp: usize::MAX };
        let req = PlaceTriggerRequest {
            symbol: "ZZZ_USDT".into(),
            side: "sell".into(),
            order_type: "market".into(),
            trigger_price: 100.0,
            price: None,
            quantity: 1.0,
            trigger_when: None,
        };
        let response = tokio::spawn(with_principal(Principal::User(claims), async move {
            handle_place_trigger(State(state), HeaderMap::new(), Json(req)).await.into_response()
        }))
        .await
        .expect("handler must not panic");

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), json!({"error": "Unknown symbol"}));
    }
}
