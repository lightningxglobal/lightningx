use super::*;

pub(super) async fn handle_register(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RegisterRequest>,
) -> impl IntoResponse {
    let ip = headers
        .get("x-real-ip")
        .or_else(|| headers.get("x-forwarded-for"))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(',').next().unwrap_or(s).trim().to_string());
    match user_service::register(&s.db, req, ip.clone()).await {
        Ok(resp) => {
            user_service::audit(
                &s.db,
                Some(resp.user.id),
                "register",
                ip.as_deref(),
                json!({"email": resp.user.email}),
            )
            .await;
            // Warm account_cache so the user's first order doesn't trip
            // try_freeze_cache's cache-miss path.
            if lightning_domain::counter_shard::is_user_owned_by_desk(resp.user.id, s.desk_id) {
                warm_account_cache_for(&s, resp.user.id).await;
            }
            (StatusCode::CREATED, Json(json!(resp)))
        }
        Err(e) => {
            let msg = e.to_string();
            let status = if msg.contains("duplicate key") || msg.contains("unique constraint") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({"error": msg})))
        }
    }
}

pub(super) async fn handle_login(
    State(s): State<AppState>,
    Json(req): Json<LoginRequest>,
) -> impl IntoResponse {
    let email = req.email.clone();
    match user_service::login(&s.db, req).await {
        Ok(resp) => {
            user_service::audit(
                &s.db,
                Some(resp.user.id),
                "login_ok",
                None,
                json!({"email": email}),
            )
            .await;
            if lightning_domain::counter_shard::is_user_owned_by_desk(resp.user.id, s.desk_id) {
                warm_account_cache_for(&s, resp.user.id).await;
            }
            (StatusCode::OK, Json(json!(resp)))
        }
        Err(e) => {
            user_service::audit(&s.db, None, "login_failed", None, json!({"email": email}))
                .await;
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": e.to_string()})),
            )
        }
    }
}

pub(super) fn admin_authorized(headers: &HeaderMap) -> bool {
    use lightning_transport::gateway_link::oms_rpc::{Principal, current_principal};
    if let Some(principal) = current_principal() {
        return matches!(principal, Principal::Admin);
    }
    let Ok(expected) = std::env::var("EXCHANGE_ADMIN_TOKEN") else {
        return false; // no admin token configured → admin API disabled
    };
    if expected.len() < 32 {
        return false;
    }
    headers
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .is_some_and(|t| t == expected)
}

/// Service auth for the deposit watcher: EXCHANGE_DEPOSIT_TOKEN bearer
/// (≥32 bytes). Separate from the human admin token so the on-chain
/// service has its own least-privilege credential.
pub(super) fn deposit_service_authorized(headers: &HeaderMap) -> bool {
    use lightning_transport::gateway_link::oms_rpc::{Principal, current_principal};
    if let Some(principal) = current_principal() {
        return matches!(principal, Principal::DepositWatcher);
    }
    let Ok(expected) = std::env::var("EXCHANGE_DEPOSIT_TOKEN") else {
        return false;
    };
    if expected.len() < 32 {
        return false;
    }
    headers
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .is_some_and(|t| t == expected)
}

/// Re-issue an access token from a still-valid one (sliding expiry).
/// Production pairs this with a short EXCHANGE_JWT_ACCESS_TTL_SECS.
pub(super) async fn handle_refresh(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    let claims = match auth_claims(&headers) {
        Ok(c) => c,
        Err(e) => return e.into_response(),
    };
    match user_service::refresh_token(&claims) {
        Ok(token) => {
            user_service::audit(&s.db, Some(claims.sub), "token_refresh", None, json!({}))
                .await;
            (StatusCode::OK, Json(json!({"token": token}))).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

// ─── Helpers ──────────────────────────────────────────────────────────────────

pub(super) fn auth_claims(headers: &HeaderMap) -> Result<user_service::Claims, (StatusCode, Json<Value>)> {
    use lightning_transport::gateway_link::oms_rpc::{Principal, current_principal};
    if let Some(principal) = current_principal() {
        return match principal {
            Principal::User(claims) => Ok(claims),
            _ => Err((StatusCode::UNAUTHORIZED, Json(json!({"error": "Missing user identity"})))),
        };
    }
    let token = headers
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .ok_or_else(|| {
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": "Missing token"})),
            )
        })?;
    let claims = user_service::verify_token(token).map_err(|e| {
        (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": e.to_string()})),
        )
    })?;
    // Revocation: in-memory O(1), refreshed from Redis every 30s.
    if user_service::is_revoked(claims.sub) {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "token revoked"})),
        ));
    }
    Ok(claims)
}

pub(super) fn auth_user(headers: &HeaderMap) -> Result<i64, (StatusCode, Json<Value>)> {
    auth_claims(headers).map(|c| c.sub)
}

pub(super) fn ensure_user_owned_by_this_desk(
    user_id: i64,
    desk_id: u16,
) -> Result<(), (StatusCode, Json<Value>)> {
    if lightning_domain::counter_shard::is_user_owned_by_desk(user_id, desk_id) {
        return Ok(());
    }
    let owner_shard_id = lightning_domain::counter_shard::owner_shard_for_user_id(user_id);
    Err((
        StatusCode::MISDIRECTED_REQUEST,
        Json(json!({
            "error": "wrong counter shard",
            "user_id": user_id,
            "desk_id": desk_id,
            "owner_shard_id": owner_shard_id,
        })),
    ))
}
