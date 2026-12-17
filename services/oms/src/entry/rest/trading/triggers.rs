use super::*;

#[derive(serde::Deserialize)]
pub(crate) struct PlaceTriggerRequest {
    margin_mode: Option<Value>,
    #[serde(default)]
    reduce_only: bool,
    symbol: String,
    side: String,       // "buy" | "sell"
    order_type: String, // "limit" | "market"
    /// Decimal strings only (a JSON number is invalid).
    #[serde(default)]
    trigger_price: Option<Value>,
    #[serde(default)]
    price: Option<Value>, // required for limit
    #[serde(default)]
    quantity: Option<Value>,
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
    JsonBody(req): JsonBody<PlaceTriggerRequest>,
) -> impl IntoResponse {
    let user_id = match auth_user(&headers) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = ensure_user_owned_by_this_desk(user_id, s.desk_id) {
        return e.into_response();
    }
    use lightning_model::OrderReason;
    let _control = crate::gateway_link::user_state_lock(&s.transfers.locks, user_id).control.lock().await;
    // Charge only the initial submission. Trigger firing is internal.
    let prepared = crate::gateway_link::admission::prepare(&s, user_id, move |s| {
        if !crate::gateway_link::admission::admit(&s.rate_limiter, user_id, 1, crate::runtime::now_ms()) {
            return Err(OrderReason::RateLimited);
        }
        let side = match req.side.as_str() {
            "buy" => Side::Buy,
            "sell" => Side::Sell,
            _ => {
                return Err(OrderReason::InvalidSide);
            }
        };
        let is_market = match req.order_type.as_str() {
            "market" => true,
            "limit" => false,
            _ => {
                return Err(OrderReason::InvalidOrderType);
            }
        };
        let Some(rules) = lightning_domain::symbol_rules::SymbolRules::try_for_symbol(&req.symbol)
        else {
            return Err(OrderReason::InvalidSymbol);
        };
        use crate::entry::order_input::Amount;
        let price_ticks_of = |amount: Amount| match amount {
            Amount::Value(atoms) => rules.price_atoms_to_ticks(atoms).ok(),
            Amount::Absent | Amount::Invalid => None,
        };
        let Some(trigger_ticks) = price_ticks_of(Amount::from_json(req.trigger_price.as_ref())) else {
            return Err(OrderReason::InvalidPrice);
        };
        let limit_price = Amount::from_json(req.price.as_ref());
        let price_ticks = match (is_market, limit_price) {
            (true, _) => None,
            (false, Amount::Absent) => {
                return Err(OrderReason::InvalidPrice);
            }
            (false, price) => match price_ticks_of(price) {
                Some(t) => Some(t),
                None => return Err(OrderReason::InvalidPrice),
            },
        };
        let qty_lots = match Amount::from_json(req.quantity.as_ref()) {
            Amount::Value(atoms) => rules.quantity_atoms_to_lots(atoms).ok(),
            Amount::Absent | Amount::Invalid => None,
        };
        let Some(qty_lots) = qty_lots else {
            return Err(OrderReason::InvalidQuantity);
        };
        if qty_lots <= 0 || trigger_ticks <= 0 {
            return Err(OrderReason::InvalidQuantity);
        }
        if let Err(reason) = s.catalog.check(&req.symbol, price_ticks, qty_lots, false) {
            return Err(reason);
        }
        if s.risk_engine.accounts.get(&user_id).is_some_and(|a|
            !a.can_place_order() || a.close_only || a.max_leverage.is_some_and(|cap| rules.default_leverage > cap)) {
            return Err(OrderReason::AccountRestricted);
        }
        let direction = match req.trigger_when.as_deref() {
            None => crate::risk::trigger::default_stop_loss_direction(side),
            Some(w) => match lightning_model::TriggerDirection::from_name(w) {
                Some(d) => d,
                None => {
                    return Err(OrderReason::InvalidOrderType);
                }
            },
        };

        let margin_mode = crate::entry::order_input::margin_mode(req.margin_mode.as_ref())?;
        if margin_mode == lightning_model::MarginKind::Isolated && !s.external_margin {
            return Err(OrderReason::AccountRestricted);
        }
        if req.reduce_only {
            return Err(OrderReason::InvalidOrderType);
        }
        let id = s.next_order_id.take().ok_or(OrderReason::SystemBusy)? as i64;
        let pending = crate::risk::trigger::PendingTrigger {
            margin_mode,
            id, user_id, side, is_market, trigger_price_ticks: trigger_ticks, price_ticks, qty_lots,
        };
        Ok((req.symbol, rules, direction, pending))
    }).await;
    let (symbol, rules, direction, pending) = match prepared {
        Ok(Ok(order)) => order,
        Err(reason) | Ok(Err(reason)) => return orders::order_refused(reason),
    };
    let id = pending.id;
    let (order_type, tif) = if pending.is_market {
        (lightning_model::OrderType::Market, TimeInForce::IOC)
    } else {
        (lightning_model::OrderType::Limit, TimeInForce::GTC)
    };
    if let Err(e) = sqlx::query(
        "INSERT INTO orders_active
            (id, user_id, instrument_id, side, order_type, time_in_force, source, price_atoms,
             quantity_atoms, trigger_price_atoms, trigger_direction, status, flags)
         VALUES ($1, $2, instrument_id_of($3), $4, $5, $6, $7, $8, $9, $10, $11, 7, $12)",
    )
    .bind(id)
    .bind(user_id)
    .bind(&symbol)
    .bind(i16::from(pending.side.code()))
    .bind(i16::from(order_type.code()))
    .bind(i16::from(tif.code()))
    .bind(i16::from(lightning_model::OrderSource::ApiRest.code()))
    .bind(pending.price_ticks.map(|p| p * rules.price_tick_atoms))
    .bind(pending.qty_lots * rules.quantity_step_atoms)
    .bind(pending.trigger_price_ticks * rules.price_tick_atoms)
    .bind(i16::from(direction.code()))
    .bind(i16::from(lightning_model::OrderFlags::default().with_margin_mode(pending.margin_mode).0))
    .execute(s.db.as_ref())
    .await
    {
        tracing::warn!("trigger order insert failed: {e}");
        let busy = OrderReason::SystemBusy;
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": busy.name(), "reason": busy.name()})),
        )
            .into_response();
    }
    // Insert into memory only after the database accepts the row.
    let mode = pending.margin_mode;
    s.trigger_books.entry(symbol).or_default().lock().insert(direction, pending);
    (
        StatusCode::OK,
        Json(json!({"order_id": id.to_string(), "status": "untriggered", "margin_mode": mode})),
    )
        .into_response()
}

/// Cancel one untriggered trigger order (`DELETE /api/orders?order_id=`
/// dispatches here for a row in status `untriggered`); 404 when it is not
/// the caller's or has fired meanwhile.
pub(crate) async fn cancel_trigger_order(
    s: &AppState,
    user_id: i64,
    id: i64,
) -> axum::response::Response {
    // The trigger's book entry (its fields never change after insert).
    let db_error = |e: sqlx::Error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response()
    };
    let row: Option<(String, i16, i64)> = match sqlx::query_as(
        "SELECT symbol, trigger_direction, trigger_price_atoms
           FROM orders_active_readable WHERE id = $1 AND user_id = $2 AND status = 7",
    )
    .bind(id)
    .bind(user_id)
    .fetch_optional(s.db.as_ref())
    .await
    {
        Ok(row) => row,
        Err(e) => return db_error(e),
    };
    // PG decides the race against firing: only an untriggered row cancels.
    let cancelled = match row {
        Some(_) => match crate::runtime::cancel_trigger(s.db.as_ref(), user_id, id).await {
            Ok(cancelled) => cancelled,
            Err(e) => return db_error(e),
        },
        None => false,
    };
    let Some((symbol, direction, trigger_atoms)) = row.filter(|_| cancelled) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "not found, not yours, or already fired"})),
        )
            .into_response();
    };
    let direction = u8::try_from(direction)
        .ok()
        .and_then(lightning_model::TriggerDirection::from_code);
    let rules = lightning_domain::symbol_rules::SymbolRules::try_for_symbol(&symbol);
    if let (Some(book), Some(direction), Some(rules)) =
        (s.trigger_books.get(&symbol), direction, rules)
    {
        book.lock()
            .remove(direction, trigger_atoms / rules.price_tick_atoms, id);
    }
    (
        StatusCode::OK,
        Json(json!({"order_id": id.to_string(), "status": "canceled"})),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_transport::gateway_link::oms_rpc::{Principal, with_principal};

    async fn rejected_trigger(state: AppState, symbol: &str, reason: &str) {
        let claims = user_service::Claims {
            sub: 7,
            email: String::new(),
            exp: usize::MAX,
        };
        let req = PlaceTriggerRequest {
            margin_mode: Some(json!("cross")),
            reduce_only: false,
            symbol: symbol.into(),
            side: "sell".into(),
            order_type: "market".into(),
            trigger_price: Some(json!("100")),
            price: None,
            quantity: Some(json!("1")),
            trigger_when: None,
        };
        let response = tokio::spawn(with_principal(Principal::User(claims), async move {
            handle_place_trigger(State(state), HeaderMap::new(), JsonBody(req))
                .await
                .into_response()
        }))
        .await
        .expect("handler must not panic");

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"error": reason, "reason": reason}),
        );
    }

    #[tokio::test]
    async fn trigger_for_an_unlisted_symbol_is_rejected() {
        rejected_trigger(crate::entry::rest::test_state(7), "ZZZ_USDT", "invalid_symbol").await;
    }

    #[tokio::test]
    async fn trigger_during_halt_is_rejected_before_insert() {
        let mut state = crate::entry::rest::test_state(7);
        state.catalog = crate::catalog::tests::view("HALTED");
        state.db.close().await;
        rejected_trigger(state, "BTC_USDT", "instrument_not_trading").await;
    }

    /// Trigger prices and quantities are decimal strings only.
    #[tokio::test]
    async fn trigger_rejects_json_numbers() {
        let state = crate::entry::rest::test_state(7);
        for (body, reason) in [
            (
                json!({"symbol":"BTC_USDT","side":"sell","order_type":"market",
                    "trigger_price":"100","quantity":"1","margin_mode":"isolated"}),
                "account_restricted",
            ),
            (
                json!({"symbol":"BTC_USDT","side":"sell","order_type":"market",
                    "trigger_price":"100","quantity":"1"}),
                "margin_mode_required",
            ),
            (
                json!({"symbol":"BTC_USDT","side":"sell","order_type":"market",
                    "trigger_price":"100","quantity":"1","margin_mode":"cross","reduce_only":true}),
                "invalid_order_type",
            ),
            (
                json!({"symbol": "BTC_USDT", "side": "sell", "order_type": "market",
                    "trigger_price": 100, "quantity": "1"}),
                "invalid_price",
            ),
            (
                json!({"symbol": "BTC_USDT", "side": "sell", "order_type": "limit",
                    "trigger_price": "100", "price": 99, "quantity": "1"}),
                "invalid_price",
            ),
            (
                json!({"symbol": "BTC_USDT", "side": "sell", "order_type": "market",
                    "trigger_price": "100", "quantity": 1}),
                "invalid_quantity",
            ),
            (
                json!({"symbol": "BTC_USDT", "side": "long", "order_type": "market",
                    "trigger_price": "100", "quantity": "1"}),
                "invalid_side",
            ),
            (
                json!({"symbol": "BTC_USDT", "side": "sell", "order_type": "stop",
                    "trigger_price": "100", "quantity": "1"}),
                "invalid_order_type",
            ),
            (
                json!({"symbol": "BTC_USDT", "side": "sell", "order_type": "limit",
                    "trigger_price": "100", "quantity": "1"}),
                "invalid_price",
            ),
            (
                json!({"symbol": "BTC_USDT", "side": "sell", "order_type": "market",
                    "trigger_price": "100", "quantity": "1", "trigger_when": "sideways"}),
                "invalid_order_type",
            ),
        ] {
            let claims = user_service::Claims {
                sub: 7,
                email: String::new(),
                exp: usize::MAX,
            };
            let req: PlaceTriggerRequest = serde_json::from_value(body).unwrap();
            let s = state.clone();
            let response = tokio::spawn(with_principal(Principal::User(claims), async move {
                handle_place_trigger(State(s), HeaderMap::new(), JsonBody(req))
                    .await
                    .into_response()
            }))
            .await
            .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&body).unwrap(),
                json!({"error": reason, "reason": reason})
            );
        }
    }
}
