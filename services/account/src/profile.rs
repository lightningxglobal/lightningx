use super::*;

pub(crate) async fn handle_get_profile(State(s): State<AppState>, headers: HeaderMap) -> Response {
    let user_id = match auth_claims(&headers) {
        Ok(c) => c.sub,
        Err(e) => return e,
    };
    match profile_service::get_profile(&s.db, user_id).await {
        Ok(Some(u)) => (StatusCode::OK, Json(json!(u))).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "User not found"),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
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
) -> Response {
    let user_id = match auth_claims(&headers) {
        Ok(c) => c.sub,
        Err(e) => return e,
    };
    match profile_service::update_profile(&s.db, user_id, req.full_name.as_deref()).await {
        Ok(Some(u)) => (StatusCode::OK, Json(json!(u))).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "User not found"),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
pub(crate) struct KycRequest {
    full_name: String,
}

pub(crate) async fn handle_submit_kyc(
    State(s): State<AppState>,
    headers: HeaderMap,
    JsonBody(req): JsonBody<KycRequest>,
) -> Response {
    let user_id = match auth_claims(&headers) {
        Ok(c) => c.sub,
        Err(e) => return e,
    };
    match profile_service::submit_kyc(&s.db, user_id, &req.full_name).await {
        Ok(u) => (
            StatusCode::OK,
            Json(json!({
                "kyc_status": u.kyc_status,
                "message": "KYC submitted, pending review"
            })),
        )
            .into_response(),
        Err(e) => domain_error(e.status_and_message()),
    }
}

#[derive(Deserialize)]
pub(crate) struct ChangePasswordRequest {
    current_password: String,
    new_password: String,
}

pub(crate) async fn handle_change_password(
    State(s): State<AppState>,
    headers: HeaderMap,
    JsonBody(req): JsonBody<ChangePasswordRequest>,
) -> Response {
    let user_id = match auth_claims(&headers) {
        Ok(c) => c.sub,
        Err(e) => return e,
    };
    match profile_service::change_password(&s.db, user_id, &req.current_password, &req.new_password)
        .await
    {
        Ok(()) => (StatusCode::OK, Json(json!({"message": "Password updated"}))).into_response(),
        Err(e) => domain_error(e.status_and_message()),
    }
}
