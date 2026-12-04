use super::*;

pub(super) async fn handle_accounts(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    let user_id = match auth_user(&headers, &s.jwt_secret) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    let repo = AccountRepository::new(&s.db);
    match repo.get_all_accounts(user_id).await {
        Ok(accounts) => (StatusCode::OK, Json(json!(accounts))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

pub(super) async fn handle_positions(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    let user_id = match auth_user(&headers, &s.jwt_secret) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    let rows = positions::all_positions_for_user(s.db.as_ref(), user_id).await;
    (StatusCode::OK, Json(json!(rows))).into_response()
}
