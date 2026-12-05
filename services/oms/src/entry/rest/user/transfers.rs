use super::*;
use lightning_model::{TransferDirection, TransferRejectReason, TransferStatus};
use lightning_storage::pg::transfer_repository::{TransferRepository, TransferRow};

#[derive(Deserialize)]
pub(crate) struct TransferRequest {
    direction: String,
    amount_atoms: i64,
    client_transfer_id: String,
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
    Json(req): Json<TransferRequest>,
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
    if req.amount_atoms <= 0 {
        return bad_request("amount_atoms must be positive");
    }
    if req.client_transfer_id.is_empty() || req.client_transfer_id.len() > 64 {
        return bad_request("client_transfer_id must be 1 to 64 bytes");
    }
    match s
        .transfers
        .submit(&s, user_id, direction, req.amount_atoms, &req.client_transfer_id)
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
        "amount_atoms": row.amount_atoms,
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
    Query(q): Query<TransferListQuery>,
) -> impl IntoResponse {
    let user_id = match transfer_user(&s, &headers).await {
        Ok(id) => id,
        Err(e) => return e,
    };
    let limit = q.limit.unwrap_or(50).clamp(1, 500);
    match TransferRepository::new(&s.db).list_for_user(user_id, limit).await {
        Ok(rows) => {
            let out: Vec<Value> = rows.iter().map(transfer_json).collect();
            (StatusCode::OK, Json(json!({"transfers": out}))).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "transfer list failed");
            (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": "internal error"}))).into_response()
        }
    }
}

/// GET /api/trading-account — the in-memory trading account, in atoms.
/// A user without one yet sees zeros.
pub(crate) async fn handle_trading_account(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let user_id = match transfer_user(&s, &headers).await {
        Ok(id) => id,
        Err(e) => return e,
    };
    (StatusCode::OK, Json(trading_account_json(&s.risk_engine, user_id))).into_response()
}

/// The in-memory trading account in atoms; zeros for a user without one.
pub(crate) fn trading_account_json(engine: &lightning_domain::risk::RiskEngine, user_id: i64) -> Value {
    match engine.account_view(user_id) {
        Some(v) => json!({
            "equity_atoms": v.equity,
            "available_atoms": v.available,
            "used_margin_atoms": v.used_margin,
            "order_margin_atoms": v.order_margin,
            "unrealized_pnl_atoms": v.unrealized_pnl,
            "transferable_atoms": v.transferable,
            "status": v.status.as_db_str(),
            "mark_available": v.mark_available,
        }),
        None => json!({
            "equity_atoms": 0,
            "available_atoms": 0,
            "used_margin_atoms": 0,
            "order_margin_atoms": 0,
            "unrealized_pnl_atoms": 0,
            "transferable_atoms": 0,
            "status": lightning_domain::risk::RiskStatus::Normal.as_db_str(),
            "mark_available": true,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With a position in a never-marked symbol the query promises no
    /// transfer out, as the transfer would refuse it (`no_mark_price`).
    #[test]
    fn trading_account_reports_a_missing_mark() {
        let engine = lightning_domain::risk::RiskEngine::new();
        engine.transfer_in(7, 1_000, |_| {}).unwrap();
        engine.check_and_reserve_margin(7, 100).unwrap();
        let symbol = lightning_transport::pack_str16("BTC_USDT");
        engine.on_fill(7, symbol, Side::Buy, 1_000, 1, 100, 1_000_000, 10, 50, 0);
        let json = trading_account_json(&engine, 7);
        assert_eq!((&json["transferable_atoms"], &json["mark_available"]), (&json!(0), &json!(false)));
        assert_eq!(json["available_atoms"], 900);

        engine.update_mark_price(symbol, 1_000, 1_000_000);
        let json = trading_account_json(&engine, 7);
        assert_eq!((&json["transferable_atoms"], &json["mark_available"]), (&json!(900), &json!(true)));
        assert_eq!(trading_account_json(&engine, 8)["mark_available"], true);
    }
}
