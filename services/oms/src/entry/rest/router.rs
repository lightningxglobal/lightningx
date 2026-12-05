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
        call_as(1, state, method, uri).await
    }

    /// `method uri` against the REST router as `user` (signed in).
    async fn call_as(user: i64, state: AppState, method: &str, uri: &str) -> axum::response::Response {
        use lightning_transport::gateway_link::oms_rpc::{with_principal, Principal};
        let claims = user_service::Claims { sub: user, email: String::new(), exp: usize::MAX };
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

    async fn body_json(response: axum::response::Response) -> Value {
        serde_json::from_slice(&axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap()
    }

    /// Over PostgreSQL: an untriggered trigger is listed by
    /// `status=untriggered` in the customer shape and canceled through
    /// `DELETE /api/orders?order_id=` without an engine command; a live
    /// order with the same request becomes an engine cancel; another
    /// user's id reads as an empty list and cancels nothing.
    #[tokio::test]
    async fn delete_order_id_cancels_a_trigger_or_a_live_order() {
        let url = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
        let Ok(pg) = lightning_infra::db::create_pool_sized(&url, 4).await else {
            println!("skip: no PostgreSQL");
            return;
        };
        lightning_infra::db::run_migrations(&pg).await.unwrap();
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let user: i64 = sqlx::query_scalar("INSERT INTO users (email, password_hash) VALUES ($1, 'x') RETURNING id")
            .bind(format!("oms_router_{nanos}@lightning.test"))
            .fetch_one(&pg)
            .await
            .unwrap();
        let base = 9_200_000_000_000_000 + (nanos % 100_000_000_000_000) as i64;
        let (trigger, live) = (base, base + 1);
        const ONE: i64 = 100_000_000;
        sqlx::query(
            "INSERT INTO orders (id, user_id, symbol, side, order_type, time_in_force, source,
                                 price_atoms, quantity_atoms, trigger_price_atoms, trigger_direction, status)
             VALUES ($1, $3, 'BTC_USDT', 1, 1, 1, 1, $4, $5, $6, 1, 7),
                    ($2, $3, 'BTC_USDT', 1, 1, 1, 1, $4, $5, NULL, NULL, 2)",
        )
        .bind(trigger)
        .bind(live)
        .bind(user)
        .bind(50_000 * ONE)
        .bind(ONE / 100)
        .bind(51_000 * ONE)
        .execute(&pg)
        .await
        .unwrap();
        let pg_state = |uid: i64| AppState { db: Arc::new(pg.clone()), ..crate::entry::rest::test_state(uid) };

        let listed = body_json(call_as(user, pg_state(user), "GET", "/api/orders?status=untriggered").await).await;
        let foreign_read =
            body_json(call_as(user + 1, pg_state(user + 1), "GET", &format!("/api/orders?order_id={trigger}")).await).await;

        let trigger_state = pg_state(user);
        let trigger_cancel = call_as(user, trigger_state.clone(), "DELETE", &format!("/api/orders?order_id={trigger}")).await;
        let trigger_status = trigger_cancel.status();
        let trigger_row: (i16, Option<i16>) =
            sqlx::query_as("SELECT status, reason FROM orders WHERE id = $1").bind(trigger).fetch_one(&pg).await.unwrap();

        let live_state = pg_state(user);
        let live_cancel = call_as(user, live_state.clone(), "DELETE", &format!("/api/orders?order_id={live}")).await;
        let live_status = live_cancel.status();
        let sent = live_state.aeron_cmd_tx.as_ref().unwrap().pop();

        let foreign_state = pg_state(user + 1);
        let foreign = call_as(user + 1, foreign_state.clone(), "DELETE", &format!("/api/orders?order_id={live}")).await;
        let foreign_status = foreign.status();

        for sql in ["DELETE FROM orders WHERE user_id = $1", "DELETE FROM users WHERE id = $1"] {
            let _ = sqlx::query(sql).bind(user).execute(&pg).await;
        }

        assert_eq!(listed.as_array().map(Vec::len), Some(1), "{listed}");
        let t = &listed[0];
        assert_eq!(t["order_id"], trigger.to_string());
        assert_eq!(t["status"], "untriggered");
        assert_eq!(t["trigger_price"], "51000");
        assert_eq!(t["trigger_direction"], "rising");
        assert_eq!(t["price"], "50000");
        assert_eq!(t["quantity"], "0.01");
        assert_eq!(foreign_read, json!([]), "another user's order reads as an empty list");

        assert_eq!(trigger_status, StatusCode::OK);
        assert_eq!(trigger_row, (5, Some(1)), "canceled / user_canceled");
        assert!(trigger_state.aeron_cmd_tx.as_ref().unwrap().is_empty(), "a trigger cancel sends no engine command");

        assert_eq!(live_status, StatusCode::ACCEPTED);
        match sent {
            Some(lightning_transport::AeronCmd::Cancel(req)) => {
                assert_eq!({ req.order_id }, live as u64);
                assert_eq!({ req.participant_id }, user as u64);
            }
            _ => panic!("a live cancel sends one engine cancel"),
        }

        assert_eq!(foreign_status, StatusCode::NOT_FOUND);
        assert!(foreign_state.aeron_cmd_tx.as_ref().unwrap().is_empty());
        println!("OMS-ROUTER-PG-TEST-RAN");
    }
}
