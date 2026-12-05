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
                .delete(handle_delete_orders),
        )
        // Trades, positions & tickers
        .route("/api/trades", get(handle_trades))
        .route("/api/positions", get(handle_positions))
        .route("/api/funding", get(handle_funding))
        .route("/api/trigger-orders", post(handle_place_trigger))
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

    /// `method uri` against the REST router as user 1 (signed in).
    async fn call_as_user(state: AppState, method: &str, uri: &str) -> axum::response::Response {
        use lightning_transport::gateway_link::oms_rpc::{with_principal, Principal};
        let claims = user_service::Claims { sub: 1, email: String::new(), exp: usize::MAX };
        let request = axum::http::Request::builder()
            .method(method)
            .uri(uri)
            .body(axum::body::Body::empty())
            .unwrap();
        let mut app = rest_router(state);
        with_principal(Principal::User(claims), async move { app.call(request).await.unwrap() }).await
    }

    /// Order routes take query parameters only: the old path-parameter
    /// routes and the separate trigger list are not served.
    #[tokio::test]
    async fn path_param_order_routes_are_gone() {
        for (method, uri) in [
            ("GET", "/api/orders/5"),
            ("DELETE", "/api/orders/5"),
            ("DELETE", "/api/trigger-orders/5"),
            ("GET", "/api/trigger-orders/5"),
        ] {
            let response = call_as_user(crate::entry::rest::test_state(1), method, uri).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{method} {uri}");
        }
        // POST /api/trigger-orders stays; listing moved to /api/orders.
        let response = call_as_user(crate::entry::rest::test_state(1), "GET", "/api/trigger-orders").await;
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    /// The same path without `order_id` cancels everything, so an
    /// `order_id` that is not a positive integer must be refused before
    /// anything is read or sent.
    #[tokio::test]
    async fn cancel_with_malformed_order_id_is_400_and_cancels_nothing() {
        for bad in ["abc", "", "0", "-3", "1.5", "99999999999999999999"] {
            let state = crate::entry::rest::test_state(1);
            let response = call_as_user(state.clone(), "DELETE", &format!("/api/orders?order_id={bad}")).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "order_id={bad:?}");
            assert!(state.aeron_cmd_tx.as_ref().unwrap().is_empty(), "order_id={bad:?}: no engine command");
            assert!(state.persist_pub.as_ref().unwrap().is_empty(), "order_id={bad:?}: no persist frame");
        }
        // A misspelt parameter is refused too, never read as "cancel all".
        let state = crate::entry::rest::test_state(1);
        let response = call_as_user(state.clone(), "DELETE", "/api/orders?orderid=5").await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(state.aeron_cmd_tx.as_ref().unwrap().is_empty());
    }

    /// Reads refuse a malformed `order_id` or an unknown `status` before
    /// any database read (the test state's pool points nowhere).
    #[tokio::test]
    async fn order_reads_refuse_bad_filters() {
        for uri in [
            "/api/orders?order_id=abc",
            "/api/orders?order_id=0",
            "/api/orders?status=CANCELED",
            "/api/orders?status=",
            "/api/orders?status=all",
        ] {
            let response = call_as_user(crate::entry::rest::test_state(1), "GET", uri).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{uri}");
        }
    }
}
