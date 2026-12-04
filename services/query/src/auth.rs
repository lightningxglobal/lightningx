use super::*;

// ─── JWT ──────────────────────────────────────────────────────────────────────

#[derive(Debug, serde::Deserialize)]
pub(super) struct Claims {
    pub(super) sub: i64,
}

pub(super) fn auth_user(headers: &HeaderMap, secret: &str) -> Result<i64, (StatusCode, Json<Value>)> {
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

    let data = decode::<Claims>(
        token,
        &DecodingKey::from_secret(secret.as_bytes()),
        &Validation::default(),
    )
    .map_err(|e| {
        (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": format!("Invalid token: {}", e)})),
        )
    })?;

    Ok(data.claims.sub)
}
