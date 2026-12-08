//! Black-box test of the account service: registration, login, token
//! refresh, profile, KYC, password change and token revocation.

#[path = "../service_bin/mod.rs"]
mod service_bin;

#[path = "../common/mod.rs"]
mod common;

use std::process::{Command, Stdio};
use std::time::Duration;

use common::*;
use lightning_infra::db;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

const JWT: &str = "account-service-test-secret-0123456789abcdef0123456789abcdef0000";
const PASSWORD: &str = "first_pw_123456";

/// Start the service on `port` and wait for /health. The parent's auth
/// and shard settings are cleared so the run does not depend on the shell.
async fn spawn_service(port: u16, redis_url: &str) -> ProcGuard {
    let mut cmd = Command::new(service_bin::path("account-service"));
    cmd.env("DATABASE_URL", pg_url())
        .env("ACCOUNT_PORT", port.to_string())
        .env("EXCHANGE_JWT_SECRET", JWT)
        .env("REDIS_URL", redis_url)
        .env("ACCOUNT_REVOCATION_REFRESH_SECS", "1")
        .env("RUST_LOG", "warn")
        .env_remove("EXCHANGE_JWT_SECRET_FILE")
        .env_remove("EXCHANGE_ENV")
        .env_remove("OMS_SHARD_COUNT")
        .env_remove("COUNTER_SHARD_COUNT")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let guard = ProcGuard::spawn("account-service", &mut cmd).expect("spawn account-service");
    let http = reqwest::Client::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(40);
    loop {
        if let Ok(r) = http
            .get(format!("http://127.0.0.1:{port}/health"))
            .send()
            .await
        {
            if r.status().is_success() {
                return guard;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "account-service never came up"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

struct Api {
    http: reqwest::Client,
    port: u16,
}

impl Api {
    async fn call(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = self
            .http
            .request(method, format!("http://127.0.0.1:{}{path}", self.port));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        if let Some(b) = body {
            req = req.json(&b);
        }
        let r = req.send().await.expect("request");
        let status = r.status();
        (status, r.json().await.unwrap_or(Value::Null))
    }

    async fn register(&self, email: &str) -> (StatusCode, Value) {
        self.call(
            Method::POST,
            "/api/auth/register",
            None,
            Some(json!({"email": email, "password": PASSWORD})),
        )
        .await
    }

    async fn login(&self, email: &str, password: &str) -> (StatusCode, Value) {
        self.call(
            Method::POST,
            "/api/auth/login",
            None,
            Some(json!({"email": email, "password": password})),
        )
        .await
    }

    async fn profile(&self, token: &str) -> (StatusCode, Value) {
        self.call(Method::GET, "/api/user/profile", Some(token), None)
            .await
    }
}

fn new_email() -> String {
    format!("acct_{}@lightning.test", Uuid::new_v4().simple())
}

/// Remove this suite's users. audit_log is append-only (and has no foreign
/// key to users), so its rows stay.
async fn delete_users(pg: &PgPool) {
    for sql in [
        "DELETE FROM accounts WHERE user_id IN (SELECT id FROM users WHERE email LIKE 'acct\\_%@lightning.test')",
        "DELETE FROM users WHERE email LIKE 'acct\\_%@lightning.test'",
    ] {
        sqlx::query(sql).execute(pg).await.expect(sql);
    }
}

#[tokio::test]
async fn account_service_endpoints() {
    let Some(pg) = db::create_pool_sized(&pg_url(), 2).await.ok() else {
        eprintln!("skip: no PG");
        return;
    };
    db::run_migrations(&pg).await.expect("migrations");
    delete_users(&pg).await;
    let port = free_port();
    let _service = spawn_service(port, "").await;
    let api = Api {
        http: reqwest::Client::new(),
        port,
    };

    // register_login_refresh
    let email = new_email();
    let (status, body) = api.register(&email).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let token = body["token"].as_str().expect("token").to_string();
    assert_eq!(body["user"]["email"], email);
    assert!(
        body["user"].get("password_hash").is_none(),
        "hash must not be exposed"
    );
    // Default shard count on both sides (the service's shard env is cleared).
    assert_eq!(
        body["counter_shard_id"],
        lightning_domain::counter_shard::owner_shard_for_user_id(
            body["user"]["id"].as_i64().unwrap()
        )
    );
    let wallet: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT asset, balance_atoms, frozen_atoms FROM accounts WHERE user_id = $1 ORDER BY asset",
    )
    .bind(body["user"]["id"].as_i64().unwrap())
    .fetch_all(&pg)
    .await
    .unwrap();
    // No spot trading: registration funds only the USDT wallet (10,000).
    assert_eq!(
        wallet,
        vec![("USDT".to_string(), 1_000_000_000_000, 0)],
        "register seeds one USDT wallet row"
    );
    assert!(
        wallet.iter().all(|(asset, _, _)| asset != "BTC"),
        "register must not seed a BTC row"
    );

    let (status, body) = api.login(&email, PASSWORD).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["token"].is_string());
    let (status, _) = api.login(&email, "wrong_password").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = api
        .call(Method::POST, "/api/auth/refresh", Some(&token), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let refreshed = body["token"].as_str().expect("refreshed token").to_string();
    assert_eq!(api.profile(&refreshed).await.0, StatusCode::OK);
    let (status, _) = api
        .call(Method::POST, "/api/auth/refresh", None, None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // duplicate_email_is_conflict
    assert_eq!(api.register(&email).await.0, StatusCode::CONFLICT);

    // profile_roundtrip
    let (status, body) = api.profile(&token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["email"], email);
    let (status, body) = api
        .call(
            Method::PATCH,
            "/api/user/profile",
            Some(&token),
            Some(json!({"full_name": "Ada Test"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["full_name"], "Ada Test");
    assert_eq!(api.profile(&token).await.1["full_name"], "Ada Test");
    let (status, body) = api.call(Method::GET, "/api/user/profile", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "Missing token");
    let (status, _) = api.profile("not-a-token").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // kyc_flow
    let kyc = |name: &'static str| {
        api.call(
            Method::POST,
            "/api/kyc",
            Some(&token),
            Some(json!({"full_name": name})),
        )
    };
    let (status, body) = kyc("   ").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "full_name required");
    let (status, body) = kyc("Ada Test").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["kyc_status"], "PENDING");
    assert_eq!(body["message"], "KYC submitted, pending review");
    let (status, body) = kyc("Ada Test").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "KYC already submitted or user not found");

    // password_change_roundtrip
    let change = |current: &'static str, new: &'static str| {
        api.call(
            Method::PATCH,
            "/api/user/password",
            Some(&token),
            Some(json!({"current_password": current, "new_password": new})),
        )
    };
    let (status, body) = change("wrong_password", "second_pw_123456").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "Current password is incorrect");
    let (status, body) = change(PASSWORD, "1234567").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "new_password must be at least 8 characters");
    let (status, body) = change(PASSWORD, "second_pw_123456").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["message"], "Password updated");
    assert_eq!(
        api.login(&email, PASSWORD).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        api.login(&email, "second_pw_123456").await.0,
        StatusCode::OK
    );

    // The admin endpoints stay on the OMS.
    let (status, _) = api
        .call(
            Method::POST,
            "/api/admin/revoke",
            None,
            Some(json!({"user_id": 1})),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Audit trail uses the same action names as the OMS.
    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT action FROM audit_log WHERE detail->>'email' = $1 ORDER BY action",
    )
    .bind(&email)
    .fetch_all(&pg)
    .await
    .unwrap();
    assert_eq!(actions, vec!["login_failed", "login_ok", "register"]);

    delete_users(&pg).await;
}

/// A revocation written to Redis elsewhere (the OMS admin endpoint) takes
/// effect here within the refresh period, and so does lifting it.
#[tokio::test]
async fn revoked_user_is_rejected() {
    let Some(pg) = db::create_pool_sized(&pg_url(), 2).await.ok() else {
        eprintln!("skip: no PG");
        return;
    };
    // DB 7: isolated from the other suites.
    let redis_url =
        std::env::var("CHAOS_REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/7".into());
    let Ok(client) = redis::Client::open(redis_url.as_str()) else {
        eprintln!("skip: no Redis");
        return;
    };
    let Ok(mut redis) = client.get_multiplexed_async_connection().await else {
        eprintln!("skip: no Redis");
        return;
    };
    db::run_migrations(&pg).await.expect("migrations");
    let port = free_port();
    let _service = spawn_service(port, &redis_url).await;
    let api = Api {
        http: reqwest::Client::new(),
        port,
    };
    let email = format!("acct_rev_{}@lightning.test", Uuid::new_v4().simple());
    let (status, body) = api.register(&email).await;
    assert_eq!(status, StatusCode::CREATED);
    let token = body["token"].as_str().unwrap().to_string();
    let user_id = body["user"]["id"].as_i64().unwrap();
    assert_eq!(api.profile(&token).await.0, StatusCode::OK);

    let wait_for_status = |want: StatusCode| {
        let (api, token) = (&api, &token);
        async move {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            loop {
                let (status, body) = api.profile(token).await;
                if status == want {
                    return body;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "profile never became {want}"
                );
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    };
    let _: () = redis::cmd("SADD")
        .arg("auth:revoked")
        .arg(user_id)
        .query_async(&mut redis)
        .await
        .unwrap();
    let body = wait_for_status(StatusCode::UNAUTHORIZED).await;
    assert_eq!(body["error"], "token revoked");
    let (status, _) = api
        .call(Method::POST, "/api/auth/refresh", Some(&token), None)
        .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "a revoked token cannot be refreshed"
    );

    let _: () = redis::cmd("SREM")
        .arg("auth:revoked")
        .arg(user_id)
        .query_async(&mut redis)
        .await
        .unwrap();
    wait_for_status(StatusCode::OK).await;

    for sql in [
        "DELETE FROM accounts WHERE user_id = $1",
        "DELETE FROM users WHERE id = $1",
    ] {
        sqlx::query(sql)
            .bind(user_id)
            .execute(&pg)
            .await
            .expect(sql);
    }
}
