use super::*;
use lightning_domain::user::profile_service;

// ─── User profile ─────────────────────────────────────────────────────────────

pub(crate) async fn handle_get_profile(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let user_id = match auth_user(&headers) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = ensure_user_owned_by_this_desk(user_id, s.desk_id) {
        return e.into_response();
    }
    match profile_service::get_profile(s.db.as_ref(), user_id).await {
        Ok(Some(u)) => (StatusCode::OK, Json(json!(u))).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "User not found"})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub(crate) struct UpdateProfileRequest {
    full_name: Option<String>,
}

pub(crate) async fn handle_update_profile(
    State(s): State<AppState>,
    headers: HeaderMap,
    JsonBody(req): JsonBody<UpdateProfileRequest>,
) -> impl IntoResponse {
    let user_id = match auth_user(&headers) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = ensure_user_owned_by_this_desk(user_id, s.desk_id) {
        return e.into_response();
    }
    match profile_service::update_profile(s.db.as_ref(), user_id, req.full_name.as_deref()).await {
        Ok(Some(u)) => (StatusCode::OK, Json(json!(u))).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "User not found"})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

// ─── KYC ─────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub(crate) struct KycRequest {
    full_name: String,
}

pub(crate) async fn handle_submit_kyc(
    State(s): State<AppState>,
    headers: HeaderMap,
    JsonBody(req): JsonBody<KycRequest>,
) -> impl IntoResponse {
    let user_id = match auth_user(&headers) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = ensure_user_owned_by_this_desk(user_id, s.desk_id) {
        return e.into_response();
    }
    match profile_service::submit_kyc(s.db.as_ref(), user_id, &req.full_name).await {
        Ok(u) => (
            StatusCode::OK,
            Json(json!({
                "kyc_status": u.kyc_status,
                "message": "KYC submitted, pending review"
            })),
        )
            .into_response(),
        Err(e) => {
            let (status, message) = e.status_and_message();
            (
                StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                Json(json!({"error": message})),
            )
                .into_response()
        }
    }
}

// ─── Password change ──────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub(crate) struct ChangePasswordRequest {
    current_password: String,
    new_password: String,
}

pub(crate) async fn handle_change_password(
    State(s): State<AppState>,
    headers: HeaderMap,
    JsonBody(req): JsonBody<ChangePasswordRequest>,
) -> impl IntoResponse {
    let user_id = match auth_user(&headers) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = ensure_user_owned_by_this_desk(user_id, s.desk_id) {
        return e.into_response();
    }
    match profile_service::change_password(
        s.db.as_ref(),
        user_id,
        &req.current_password,
        &req.new_password,
    )
    .await
    {
        Ok(()) => (StatusCode::OK, Json(json!({"message": "Password updated"}))).into_response(),
        Err(e) => {
            let (status, message) = e.status_and_message();
            (
                StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                Json(json!({"error": message})),
            )
                .into_response()
        }
    }
}
