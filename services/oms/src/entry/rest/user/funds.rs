use super::*;

#[derive(serde::Deserialize)]
pub(crate) struct DepositCreditRequest {
    chain: String,
    tx_hash: String,
    #[serde(default)]
    log_index: i32,
    user_id: i64,
    asset: String,
    /// Atoms (1e-8). The watcher converts the on-chain amount once.
    amount_atoms: i64,
    from_address: Option<String>,
    to_address: Option<String>,
}

/// The narrow deposit interface (T-deposit): the off-chain watcher calls
/// this ONCE per confirmed on-chain transfer. Idempotent by
/// (chain, tx_hash, log_index); credits the user's wallet in one
/// transaction (balance + fund_audit + deposit row). The wallet lives in
/// PostgreSQL only, so nothing is published. The matching engine is never
/// involved.
pub(crate) async fn handle_deposit_credit(
    State(s): State<AppState>,
    headers: HeaderMap,
    JsonBody(req): JsonBody<DepositCreditRequest>,
) -> impl IntoResponse {
    if !deposit_service_authorized(&headers) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error": "deposit service token required"})),
        )
            .into_response();
    }
    if lightning_domain::counter_shard::account_owner(req.user_id)!=req.user_id {
        return (StatusCode::BAD_REQUEST,Json(json!({"error":"deposit requires main account"}))).into_response()
    }
    if req.amount_atoms <= 0 {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "amount must be positive"})),
        )
            .into_response();
    }
    // The crediting desk must own this user's shard (account state is
    // sharded); the watcher should route to the owning desk, but reject
    // cleanly if misrouted.
    if let Err(e) = ensure_user_owned_by_this_desk(req.user_id, s.desk_id) {
        return e.into_response();
    }
    let repo = lightning_storage::pg::account_repository::AccountRepository::new(s.db.as_ref());
    let res = repo
        .credit_chain_deposit(
            &req.chain,
            &req.tx_hash,
            req.log_index,
            req.user_id,
            &req.asset,
            req.amount_atoms,
            req.from_address.as_deref(),
            req.to_address.as_deref(),
        )
        .await;
    let (credited, new_balance) = match res {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response();
        }
    };

    if credited {
        crate::risk::account_push::wallet(&s.user_tx, &s.db, req.user_id, &req.asset).await;
        user_service::audit(
            &s.db,
            Some(req.user_id),
            "deposit_credit",
            None,
            json!({
                "chain": req.chain, "tx_hash": req.tx_hash, "log_index": req.log_index,
                "asset": req.asset, "amount_atoms": req.amount_atoms,
            }),
        )
        .await;
    }

    (
        StatusCode::OK,
        Json(json!({
            "credited": credited,           // false = already applied (idempotent)
            "new_balance_atoms": new_balance,
            "tx_hash": req.tx_hash,
        })),
    )
        .into_response()
}

#[derive(serde::Deserialize)]
pub(crate) struct WithdrawalRequest {
    asset: String,
    chain: String,
    to_address: String,
    /// A positive decimal string (D2). The exchange's fee is added on top
    /// and frozen too.
    #[serde(default)]
    amount: Option<Value>,
}

/// Phase 1 — a USER requests a withdrawal: freezes amount + fee and
/// records a 'pending' row. The chain service later approves/broadcasts/
/// confirms. Fee from exchange_config-driven default (flat for now).
pub(crate) async fn handle_request_withdrawal(
    State(s): State<AppState>,
    headers: HeaderMap,
    JsonBody(req): JsonBody<WithdrawalRequest>,
) -> impl IntoResponse {
    let user_id = match auth_user(&headers) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = ensure_user_owned_by_this_desk(user_id, s.desk_id) {
        return e.into_response();
    }
    let Some(amount_atoms) = super::transfers::transfer_amount_atoms(req.amount.as_ref()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid_amount"})),
        )
            .into_response();
    };
    // Flat withdrawal fee (atoms), env-tunable; the chain service's gas
    // is covered by this. WITHDRAW_FEE_ATOMS default 1 USDT.
    let fee_atoms: i64 = std::env::var("WITHDRAW_FEE_ATOMS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100_000_000);
    let repo = lightning_storage::pg::account_repository::AccountRepository::new(s.db.as_ref());
    match repo
        .request_withdrawal(
            user_id,
            &req.asset,
            &req.chain,
            &req.to_address,
            amount_atoms,
            fee_atoms,
        )
        .await
    {
        Ok((id, _)) => {
            crate::risk::account_push::wallet(&s.user_tx, &s.db, user_id, &req.asset).await;
            user_service::audit(
                &s.db,
                Some(user_id),
                "withdrawal_request",
                None,
                json!({"id": id, "asset": req.asset, "chain": req.chain,
                       "amount_atoms": amount_atoms, "fee_atoms": fee_atoms,
                       "to": req.to_address}),
            )
            .await;
            (
                StatusCode::OK,
                Json(json!({"id": id, "status": "pending",
                "fee": lightning_domain::money::AmountAtoms::from_atoms(fee_atoms).to_decimal_string()})),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct WithdrawalStatusRequest {
    /// "approved" | "broadcast" | "confirmed" | "failed"
    status: String,
    tx_hash: Option<String>,
    reason: Option<String>,
}

pub(crate) async fn handle_withdrawal_owner(
    State(s): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<i64>,
) -> impl IntoResponse {
    if !deposit_service_authorized(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let owner = sqlx::query_scalar::<_, i64>("SELECT user_id FROM withdrawals WHERE id=$1")
        .bind(id)
        .fetch_optional(s.db.as_ref())
        .await;
    match owner {
        Ok(Some(uid)) => Json(uid).into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Phase 2 — the chain SERVICE advances a withdrawal's state
/// (EXCHANGE_DEPOSIT_TOKEN — same least-privilege service credential).
/// confirmed → debit frozen; failed → release frozen; both idempotent.
pub(crate) async fn handle_withdrawal_status(
    State(s): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<i64>,
    JsonBody(req): JsonBody<WithdrawalStatusRequest>,
) -> impl IntoResponse {
    if !deposit_service_authorized(&headers) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error": "service token required"})),
        )
            .into_response();
    }
    let repo = lightning_storage::pg::account_repository::AccountRepository::new(s.db.as_ref());
    // Only the desk that owns the withdrawal's user may move it.
    let owner: Option<i64> = sqlx::query_scalar("SELECT user_id FROM withdrawals WHERE id = $1")
        .bind(id)
        .fetch_optional(s.db.as_ref())
        .await
        .unwrap_or(None);

    if let Some(user) = owner {
        if let Err(error) = ensure_user_owned_by_this_desk(user, s.desk_id) {
            return error.into_response();
        }
    }

    let result = match req.status.as_str() {
        "approved" => {
            repo.set_withdrawal_status(id, "pending", "approved", None)
                .await
        }
        "broadcast" => {
            repo.set_withdrawal_status(id, "approved", "broadcast", req.tx_hash.as_deref())
                .await
        }
        "confirmed" => {
            let tx = req.tx_hash.as_deref().unwrap_or("");
            repo.confirm_withdrawal(id, tx).await
        }
        "failed" => {
            let reason = req.reason.as_deref().unwrap_or("chain send failed");
            repo.fail_withdrawal(id, reason).await
        }
        other => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": format!("unknown status '{other}'")})),
            )
                .into_response();
        }
    };
    if matches!(result, Ok(true)) && matches!(req.status.as_str(), "confirmed" | "failed") {
        if let Some(user) = owner {
            if let Ok(asset) =
                sqlx::query_scalar::<_, String>("SELECT asset FROM withdrawals WHERE id=$1")
                    .bind(id)
                    .fetch_one(s.db.as_ref())
                    .await
            {
                crate::risk::account_push::wallet(&s.user_tx, &s.db, user, &asset).await;
            }
        }
    }
    match result {
        Ok(changed) => (
            StatusCode::OK,
            Json(json!({"id": id, "status": req.status, "changed": changed})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

pub(crate) async fn handle_list_withdrawals(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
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
        i64,
        String,
        Option<String>,
    )> = sqlx::query_as(
        "SELECT id, asset, chain, to_address, amount_atoms, fee_atoms, status, tx_hash
               FROM withdrawals WHERE user_id = $1 ORDER BY requested_at DESC LIMIT 200",
    )
    .bind(user_id)
    .fetch_all(s.db.as_ref())
    .await
    .unwrap_or_default();
    let out: Vec<Value> = rows
        .into_iter()
        .map(|(id, asset, chain, to, amt, fee, st, tx)| {
            let decimal =
                |atoms| lightning_domain::money::AmountAtoms::from_atoms(atoms).to_decimal_string();
            json!({"id": id, "asset": asset, "chain": chain, "to_address": to,
                   "amount": decimal(amt), "fee": decimal(fee), "status": st, "tx_hash": tx})
        })
        .collect();
    (StatusCode::OK, Json(json!({"withdrawals": out}))).into_response()
}

// ─── Test Funds ───────────────────────────────────────────────────────────────

/// Grant test funds to the authenticated user.
/// Only works when total USDT balance is below 100 (prevents repeated claims).
pub(crate) async fn handle_test_funds(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let user_id = match auth_user(&headers) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = ensure_user_owned_by_this_desk(user_id, s.desk_id) {
        return e.into_response();
    }

    // Check current USDT balance. atoms column — the float8 twin was
    // dropped by migration 018; this endpoint had silently broken then
    // (caught by the S1.6 chaos drill setting up funds via REST).
    let usdt_balance_atoms: Option<i64> = sqlx::query_scalar(
        "SELECT balance_atoms FROM accounts WHERE user_id = $1 AND asset = 'USDT'",
    )
    .bind(user_id)
    .fetch_optional(s.db.as_ref())
    .await
    .unwrap_or(None);

    if usdt_balance_atoms.unwrap_or(0) >= 100 * 100_000_000 {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "You already have funds. Test funds can only be claimed when USDT balance is below 100."}))).into_response();
    }

    // Credit 10,000 USDT to the wallet (no spot assets)
    let result = sqlx::query(
        "INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms)
         VALUES ($1, 'USDT', 1000000000000, 0)
         ON CONFLICT (user_id, asset) DO UPDATE
         SET balance_atoms = accounts.balance_atoms + EXCLUDED.balance_atoms,
             updated_at = NOW()",
    )
    .bind(user_id)
    .execute(s.db.as_ref())
    .await;

    if result.is_ok() {
        crate::risk::account_push::wallet(&s.user_tx, &s.db, user_id, "USDT").await;
    }
    match result {
        Ok(_) => (
            StatusCode::OK,
            Json(json!({"message": "Test funds granted: 10,000 USDT", "usdt": 10000})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

/// Top up robot account to maintain sufficient inventory for market-making.
/// Restricted to the robot service account — rejects all other callers.
pub(crate) async fn handle_robot_funds(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let claims = match auth_claims(&headers) {
        Ok(c) => c,
        Err(e) => return e.into_response(),
    };
    if claims.email != "robot@lightningx.exchange" {
        return (StatusCode::FORBIDDEN, Json(json!({"error": "Forbidden"}))).into_response();
    }
    let user_id = claims.sub;
    if let Err(e) = ensure_user_owned_by_this_desk(user_id, s.desk_id) {
        return e.into_response();
    }

    let result = sqlx::query(
        "INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms)
         VALUES ($1, 'USDT', 1000000000000000, 0)
         ON CONFLICT (user_id, asset) DO UPDATE
         SET balance_atoms = GREATEST(accounts.balance_atoms, EXCLUDED.balance_atoms),
             updated_at = NOW()",
    )
    .bind(user_id)
    .execute(s.db.as_ref())
    .await;

    if result.is_ok() {
        crate::risk::account_push::wallet(&s.user_tx, &s.db, user_id, "USDT").await;
    }
    match result {
        Ok(_) => (StatusCode::OK, Json(json!({"ok": true}))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

#[test]
fn test_coin_policy_requires_explicit_positive_limits(){
 let raw=r#"{"amount_atoms":10,"window_seconds":60,"cooldown_seconds":0,"max_requests":2}"#;
 assert!(super::test_coins::policy(raw).is_some());
 for invalid in ["{}".to_owned(),raw.replace(":10,",":0,"),raw.replace(":2}",":0}"),raw.replace(":0,",":61,")]{
   assert!(super::test_coins::policy(&invalid).is_none())
 }
}
