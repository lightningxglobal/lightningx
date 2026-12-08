use super::*;

pub(crate) async fn handle_register(
    State(s): State<AppState>,
    headers: HeaderMap,
    JsonBody(req): JsonBody<RegisterRequest>,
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
            // Create the trading account so the user's first order finds
            // it in memory.
            if lightning_domain::counter_shard::is_user_owned_by_desk(resp.user.id, s.desk_id) {
                load_account_if_absent(&s, resp.user.id);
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

pub(crate) async fn handle_login(
    State(s): State<AppState>,
    JsonBody(req): JsonBody<LoginRequest>,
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
                load_account_if_absent(&s, resp.user.id);
            }
            (StatusCode::OK, Json(json!(resp)))
        }
        Err(e) => {
            user_service::audit(&s.db, None, "login_failed", None, json!({"email": email})).await;
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": e.to_string()})),
            )
        }
    }
}

pub(crate) fn admin_authorized(headers: &HeaderMap) -> bool {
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
pub(crate) fn deposit_service_authorized(headers: &HeaderMap) -> bool {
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
pub(crate) async fn handle_refresh(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let claims = match auth_claims(&headers) {
        Ok(c) => c,
        Err(e) => return e.into_response(),
    };
    match user_service::refresh_token(&claims) {
        Ok(token) => {
            user_service::audit(&s.db, Some(claims.sub), "token_refresh", None, json!({})).await;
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

pub(crate) fn auth_claims(
    headers: &HeaderMap,
) -> Result<user_service::Claims, (StatusCode, Json<Value>)> {
    use lightning_transport::gateway_link::oms_rpc::{Principal, current_principal};
    if let Some(principal) = current_principal() {
        return match principal {
            Principal::User(claims) => Ok(claims),
            _ => Err((
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": "Missing user identity"})),
            )),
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

pub(crate) fn auth_user(headers: &HeaderMap) -> Result<i64, (StatusCode, Json<Value>)> {
    auth_claims(headers).map(|c| c.sub)
}

/// A bearer token when one is sent; otherwise an API key in `X-API-KEY`,
/// signed with `X-API-TIMESTAMP` + `X-API-SIGNATURE` when both are present
/// (same rules as WebSocket API-key login).
pub(crate) async fn auth_user_or_api_key(
    headers: &HeaderMap,
    db: &PgPool,
) -> Result<i64, axum::response::Response> {
    use lightning_transport::gateway_link::oms_rpc::current_principal;
    if current_principal().is_some() || headers.contains_key("Authorization") {
        return auth_user(headers).map_err(IntoResponse::into_response);
    }
    let unauthorized =
        |error: String| (StatusCode::UNAUTHORIZED, Json(json!({"error": error}))).into_response();
    let header = |name| headers.get(name).and_then(|v| v.to_str().ok());
    let key = header("X-API-KEY").ok_or_else(|| unauthorized("Missing token".into()))?;
    let verified = match (header("X-API-TIMESTAMP"), header("X-API-SIGNATURE")) {
        (Some(ts), Some(sig)) => user_service::verify_api_key_signed(db, key, ts, sig).await,
        (None, None) => user_service::verify_api_key(db, key).await,
        _ => {
            return Err(unauthorized(
                "X-API-TIMESTAMP and X-API-SIGNATURE must be sent together".into(),
            ));
        }
    };
    let user_id = verified.map_err(|e| unauthorized(e.to_string()))?;
    if user_service::is_revoked(user_id) {
        return Err(unauthorized("token revoked".into()));
    }
    Ok(user_id)
}

pub(crate) fn ensure_user_owned_by_this_desk(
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
