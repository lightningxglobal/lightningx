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
    let side = match req.side.as_str() {
        "buy" => Side::Buy,
        "sell" => Side::Sell,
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
    let direction = match req.trigger_when.as_deref() {
        None => crate::risk::trigger::default_stop_loss_direction(side),
        Some(w) => match lightning_model::TriggerDirection::from_name(w) {
            Some(d) => d,
            None => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": "trigger_when must be rising|falling"})),
                )
                    .into_response();
            }
        },
    };

    // An untriggered `orders` row (design D8); its child gets its own id
    // when it fires. A market trigger's child is IOC.
    let (order_type, tif) = if is_market {
        (lightning_model::OrderType::Market, TimeInForce::IOC)
    } else {
        (lightning_model::OrderType::Limit, TimeInForce::GTC)
    };
    let id = s.next_order_id.fetch_add(1, std::sync::atomic::Ordering::Relaxed) as i64;
    if let Err(e) = sqlx::query(
        "INSERT INTO orders
            (id, user_id, symbol, side, order_type, time_in_force, source, price_atoms,
             quantity_atoms, trigger_price_atoms, trigger_direction, status)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, 7)",
    )
    .bind(id)
    .bind(user_id)
    .bind(&req.symbol)
    .bind(i16::from(side.code()))
    .bind(i16::from(order_type.code()))
    .bind(i16::from(tif.code()))
    .bind(i16::from(lightning_model::OrderSource::ApiRest.code()))
    .bind(price_ticks.map(|p| p * rules.price_tick_atoms))
    .bind(qty_lots * rules.quantity_step_atoms)
    .bind(trigger_ticks * rules.price_tick_atoms)
    .bind(i16::from(direction.code()))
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
            direction,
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
    (StatusCode::OK, Json(json!({"id": id, "status": "untriggered"}))).into_response()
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
    // The trigger's book entry (its fields never change after insert).
    let row: Option<(String, i16, i64)> = sqlx::query_as(
        "SELECT symbol, trigger_direction, trigger_price_atoms
           FROM orders WHERE id = $1 AND user_id = $2 AND status = 7",
    )
    .bind(id)
    .bind(user_id)
    .fetch_optional(s.db.as_ref())
    .await
    .unwrap_or(None);
    // PG decides the race against firing: only an untriggered row cancels.
    let cancelled = match row {
        Some(_) => crate::runtime::cancel_trigger(s.db.as_ref(), user_id, id).await.unwrap_or(false),
        None => false,
    };
    let Some((symbol, direction, trigger_atoms)) = row.filter(|_| cancelled) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "not found, not yours, or already fired"})),
        )
            .into_response();
    };
    let direction = u8::try_from(direction).ok().and_then(lightning_model::TriggerDirection::from_code);
    let rules = lightning_domain::symbol_rules::SymbolRules::try_for_symbol(&symbol);
    if let (Some(book), Some(direction), Some(rules)) = (s.trigger_books.get(&symbol), direction, rules) {
        book.lock().remove(direction, trigger_atoms / rules.price_tick_atoms, id);
    }
    (
        StatusCode::OK,
        Json(json!({"id": id, "status": "canceled"})),
    )
        .into_response()
}

pub(crate) async fn handle_list_triggers(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    let user_id = match auth_user(&headers) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    // Trigger rows: every row with a trigger direction (a fired child has none).
    let rows: Vec<(i64, String, i16, i16, i64, i16, Option<i64>, i64, i16, Option<i16>)> = sqlx::query_as(
        "SELECT id, symbol, side, order_type, trigger_price_atoms, trigger_direction,
                price_atoms, quantity_atoms, status, reason
           FROM orders
          WHERE user_id = $1 AND trigger_direction IS NOT NULL
          ORDER BY created_at DESC LIMIT 200",
    )
    .bind(user_id)
    .fetch_all(s.db.as_ref())
    .await
    .unwrap_or_default();
    let name = |code: i16, of: fn(u8) -> Option<&'static str>| u8::try_from(code).ok().and_then(of);
    let out: Vec<Value> = rows
        .into_iter()
        .filter_map(|(id, symbol, side, ot, trig, direction, price, qty, status, reason)| {
            // Ticks and lots as before (Task 7 moves this list to decimal strings).
            let Some(rules) = lightning_domain::symbol_rules::SymbolRules::try_for_symbol(&symbol) else {
                lightning_domain::symbol_rules::log_skipped_unlisted_symbol("trigger list", &symbol);
                return None;
            };
            Some(json!({
                "id": id, "symbol": symbol,
                "side": name(side, |c| Side::from_code(c).map(Side::name)),
                "order_type": name(ot, |c| lightning_model::OrderType::from_code(c).map(|t| t.name())),
                "trigger_price_ticks": trig / rules.price_tick_atoms,
                "trigger_when": name(direction, |c| lightning_model::TriggerDirection::from_code(c).map(|d| d.name())),
                "price_ticks": price.map(|p| p / rules.price_tick_atoms),
                "qty_lots": qty / rules.quantity_step_atoms,
                "status": name(status, |c| lightning_model::OrderStatus::from_code(c).map(|s| s.name())),
                "reason": reason.and_then(|r| name(r, |c| lightning_model::OrderReason::from_code(c).map(|r| r.name()))),
            }))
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
