use super::*;

/// User id of the bearer token. Uses the same secret and rules as the
/// services that issue tokens, then refuses a revoked user (401), or
/// answers 503 when the revocation list cannot be read.
pub(super) async fn auth_user(s: &AppState, headers: &HeaderMap) -> Result<i64, Response> {
    let token = headers
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .ok_or_else(|| error(StatusCode::UNAUTHORIZED, "Missing token"))?;

    let claims = user_service::verify_token(token)
        .map_err(|e| error(StatusCode::UNAUTHORIZED, e.to_string()))?;

    if let Some(revocations) = &s.revocations {
        match revocations.is_revoked(claims.sub).await {
            Ok(false) => {}
            Ok(true) => return Err(error(StatusCode::UNAUTHORIZED, "token revoked")),
            Err(e) => {
                tracing::warn!("revocation check failed: {e}");
                return Err(error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "token revocation list unavailable",
                ));
            }
        }
    }
    Ok(claims.sub)
}
