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

    let session = user_service::verify_session(token)
        .map_err(|e| error(StatusCode::UNAUTHORIZED, e.to_string()))?;

    let claims = session.claims;
    let owner=lightning_domain::counter_shard::account_owner(claims.sub);
    let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users u WHERE u.id=$1 AND NOT admin_frozen AND NOT self_frozen
        AND ($3=$1 OR EXISTS (SELECT 1 FROM users child WHERE child.id=$3 AND child.owner_id=u.id AND NOT child.admin_frozen))
        AND (($2::text IS NULL AND security_version=0) OR EXISTS(SELECT 1 FROM account_sessions s WHERE s.user_id=u.id
        AND s.sid=$2 AND s.security_version=u.security_version AND revoked_at IS NULL AND expires_at>now()
        AND last_seen>now()-interval '30 minutes')))")
        .bind(owner).bind(session.sid).bind(claims.sub).fetch_one(&*s.db).await
        .map_err(|_|error(StatusCode::SERVICE_UNAVAILABLE,"account status unavailable"))?;
    if !valid {
        return Err(error(StatusCode::UNAUTHORIZED, "session expired"));
    }
    if let Some(revocations) = &s.revocations {
        match revocations.is_revoked(owner).await {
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
