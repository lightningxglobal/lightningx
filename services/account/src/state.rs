use super::*;

#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) db: Arc<PgPool>,
}

pub(crate) fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({"error": message.into()}))).into_response()
}

/// Map a (status, message) pair from the domain layer to a response.
pub(crate) fn domain_error((status, message): (u16, String)) -> Response {
    error(
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        message,
    )
}

/// Claims of the bearer token, rejecting revoked users.
pub(crate) fn auth_claims(headers: &HeaderMap) -> Result<user_service::Claims, Response> {
    let token = headers
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .ok_or_else(|| error(StatusCode::UNAUTHORIZED, "Missing token"))?;
    let claims = user_service::verify_token(token)
        .map_err(|e| error(StatusCode::UNAUTHORIZED, e.to_string()))?;
    // Revocation: in-memory, refreshed from Redis (see revocation.rs).
    if user_service::is_revoked(claims.sub) {
        return Err(error(StatusCode::UNAUTHORIZED, "token revoked"));
    }
    Ok(claims)
}
