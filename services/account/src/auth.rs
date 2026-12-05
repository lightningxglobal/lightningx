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
            (StatusCode::CREATED, Json(json!(resp))).into_response()
        }
        Err(e) => {
            let msg = e.to_string();
            let status = if msg.contains("duplicate key") || msg.contains("unique constraint") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            error(status, msg)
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
