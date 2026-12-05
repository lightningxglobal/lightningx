use super::*;

/// User id of the bearer token. Uses the same secret and rules as the
/// services that issue tokens.
pub(super) async fn auth_user(_s: &AppState, headers: &HeaderMap) -> Result<i64, Response> {
    let token = headers
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .ok_or_else(|| error(StatusCode::UNAUTHORIZED, "Missing token"))?;

    let claims = user_service::verify_token(token)
        .map_err(|e| error(StatusCode::UNAUTHORIZED, e.to_string()))?;

    Ok(claims.sub)
}
