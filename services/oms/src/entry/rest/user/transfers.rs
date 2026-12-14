use super::*;
use lightning_model::{TransferDirection, TransferRejectReason, TransferStatus};
use lightning_storage::pg::transfer_repository::{TransferRepository, TransferRow};

/// POST /api/transfers body. `amount` is a decimal string of USDT.
#[derive(Deserialize)]
pub(crate) struct TransferRequest {
    direction: String,
    #[serde(default)]
    amount: Option<Value>,
    client_transfer_id: String,
}

/// A transfer amount in atoms: a positive decimal string only (a JSON
/// number is refused like any malformed amount).
pub(crate) fn transfer_amount_atoms(amount: Option<&Value>) -> Option<i64> {
    match crate::entry::order_input::Amount::from_json(amount) {
        crate::entry::order_input::Amount::Value(atoms) if atoms.atoms() > 0 => Some(atoms.atoms()),
        _ => None,
    }
}

#[derive(Deserialize)]
pub(crate) struct TransferListQuery {
    limit: Option<i64>,
}

fn bad_request(error: &str) -> axum::response::Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error": error}))).into_response()
}

/// Authenticated user owned by this desk, or the error response.
async fn transfer_user(s: &AppState, headers: &HeaderMap) -> Result<i64, axum::response::Response> {
    let user_id = auth_user_or_api_key(headers, &s.db).await?;
    ensure_user_owned_by_this_desk(user_id, s.desk_id).map_err(IntoResponse::into_response)?;
    Ok(user_id)
}

/// POST /api/transfers — move USDT between the funding wallet and the
/// trading account. HTTP 200 for every business outcome; `status` tells
/// pending / done / rejected.
pub(crate) async fn handle_create_transfer(
    State(s): State<AppState>,
    headers: HeaderMap,
    JsonBody(req): JsonBody<TransferRequest>,
) -> impl IntoResponse {
    let user_id = match transfer_user(&s, &headers).await {
        Ok(id) => id,
        Err(e) => return e,
    };
    let direction = match req.direction.as_str() {
        "to_trading" => TransferDirection::ToTrading,
        "to_funding" => TransferDirection::ToFunding,
        _ => return bad_request("direction must be to_trading or to_funding"),
    };
    let Some(amount_atoms) = transfer_amount_atoms(req.amount.as_ref()) else {
        return bad_request("invalid_amount");
    };
    if req.client_transfer_id.is_empty() || req.client_transfer_id.len() > 64 {
        return bad_request("client_transfer_id must be 1 to 64 bytes");
    }
    match s
        .transfers
        .submit(
            &s,
            user_id,
            direction,
            amount_atoms,
            &req.client_transfer_id,
        )
        .await
    {
        Ok(reply) => (
            StatusCode::OK,
            Json(json!({
                "transfer_id": reply.transfer_id,
                "status": reply.status,
                "reject_reason": reply.reject_reason,
            })),
        )
            .into_response(),
        Err((status, error)) => (status, Json(json!({"error": error}))).into_response(),
    }
}

pub(crate) fn transfer_json(row: &TransferRow) -> Value {
    let name = |code: i16, f: fn(u8) -> Option<&'static str>| u8::try_from(code).ok().and_then(f);
    json!({
        "transfer_id": row.id,
        "direction": name(row.direction, |c| TransferDirection::from_code(c).map(TransferDirection::name)),
        "amount": lightning_domain::money::AmountAtoms::from_atoms(row.amount_atoms).to_decimal_string(),
        "status": name(row.status, |c| TransferStatus::from_code(c).map(TransferStatus::name)),
        "reject_reason": row.reject_reason
            .and_then(|code| name(code, |c| TransferRejectReason::from_code(c).map(TransferRejectReason::name))),
        "client_transfer_id": row.client_transfer_id,
        "created_at": row.created_at,
        "finished_at": row.finished_at,
    })
}

/// GET /api/transfers?limit= — the user's transfers, newest first.
pub(crate) async fn handle_list_transfers(
    State(s): State<AppState>,
    headers: HeaderMap,
    QueryParams(q): QueryParams<TransferListQuery>,
) -> impl IntoResponse {
    let user_id = match transfer_user(&s, &headers).await {
        Ok(id) => id,
        Err(e) => return e,
    };
    let limit = q.limit.unwrap_or(50).clamp(1, 500);
    match TransferRepository::new(&s.db)
        .list_for_user(user_id, limit)
        .await
    {
        Ok(rows) => {
            let out: Vec<Value> = rows.iter().map(transfer_json).collect();
            (StatusCode::OK, Json(json!({"transfers": out}))).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "transfer list failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": "internal error"})),
            )
                .into_response()
        }
    }
}

/// GET /api/trading-account — the in-memory trading account, amounts as
/// decimal strings.
/// A user without one yet sees zeros.
pub(crate) async fn handle_trading_account(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let user_id = match transfer_user(&s, &headers).await {
        Ok(id) => id,
        Err(e) => return e,
    };
    (
        StatusCode::OK,
        Json(trading_account_json(&s.risk_engine, user_id)),
    )
        .into_response()
}

/// The in-memory trading account, amounts as decimal strings (D2); zeros
/// for a user without one.
pub(crate) fn trading_account_json(
    engine: &lightning_domain::risk::RiskEngine,
    user_id: i64,
) -> Value {
    let decimal =
        |atoms| lightning_domain::money::AmountAtoms::from_atoms(atoms).to_decimal_string();
    let (view, status, mark_available) = match engine.account_view(user_id) {
        Some(v) => (
            [
                v.equity,
                v.available,
                v.used_margin,
                v.order_margin,
                v.unrealized_pnl,
                v.transferable,
            ],
            v.status,
            v.mark_available,
        ),
        None => ([0; 6], lightning_domain::risk::RiskStatus::Normal, true),
    };
    let [
        equity,
        available,
        used_margin,
        order_margin,
        unrealized_pnl,
        transferable,
    ] = view.map(decimal);
    json!({
        "equity": equity,
        "available": available,
        "used_margin": used_margin,
        "order_margin": order_margin,
        "unrealized_pnl": unrealized_pnl,
        "transferable": transferable,
        "status": status.as_db_str(),
        "mark_available": mark_available,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_transport::gateway_link::oms_rpc::{Principal, with_principal};

    #[test]
    fn transfer_amounts_are_positive_decimal_strings() {
        assert_eq!(
            transfer_amount_atoms(Some(&json!("1.5"))),
            Some(150_000_000)
        );
        for bad in [
            json!(1.5),
            json!(100),
            json!("0"),
            json!("-1"),
            json!("1x"),
            Value::Null,
        ] {
            assert_eq!(transfer_amount_atoms(Some(&bad)), None, "{bad}");
        }
        assert_eq!(transfer_amount_atoms(None), None);
    }

    /// A JSON number amount is a 400 before anything is submitted.
    #[tokio::test]
    async fn transfer_rejects_json_numbers() {
        let state = crate::entry::rest::test_state(7);
        let claims = lightning_domain::user::user_service::Claims {
            sub: 7,
            email: String::new(),
            exp: usize::MAX,
        };
        let req: TransferRequest = serde_json::from_value(json!({
            "direction": "to_trading", "amount": 100, "client_transfer_id": "t-1",
        }))
        .unwrap();
        let response = with_principal(Principal::User(claims), async move {
            handle_create_transfer(State(state), HeaderMap::new(), JsonBody(req))
                .await
                .into_response()
        })
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"error": "invalid_amount"})
        );
    }

    #[test]
    fn transfer_json_amount_is_a_decimal_string() {
        let row = TransferRow {
            id: 1,
            user_id: 7,
            trading_account_no: 1,
            asset: "USDT".into(),
            direction: 1,
            amount_atoms: 150_000_000,
            status: 1,
            reject_reason: None,
            client_transfer_id: "t-1".into(),
            created_at: chrono::Utc::now(),
            finished_at: None,
        };
        assert_eq!(transfer_json(&row)["amount"], json!("1.5"));
    }

    /// With a position in a never-marked symbol the query promises no
    /// transfer out, as the transfer would refuse it (`no_mark_price`).
    #[test]
    fn trading_account_reports_a_missing_mark() {
        let engine = lightning_domain::risk::RiskEngine::new();
        engine.transfer_in(7, 1_000, |_| {}).unwrap();
        engine.check_and_reserve_margin(7, 100).unwrap();
        let symbol = lightning_transport::pack_str16("BTC_USDT");
        engine.on_fill(7, lightning_transport::wire::instruments::ensure(&symbol), Side::Buy, 1_000, 1, 100, 1_000_000, 10, 50, 0);
        let json = trading_account_json(&engine, 7);
        assert_eq!(
            (&json["transferable"], &json["mark_available"]),
            (&json!("0"), &json!(false))
        );
        assert_eq!(json["available"], "0.000009");

        engine.update_mark_price(lightning_transport::wire::instruments::ensure(&symbol), 1_000, 1_000_000);
        let json = trading_account_json(&engine, 7);
        assert_eq!(
            (&json["transferable"], &json["mark_available"]),
            (&json!("0.000009"), &json!(true))
        );
        assert_eq!(trading_account_json(&engine, 8)["mark_available"], true);
        // Decimal strings named without units; no *_atoms field is left.
        let names: Vec<&str> = json
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert!(names.iter().all(|n| !n.ends_with("_atoms")), "{names:?}");
        assert_eq!(
            (&json["equity"], &json["used_margin"]),
            (&json!("0.00001"), &json!("0.000001"))
        );
    }
}
