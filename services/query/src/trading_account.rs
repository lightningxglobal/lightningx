use super::*;
use lightning_domain::risk::engine::hydrate_values;

#[derive(sqlx::FromRow)]
struct RiskAccountRow {
    equity_atoms: i64,
    cash_atoms: Option<i64>,
    used_margin_atoms: i64,
    order_margin_atoms: i64,
    status: String,
    updated_at: chrono::DateTime<chrono::Utc>,
}

/// GET /api/trading-account — the last persisted snapshot of the USDT
/// margined trading account, amounts as decimal strings named like the
/// OMS's GET /api/trading-account (D2). `available` is what the OMS restores
/// from these columns (`hydrate_values`: cash − used − order margin, or
/// equity − used − order margin for rows without cash). A user without a
/// row gets zeros and status `normal`, like the OMS endpoint, with
/// `"snapshot": false` saying it is a default and not a stored row.
pub(super) async fn handle_trading_account(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let user_id = match auth_user(&s, &headers).await {
        Ok(id) => id,
        Err(e) => return e,
    };
    let row = sqlx::query_as::<_, RiskAccountRow>(
        "SELECT equity_atoms, cash_atoms, used_margin_atoms, order_margin_atoms, status, updated_at
         FROM risk_accounts WHERE user_id = $1",
    )
    .bind(user_id)
    .fetch_optional(s.db.as_ref())
    .await;
    let decimal =
        |atoms| lightning_domain::money::AmountAtoms::from_atoms(atoms).to_decimal_string();
    let body = match row {
        Ok(Some(r)) => {
            let (_, available) = hydrate_values(
                r.cash_atoms,
                r.equity_atoms,
                r.used_margin_atoms,
                r.order_margin_atoms,
            );
            json!({
                "margin_asset": MARGIN_ASSET,
                "snapshot": true,
                "equity": decimal(r.equity_atoms),
                "cash": r.cash_atoms.map(decimal),
                "used_margin": decimal(r.used_margin_atoms),
                "order_margin": decimal(r.order_margin_atoms),
                "available": decimal(available),
                "status": r.status,
                "updated_at": r.updated_at,
            })
        }
        Ok(None) => json!({
            "margin_asset": MARGIN_ASSET,
            "snapshot": false,
            "equity": "0",
            "cash": "0",
            "used_margin": "0",
            "order_margin": "0",
            "available": "0",
            "status": "normal",
            "updated_at": null,
        }),
        Err(e) => return db_error(e),
    };
    let mut body = detail_body(body);
    body["snapshot_note"] = json!(
        "equity includes unrealised PnL as of the last stored snapshot; \
         available (cash - used margin - order margin) excludes it"
    );
    body["mark_based_fields"] = json!(
        "unrealized_pnl and transferable need a live mark price; read them from the OMS GET /api/trading-account"
    );
    (StatusCode::OK, Json(body)).into_response()
}
