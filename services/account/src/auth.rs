use super::*;

pub(crate) async fn handle_register(
    State(s): State<AppState>,
    headers: HeaderMap,
    JsonBody(req): JsonBody<RegisterRequest>,
) -> Response {
    let ip = headers
        .get("x-real-ip")
        .or_else(|| headers.get("x-forwarded-for"))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(',').next().unwrap_or(s).trim().to_string());
    let seed_demo = std::env::var("ACCOUNT_DEMO_FUNDS").as_deref() == Ok("1");
    match user_service::register_with_wallet(&s.db, req, ip.clone(), seed_demo).await {
        Ok(resp) => {
            user_service::audit(
                &s.db,
                Some(resp.user.id),
                "register",
                ip.as_deref(),
                json!({"email": resp.user.email}),
            )
            .await;
            (StatusCode::CREATED, Json(json!(resp))).into_response()
        }
        Err(e) => {
            if matches!(e.downcast_ref::<sqlx::Error>(), Some(sqlx::Error::Database(db)) if db.is_unique_violation()) {
                error(StatusCode::CONFLICT, "Account already exists")
            } else {
                error(StatusCode::INTERNAL_SERVER_ERROR, "Registration failed")
            }
        }
    }
}

pub(crate) async fn handle_login(
    State(s): State<AppState>,
    JsonBody(req): JsonBody<LoginRequest>,
) -> Response {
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
            (StatusCode::OK, Json(json!(resp))).into_response()
        }
        Err(e) => {
            user_service::audit(&s.db, None, "login_failed", None, json!({"email": email})).await;
            error(StatusCode::UNAUTHORIZED, e.to_string())
        }
    }
}

/// Re-issue an access token from a still-valid one (sliding expiry).
pub(crate) async fn handle_refresh(State(s): State<AppState>, headers: HeaderMap) -> Response {
    let claims = match auth_claims(&headers) {
        Ok(c) => c,
        Err(e) => return e,
    };
    match user_service::refresh_token(&claims) {
        Ok(token) => {
            user_service::audit(&s.db, Some(claims.sub), "token_refresh", None, json!({})).await;
            (StatusCode::OK, Json(json!({"token": token}))).into_response()
        }
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
