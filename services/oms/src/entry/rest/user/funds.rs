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
/// (chain, tx_hash, log_index); credits the user's virtual sub-account in
/// one transaction (balance + fund_audit + deposit row) and publishes an
/// AccountSet frame so Redis + every desk converge. The matching engine
/// is never involved.
pub(crate) async fn handle_deposit_credit(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<DepositCreditRequest>,
) -> impl IntoResponse {
    if !deposit_service_authorized(&headers) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error": "deposit service token required"})),
        )
            .into_response();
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
        let publish_wallet = |snapshot: AccountBalance| {
            if let Some(pp) = s.persist_pub.as_ref() {
                let _ = pp.push(lightning_transport::wire::persist_event::PersistFrame::account_set(
                    lightning_transport::wire::persist_event::AccountSetPayload {
                        user_id: req.user_id,
                        asset: lightning_transport::wire::persist_event::pack_str(&req.asset),
                        balance: snapshot.balance(),
                        frozen: snapshot.frozen(),
                        balance_atoms: snapshot.balance_atoms,
                        frozen_atoms: snapshot.frozen_atoms,
                    },
                ));
            }
        };
        // Preserve live order freezes and queue the snapshot before another
        // order can change this cached wallet.
        let cached = s.account_cache.get_mut(&req.user_id).is_some_and(|mut assets| {
            let Some(balance) = assets.get_mut(&req.asset) else {
                return false;
            };
            balance.balance_atoms = new_balance;
            publish_wallet(*balance);
            true
        });
        if req.asset == "USDT" {
            s.risk_engine.credit_deposit(req.user_id, req.amount_atoms);
            if let Some(pp) = s.persist_pub.as_ref() {
                if let Some(frame) = crate::risk::risk_persist::risk_account_frame(
                    &s.risk_engine,
                    req.user_id,
                ) {
                    let _ = pp.push(frame);
                }
            }
        }
        if !cached && s.persist_pub.is_some() {
            let frozen_atoms = sqlx::query_scalar::<_, i64>(
                "SELECT frozen_atoms FROM accounts WHERE user_id = $1 AND asset = $2",
            )
            .bind(req.user_id)
            .bind(&req.asset)
            .fetch_one(s.db.as_ref())
            .await
            .unwrap_or(0);
            publish_wallet(AccountBalance::from_atoms(new_balance, frozen_atoms));
        }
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
    /// Atoms (1e-8). The exchange's fee is added on top and frozen too.
    amount_atoms: i64,
}

/// Phase 1 — a USER requests a withdrawal: freezes amount + fee and
/// records a 'pending' row. The chain service later approves/broadcasts/
/// confirms. Fee from exchange_config-driven default (flat for now).
pub(crate) async fn handle_request_withdrawal(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<WithdrawalRequest>,
) -> impl IntoResponse {
    let user_id = match auth_user(&headers) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = ensure_user_owned_by_this_desk(user_id, s.desk_id) {
        return e.into_response();
    }
    if req.amount_atoms <= 0 {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "amount must be positive"})),
        )
            .into_response();
    }
    // Flat withdrawal fee (atoms), env-tunable; the chain service's gas
    // is covered by this. WITHDRAW_FEE_ATOMS default 1 USDT.
    let fee_atoms: i64 = std::env::var("WITHDRAW_FEE_ATOMS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100_000_000);
    let repo = lightning_storage::pg::account_repository::AccountRepository::new(s.db.as_ref());
    match repo
        .request_withdrawal(
            user_id, &req.asset, &req.chain, &req.to_address, req.amount_atoms, fee_atoms,
        )
        .await
    {
        Ok((id, bal)) => {
            // The freeze changed `frozen` — converge L1 + other desks.
            s.account_cache.remove(&user_id);
            if let Some(pp) = s.persist_pub.as_ref() {
                if let Ok(mut p) =
                    account_set_payload(user_id, &req.asset, bal.balance(), bal.frozen())
                {
                    p.balance_atoms = bal.balance_atoms;
                    p.frozen_atoms = bal.frozen_atoms;
                    let _ = pp.push(lightning_transport::wire::persist_event::PersistFrame::account_set(
                        p,
                    ));
                }
            }
            user_service::audit(
                &s.db,
                Some(user_id),
                "withdrawal_request",
                None,
                json!({"id": id, "asset": req.asset, "chain": req.chain,
                       "amount_atoms": req.amount_atoms, "fee_atoms": fee_atoms,
                       "to": req.to_address}),
            )
            .await;
            (
                StatusCode::OK,
                Json(json!({"id": id, "status": "pending",
                "fee_atoms": fee_atoms})),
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
    Json(req): Json<WithdrawalStatusRequest>,
) -> impl IntoResponse {
    if !deposit_service_authorized(&headers) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error": "service token required"})),
        )
            .into_response();
    }
    let repo = lightning_storage::pg::account_repository::AccountRepository::new(s.db.as_ref());
    // Find the owning user for cache/frame convergence on terminal moves.
    let owner: Option<(i64, String)> =
        sqlx::query_as("SELECT user_id, asset FROM withdrawals WHERE id = $1")
            .bind(id)
            .fetch_optional(s.db.as_ref())
            .await
            .unwrap_or(None);

    if let Some((user, _)) = owner.as_ref() {
        if let Err(error) = ensure_user_owned_by_this_desk(*user, s.desk_id) {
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
    match result {
        Ok(changed) => {
            // On confirm/fail the balance/frozen moved — converge L1 +
            // publish AccountSet for the owner.
            if changed && (req.status == "confirmed" || req.status == "failed") {
                if let Some((user_id, asset)) = owner {
                    s.account_cache.remove(&user_id);
                    if let (Some(pp), Ok((bal, frz))) = (
                        s.persist_pub.as_ref(),
                        sqlx::query_as::<_, (i64, i64)>(
                            "SELECT balance_atoms, frozen_atoms FROM accounts
                              WHERE user_id = $1 AND asset = $2",
                        )
                        .bind(user_id)
                        .bind(&asset)
                        .fetch_one(s.db.as_ref())
                        .await,
                    ) {
                        if let Ok(mut p) =
                            account_set_payload(user_id, &asset, bal as f64 / 1e8, frz as f64 / 1e8)
                        {
                            p.balance_atoms = bal;
                            p.frozen_atoms = frz;
                            let _ = pp.push(
                                lightning_transport::wire::persist_event::PersistFrame::account_set(p),
                            );
                        }
                    }
                }
            }
            (
                StatusCode::OK,
                Json(json!({"id": id, "status": req.status, "changed": changed})),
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
            json!({"id": id, "asset": asset, "chain": chain, "to_address": to,
                   "amount_atoms": amt, "fee_atoms": fee, "status": st, "tx_hash": tx})
        })
        .collect();
    (StatusCode::OK, Json(json!({"withdrawals": out}))).into_response()
}

// ─── Test Funds ───────────────────────────────────────────────────────────────

/// Grant test funds to the authenticated user.
/// Only works when total USDT balance is below 100 (prevents repeated claims).
pub(crate) async fn handle_test_funds(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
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

    // Credit 10,000 USDT, 1 BTC, 10 ETH, 100 SOL
    let result = sqlx::query(
        "INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms)
         VALUES
            ($1, 'USDT', 1000000000000, 0),
            ($1, 'BTC', 100000000, 0),
            ($1, 'ETH', 1000000000, 0),
            ($1, 'SOL', 10000000000, 0)
         ON CONFLICT (user_id, asset) DO UPDATE
         SET balance_atoms = accounts.balance_atoms + EXCLUDED.balance_atoms,
             updated_at = NOW()",
    )
    .bind(user_id)
    .execute(s.db.as_ref())
    .await;

    match result {
        Ok(_) => {
            s.account_cache.remove(&user_id); // reload on next read
            (StatusCode::OK, Json(json!({"message": "Test funds granted: 10,000 USDT + 1 BTC + 10 ETH + 100 SOL", "usdt": 10000, "btc": 1, "eth": 10, "sol": 100}))).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

/// Top up robot account to maintain sufficient inventory for market-making.
/// Restricted to the robot service account — rejects all other callers.
pub(crate) async fn handle_robot_funds(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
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
         VALUES
            ($1, 'USDT', 1000000000000000, 0),
            ($1, 'BTC', 1000000000000, 0),
            ($1, 'ETH', 100000000000000, 0),
            ($1, 'SOL', 1000000000000000, 0)
         ON CONFLICT (user_id, asset) DO UPDATE
         SET balance_atoms = GREATEST(accounts.balance_atoms, EXCLUDED.balance_atoms),
             frozen_atoms = 0,
             updated_at = NOW()",
    )
    .bind(user_id)
    .execute(s.db.as_ref())
    .await;

    match result {
        Ok(_) => {
            s.account_cache.remove(&user_id); // reload on next read
            (StatusCode::OK, Json(json!({"ok": true}))).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}
