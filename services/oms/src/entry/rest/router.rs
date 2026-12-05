use super::*;

pub fn router(state: AppState) -> Router {
    trading_routes()
        .route("/ws", get(crate::entry::ws::ws_handler))
        .with_state(state)
}

pub fn rest_router(state: AppState) -> Router {
    trading_routes()
        .route("/internal/withdrawal-owner/:id", get(handle_withdrawal_owner))
        .with_state(state)
}

pub(super) fn trading_routes() -> Router<AppState> {
    Router::new()
        // Auth
        .route("/api/auth/register", post(handle_register))
        .route("/api/auth/login", post(handle_login))
        .route("/api/auth/refresh", post(handle_refresh))
        .route("/metrics", get(handle_metrics))
        .route("/api/admin/revoke", post(handle_admin_revoke))
        .route("/api/admin/unrevoke", post(handle_admin_unrevoke))
        .route(
            "/api/admin/config",
            get(handle_admin_get_config).post(handle_admin_set_config),
        )
        .route("/api/admin/force-close", post(handle_admin_force_close))
        .route("/api/deposit/credit", post(handle_deposit_credit))
        .route(
            "/api/withdrawals",
            get(handle_list_withdrawals).post(handle_request_withdrawal),
        )
        .route(
            "/api/withdrawals/:id/status",
            post(handle_withdrawal_status),
        )
        // User profile & KYC
        .route(
            "/api/user/profile",
            get(handle_get_profile).patch(handle_update_profile),
        )
        .route("/api/kyc", post(handle_submit_kyc))
        // Funding wallet <-> trading account
        .route(
            "/api/transfers",
            get(handle_list_transfers).post(handle_create_transfer),
        )
        .route("/api/trading-account", get(handle_trading_account))
        // Accounts / balances
        .route("/api/accounts", get(handle_accounts))
        .route("/api/balances", get(handle_accounts))
        // Orders
        .route(
            "/api/orders",
            get(handle_orders)
                .post(handle_place_order)
                .delete(handle_cancel_all_orders),
        )
        .route(
            "/api/orders/:order_id",
            get(handle_order).delete(handle_cancel_order),
        )
        // Trades, positions & tickers
        .route("/api/trades", get(handle_trades))
        .route("/api/positions", get(handle_positions))
        .route("/api/funding", get(handle_funding))
        .route(
            "/api/trigger-orders",
            get(handle_list_triggers).post(handle_place_trigger),
        )
        .route(
            "/api/trigger-orders/:id",
            axum::routing::delete(handle_cancel_trigger),
        )
        .route("/api/tickers", get(handle_tickers))
        // K-lines
        .route("/api/klines", get(handle_klines))
        .route("/api/user/password", patch(handle_change_password))
        .route("/api/test-funds", post(handle_test_funds))
        .route("/api/robot-funds", post(handle_robot_funds))
        // Debug endpoint: only active when TEST_ENDPOINTS=1 env var is set.
        // Forces mark price for a symbol — used by integration tests to drive
        // liquidations without relying on live market data.
        .route("/api/debug/mark-price", post(handle_debug_mark_price))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower_service::Service;

    /// Demo seeding froze wallet funds and inserted orders the engine never
    /// saw; it is not served any more.
    #[tokio::test]
    async fn demo_seeding_is_not_routed() {
        let mut app = router(crate::entry::rest::test_state(1));
        let request = axum::http::Request::post("/api/seed-demo")
            .body(axum::body::Body::empty())
            .unwrap();
        let response = app.call(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}
