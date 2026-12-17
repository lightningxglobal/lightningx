use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use tokio::sync::oneshot;

use super::account_client::{self, AccountClient};
use super::mgmt_client::{self, MgmtClient};
use super::{Command, Gateway, RestPending};
use lightning_domain::user::user_service;
use lightning_transport::gateway_link::oms_link::{FrameKind, RequestRoute};
use lightning_transport::gateway_link::oms_rpc::{
    Principal, packet_into_response, request_into_packet,
};

const MAX_BODY: usize = 1 << 20;

#[derive(Clone)]
pub(super) struct RestRouter {
    gateway: Arc<Gateway>,
    shard_count: u16,
    mgmt: Option<Arc<MgmtClient>>,
    account: Option<AccountClient>,
}

struct PendingRequest<'a> {
    gateway: &'a Gateway,
    connection_id: u64,
}

impl Drop for PendingRequest<'_> {
    fn drop(&mut self) {
        self.gateway.pending_rest.remove(&self.connection_id);
    }
}

impl RestRouter {
    pub fn new(gateway: Arc<Gateway>, shard_count: u16, mgmt: Option<Arc<MgmtClient>>, account: Option<AccountClient>) -> Self {
        Self {
            gateway,
            shard_count,
            mgmt,
            account,
        }
    }

    fn owner(&self, uid: i64) -> Result<u16, StatusCode> {
        self.gateway
            .shards
            .owner(uid)
            .map_err(|_| StatusCode::BAD_REQUEST)
    }

    async fn send(
        &self,
        shard: u16,
        uid: Option<i64>,
        principal: Principal,
        request: Request,
        path_and_query: &str,
    ) -> Result<Response, StatusCode> {
        let payload = request_into_packet(request, path_and_query, principal)
            .await
            .ok_or(StatusCode::PAYLOAD_TOO_LARGE)?;
        let connection = self
            .gateway
            .next_connection
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let id = self.gateway.id;
        let epoch = self.gateway.epoch;
        let route = match uid {
            Some(user_id) => RequestRoute::new(id, epoch, connection, 1, user_id),
            None => RequestRoute::service(id, epoch, connection),
        }
        .map_err(|_| StatusCode::BAD_REQUEST)?;

        let (reply, response) = oneshot::channel();
        self.gateway
            .pending_rest
            .insert(connection, RestPending { route, reply });
        let _guard = PendingRequest {
            gateway: &self.gateway,
            connection_id: connection,
        };
        self.gateway
            .commands
            .push(Command {
                shard,
                kind: FrameKind::RestRequest,
                route,
                payload,
                trace_id: 0,
            })
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let packet = tokio::time::timeout(Duration::from_secs(12), response)
            .await
            .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
            .map_err(|_| StatusCode::BAD_GATEWAY)?;
        packet_into_response(&packet).ok_or(StatusCode::BAD_GATEWAY)
    }
}

pub(super) async fn forward(State(router): State<RestRouter>, request: Request) -> Response {
    match forward_request(router, request).await {
        Ok(response) => response,
        Err(status) => status.into_response(),
    }
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

const API_HEADERS: [&str; 3] = ["x-api-key", "x-api-timestamp", "x-api-signature"];

fn signed_order_read(method: &axum::http::Method, headers: &HeaderMap) -> bool {
    method == axum::http::Method::GET
        && !headers.contains_key(header::AUTHORIZATION)
        && API_HEADERS.iter().all(|name| {
            headers
                .get(*name)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| !v.is_empty())
        })
}

// Translate customer paths before passing the unchanged query to the OMS.
fn customer_uri(uri: &axum::http::Uri) -> Result<axum::http::Uri, StatusCode> {
    let prefix = "/api/pri/v1/";
    let path = uri
        .path()
        .strip_prefix(prefix)
        .ok_or(StatusCode::NOT_FOUND)?;
    if !matches!(
        path,
        "accounts" | "test-coins"
            | "balances"
            | "orders"
            | "fills"
            | "trades"
            | "positions"
            | "withdrawals"
            | "trigger-orders"
            | "transfers" | "trading-account"
    ) && !account_client::customer_path(path) {
        return Err(StatusCode::NOT_FOUND);
    }
    let target = uri
        .path_and_query()
        .ok_or(StatusCode::BAD_REQUEST)?
        .as_str();
    target
        .replacen(prefix, "/api/", 1)
        .parse()
        .map_err(|_| StatusCode::BAD_REQUEST)
}

async fn forward_request(router: RestRouter, mut request: Request) -> Result<Response, StatusCode> {
    if request.uri().path()=="/internal/v1/authorization/metrics" && request.method()==axum::http::Method::GET {
        require_service_token(bearer(request.headers()),"ACCOUNT_ADMIN_TOKEN")?;
        let live=super::session_policy::LIVE.get().ok_or(StatusCode::NOT_FOUND)?;
        let s=live.state.load();
        use std::sync::atomic::Ordering::Relaxed;
        return Ok(format!("gateway_auth_revision {}
gateway_auth_age_seconds {}
gateway_auth_gaps_total {}
gateway_auth_batches_total {}
gateway_auth_targets {}
gateway_auth_changes_total {}
gateway_auth_connected {}
gateway_auth_last_change_ms {}
",s.version,s.age(),live.gaps.load(Relaxed),live.received.load(Relaxed),live.target_count(),live.changes.load(Relaxed),u8::from(live.connected()),s.lag_ms).into_response())
    }
    super::signed::authenticate(&router.gateway,&mut request,MAX_BODY).await?;
    if let Some(path)=request.uri().path().strip_prefix("/internal/v1/account/") {
        if !account_client::admin_path(path,request.method()){return Err(StatusCode::NOT_FOUND)}
        let h=request.headers();
        if h.get_all("authorization").iter().count()!=1 || API_HEADERS.iter().any(|k|h.contains_key(*k)){
            return Err(StatusCode::FORBIDDEN)
        }
        require_service_token(bearer(h),"ACCOUNT_ADMIN_TOKEN")?;
        return router.account.as_ref().ok_or(StatusCode::SERVICE_UNAVAILABLE)?.forward(request).await
    }
    let uri = request.uri();
    *request.uri_mut() = if let Some(path) = uri.path().strip_prefix("/internal/v1/") {
        if !matches!(
            path,
            "funding" | "deposit/credit" | "admin/force-close" | "admin/cancel-all" | "admin/account-control" | "admin/revoke"
                | "admin/unrevoke" | "admin/config" | "debug/mark-price"
                | "test-funds" | "robot-funds"
        ) && !(path.starts_with("withdrawals/") && path.ends_with("/status")) {
            return Err(StatusCode::NOT_FOUND);
        }
        uri.path_and_query().ok_or(StatusCode::BAD_REQUEST)?.as_str()
            .replacen("/internal/v1/", "/api/", 1)
            .parse().map_err(|_| StatusCode::BAD_REQUEST)?
    } else {
        customer_uri(uri)?
    };
    let path = request.uri().path().to_owned();
    if let Some(protected) = account_client::requires_token(&path, request.method()) {
        if protected? {
            let claims = authenticated_user(&router.gateway,bearer(request.headers()),false).await?;
            if !lightning_limits::customer(request.extensions(), request.headers(), lightning_domain::counter_shard::account_owner(claims.sub)) {
                return Err(StatusCode::FORBIDDEN);
            }
        }
        return router.account.as_ref().ok_or(StatusCode::SERVICE_UNAVAILABLE)?.forward(request).await;
    }
    // Transfers go to the management port over HTTP, never over Aeron.
    if matches!(path.as_str(), "/api/transfers" | "/api/trading-account") {
        return Ok(mgmt_client::forward(&router.gateway, router.mgmt.as_deref(), request).await);
    }
    let origin = request
        .uri()
        .path_and_query()
        .ok_or(StatusCode::BAD_REQUEST)?
        .as_str()
        .to_owned();
    let (mut parts, body) = request.into_parts();
    let service_token = bearer(&parts.headers);
    let (shard, uid, principal, body) = match path.as_str() {
        "/api/deposit/credit" | "/api/admin/force-close" | "/api/admin/cancel-all" | "/api/admin/account-control" => {
            let (token_var, principal) = if path == "/api/deposit/credit" {
                ("EXCHANGE_DEPOSIT_TOKEN", Principal::DepositWatcher)
            } else {
                ("EXCHANGE_ADMIN_TOKEN", Principal::Admin)
            };
            require_service_token(service_token, token_var)?;
            let bytes = to_bytes(body, MAX_BODY)
                .await
                .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
            let json: serde_json::Value =
                serde_json::from_slice(&bytes).map_err(|_| StatusCode::BAD_REQUEST)?;
            let uid = json["user_id"].as_i64().ok_or(StatusCode::BAD_REQUEST)?;
            (router.owner(uid)?, Some(uid), principal, Body::from(bytes))
        }
        "/api/funding" => (0, None, Principal::Public, body),
        "/api/admin/revoke" | "/api/admin/unrevoke" | "/api/admin/config" => {
            require_service_token(service_token, "EXCHANGE_ADMIN_TOKEN")?;
            (0, None, Principal::Admin, body)
        }
        "/api/debug/mark-price" if std::env::var("TEST_ENDPOINTS").as_deref() == Ok("1") => {
            let bytes = to_bytes(body, MAX_BODY)
                .await
                .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
            let mut response = None;
            for shard in 0..router.shard_count {
                let mut call = Request::new(Body::from(bytes.clone()));
                *call.method_mut() = parts.method.clone();
                *call.headers_mut() = parts.headers.clone();
                let result = router
                    .send(shard, None, Principal::Public, call, &origin)
                    .await?;
                if !result.status().is_success() {
                    return Ok(result);
                }
                response = Some(result);
            }
            return response.ok_or(StatusCode::BAD_GATEWAY);
        }
        path if path.starts_with("/api/withdrawals/") && path.ends_with("/status") => {
            require_service_token(service_token, "EXCHANGE_DEPOSIT_TOKEN")?;
            let id = path
                .trim_start_matches("/api/withdrawals/")
                .trim_end_matches("/status")
                .parse::<i64>()
                .map_err(|_| StatusCode::BAD_REQUEST)?;
            let internal = Request::new(Body::empty());
            let response = router
                .send(
                    0,
                    None,
                    Principal::DepositWatcher,
                    internal,
                    &format!("/internal/withdrawal-owner/{id}"),
                )
                .await?;
            if !response.status().is_success() {
                return Ok(response);
            }
            let bytes = to_bytes(response.into_body(), MAX_BODY)
                .await
                .map_err(|_| StatusCode::BAD_GATEWAY)?;
            let uid = serde_json::from_slice::<i64>(&bytes).map_err(|_| StatusCode::BAD_GATEWAY)?;
            (
                router.owner(uid)?,
                Some(uid),
                Principal::DepositWatcher,
                body,
            )
        }
        "/api/orders" if signed_order_read(&parts.method, &parts.headers) => {
            let sub = customer(&router.gateway, &parts.headers,false).await?;
            if !lightning_limits::customer(&parts.extensions, &parts.headers, lightning_domain::counter_shard::account_owner(sub)) {
                return Err(StatusCode::FORBIDDEN);
            }
            for name in API_HEADERS {
                parts.headers.remove(name);
            }
            // Only the verified user ID is used by the OMS for this request.
            let claims = user_service::Claims {
                sub,
                email: String::new(),
                exp: 0,
            };
            (router.owner(sub)?, Some(sub), Principal::User(claims), body)
        }
        "/api/accounts"
        | "/api/balances"
        | "/api/orders"
        | "/api/fills"
        | "/api/trades"
        | "/api/positions"
        | "/api/withdrawals"
        | "/api/trigger-orders"
        | "/api/test-coins"
        | "/api/test-funds"
        | "/api/robot-funds" => {
            let claims = match parts.extensions.get::<super::signed::Verified>() {
                Some(id)=>user_service::Claims{sub:id.0,email:String::new(),exp:0},
                None=>authenticated_user(&router.gateway,service_token,parts.method!=axum::http::Method::GET).await?,
            };
            (
                router.owner(claims.sub)?,
                Some(claims.sub),
                Principal::User(claims),
                body,
            )
        }
        _ => return Err(StatusCode::NOT_FOUND),
    };
    if let Principal::User(ref claims)=principal
        && matches!(path.as_str(),"/api/withdrawals"|"/api/test-funds"|"/api/robot-funds") && lightning_domain::counter_shard::account_owner(claims.sub)!=claims.sub {
        return Err(StatusCode::FORBIDDEN)
    }
    if let Principal::User(ref claims) = principal
        && !lightning_limits::customer(&parts.extensions, &parts.headers, lightning_domain::counter_shard::account_owner(claims.sub))
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let body = if parts.method == axum::http::Method::POST && path == "/api/orders" {
        let bytes = to_bytes(body, MAX_BODY).await.map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
        if router.gateway.admission.load().as_ref().is_some_and(|gate| gate.json(&bytes, false)) {
            let reason = lightning_model::OrderReason::InstrumentNotTrading.name();
            return Ok((StatusCode::BAD_REQUEST, axum::Json(serde_json::json!({
                "error": reason, "reason": reason
            }))).into_response());
        }
        Body::from(bytes)
    } else { body };
    router
        .send(
            shard,
            uid,
            principal,
            Request::from_parts(parts, body),
            &origin,
        )
        .await
}

fn require_service_token(token: Option<&str>, var: &str) -> Result<(), StatusCode> {
    let expected = std::env::var(var).map_err(|_| StatusCode::FORBIDDEN)?;
    if expected.len() < 32 || token != Some(expected.as_str()) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(())
}

/// The customer behind a bearer token or, when no Authorization header is
/// sent, behind `X-API-KEY` (signed with `X-API-TIMESTAMP` +
/// `X-API-SIGNATURE` when both are sent), as the OMS REST API does.
pub(super) async fn customer(gateway: &Gateway, headers: &HeaderMap,write:bool) -> Result<i64, StatusCode> {
    if headers.contains_key(header::AUTHORIZATION) {
        return authenticated_user(gateway,bearer(headers),write).await.map(|claims| claims.sub);
    }
    let header = |name| headers.get(name).and_then(|value| value.to_str().ok());
    let key = header("X-API-KEY").ok_or(StatusCode::UNAUTHORIZED)?;
    let user = super::api_key_user(
        gateway,
        key,
        header("X-API-TIMESTAMP"),
        header("X-API-SIGNATURE"),
    )
    .await
    .filter(|&user| user > 0 && !user_service::is_revoked(user))
    .ok_or(StatusCode::UNAUTHORIZED)?;
    if !super::session_policy::request_allowed(gateway,user,&super::Credential::Key(lightning_limits::key_id(key))).await? {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(user)
}

async fn authenticated_user(gateway:&Gateway,token: Option<&str>,write:bool) -> Result<user_service::Claims, StatusCode> {
    let session = user_service::verify_session(token.ok_or(StatusCode::UNAUTHORIZED)?)
        .map_err(|_| StatusCode::UNAUTHORIZED)?;
    if write && session.read_only{return Err(StatusCode::FORBIDDEN)}
    let claims=session.claims;
    let credential=session.sid.map_or(super::Credential::Legacy,super::Credential::Session);
    if user_service::is_revoked(claims.sub) || !super::session_policy::request_allowed(gateway,claims.sub,&credential).await? {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(claims)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossbeam_queue::ArrayQueue;
    use dashmap::DashMap;
    use lightning_transport::gateway_link::oms_link::OmsShardMap;
    use lightning_transport::gateway_link::oms_rpc::packet_into_request;
    use std::sync::atomic::AtomicU64;

    const SHARDS: u16 = 4;
    const USER: i64 = 7;

    fn rest_router() -> RestRouter {
        let gateway = Arc::new(Gateway {
            id: 1,
            epoch: 1,
            shards: OmsShardMap::new(SHARDS).unwrap(),
            next_connection: AtomicU64::new(1),
            commands: ArrayQueue::new(8),
            connections: DashMap::new(),
            subscriptions: Default::default(),
            pending_rest: DashMap::new(),
            api_keys: None,
            admission: Default::default(),
        });
        RestRouter::new(gateway, SHARDS, None, None)
    }

    fn request(method: &str, uri: &str) -> Request {
        let token = user_service::refresh_token(&user_service::Claims {
            sub: USER,
            email: String::new(),
            exp: 0,
        })
        .unwrap();
        Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap()
    }

    #[tokio::test]
    async fn identity_requests_never_enter_the_oms_queue() {
        let router = rest_router();
        for (method, path) in [
            ("POST", "subaccounts"), ("GET","subaccounts"),
            ("POST", "api-keys"), ("GET","api-keys"), ("DELETE","api-keys?key_id=key"),
            ("POST", "auth/register"), ("POST", "auth/login"), ("POST", "auth/refresh"),
            ("GET", "user/profile"), ("PATCH", "user/profile"), ("PATCH", "user/password"),
            ("POST", "kyc"),
            ("POST", "auth/unfreeze/request"),
            ("POST", "auth/unfreeze/confirm"),
            ("POST", "auth/freeze"),
            ("POST", "auth/email/change"),
            ("GET", "auth/notifications"),
            ("PUT", "auth/notifications"),
            ("GET", "auth/anti-phishing"),
            ("PUT", "auth/anti-phishing"),
            ("GET", "auth/withdrawal-addresses"),
            ("POST", "auth/withdrawal-addresses"),
            ("DELETE", "auth/withdrawal-addresses/17"),
            ("POST", "auth/login/mfa"),
            ("POST", "auth/totp/enroll"),
            ("POST", "auth/totp/confirm"),
            ("POST", "auth/totp/disable"),
            ("DELETE", "auth/totp/pending"),
            ("GET", "auth/recovery-codes"),
            ("POST", "auth/recovery-codes/regenerate"),
            ("POST", "auth/email/otp/send"),
            ("POST", "auth/google/nonce"),
            ("POST", "auth/google"),
            ("POST", "auth/password/reset/request"),
            ("POST", "auth/password/reset/confirm"),
            ("POST", "auth/google/link/nonce"),
            ("POST", "auth/google/link"),
            ("POST", "auth/email/verify/send"),
            ("POST", "auth/email/verify/confirm"),

        ] {
            let uri = format!("/api/pri/v1/{path}");
            let result = tokio::time::timeout(
                Duration::from_millis(250),
                forward_request(router.clone(), request(method, &uri)),
            ).await;
            assert!(router.gateway.commands.is_empty(), "{uri} reached OMS");
            assert_eq!(result.unwrap().unwrap_err(), StatusCode::SERVICE_UNAVAILABLE);
        }
        let anonymous = Request::builder().uri("/api/pri/v1/user/profile").body(Body::empty()).unwrap();
        assert_eq!(forward_request(router.clone(), anonymous).await.unwrap_err(), StatusCode::UNAUTHORIZED);
        assert_eq!(forward_request(router, request("GET", "/api/pri/v1/auth/register")).await.unwrap_err(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[test]
    fn private_prefix_preserves_query_and_excludes_control_routes() {
        let uri = "/api/pri/v1/orders?status=open&limit=50".parse().unwrap();
        assert_eq!(
            customer_uri(&uri).unwrap().to_string(),
            "/api/orders?status=open&limit=50"
        );
        assert!(customer_uri(&"/api/pri/v2/orders".parse().unwrap()).is_err());
        assert!(customer_uri(&"/api/pri/v1/history/orders".parse().unwrap()).is_err());
        for path in [
            "admin/config",
            "deposit/credit",
            "debug/mark-price",
            "robot-funds",
            "withdrawals/42/status",
            "tickers",
        ] {
            assert!(customer_uri(&format!("/api/pri/v1/{path}").parse().unwrap()).is_err());
        }
    }

    #[test]
    fn signed_order_reads_require_all_headers_and_never_override_authorization() {
        let mut req = Request::builder()
            .uri("/api/orders")
            .header("x-api-key", "id")
            .header("x-api-timestamp", "123")
            .header("x-api-signature", "signed")
            .body(Body::empty())
            .unwrap();
        assert!(signed_order_read(req.method(), req.headers()));
        assert!(!signed_order_read(
            &axum::http::Method::DELETE,
            req.headers()
        ));
        for key in ["x-api-key", "x-api-timestamp", "x-api-signature"] {
            let mut headers = req.headers().clone();
            headers.remove(key);
            assert!(!signed_order_read(req.method(), &headers));
            headers.insert(key, header::HeaderValue::from_static(""));
            assert!(!signed_order_read(req.method(), &headers));
        }
        req.headers_mut().insert(
            header::AUTHORIZATION,
            header::HeaderValue::from_static("invalid"),
        );
        assert!(!signed_order_read(req.method(), req.headers()));
    }

    /// The old path-parameter order routes are not forwarded to any OMS.
    #[tokio::test]
    async fn order_path_params_are_not_forwarded() {
        let router = rest_router();
        for (method, uri) in [
            ("GET", "/api/orders"),
            ("GET", "/api/pri/orders"),
            ("GET", "/api/pri/v2/orders"),
            ("GET", "/api/pri/v1/orders/5"),
            ("GET", "/api/pri/v1/admin/config"),
            ("GET", "/api/pri/v1/funding"),
            ("GET", "/api/orders/5"),
            ("DELETE", "/api/orders/5"),
            ("DELETE", "/api/trigger-orders/5"),
            ("GET", "/api/trigger-orders/5"),
        ] {
            let result = forward_request(router.clone(), request(method, uri)).await;
            assert_eq!(result.err(), Some(StatusCode::NOT_FOUND), "{method} {uri}");
            assert!(
                router.gateway.commands.is_empty(),
                "{method} {uri} reached an OMS"
            );
        }
    }

    /// The query-parameter routes go to the caller's owning shard with the
    /// query string intact.
    #[tokio::test]
    async fn order_query_routes_go_to_the_owner_shard() {
        let owner = OmsShardMap::new(SHARDS).unwrap().owner(USER).unwrap();
        for (method, uri) in [
            ("GET", "/api/orders?order_id=5"),
            ("GET", "/api/fills?order_id=5"),
            ("GET", "/api/trades"),
            ("DELETE", "/api/orders?order_id=5"),
            ("DELETE", "/api/orders"),
            ("GET", "/api/orders?status=untriggered"),
            ("POST", "/api/trigger-orders"),
        ] {
            let router = rest_router();
            let task = tokio::spawn(forward_request(router.clone(), request(method, &uri.replacen("/api/", "/api/pri/v1/", 1))));
            let command = loop {
                if let Some(command) = router.gateway.commands.pop() {
                    break command;
                }
                tokio::task::yield_now().await;
            };
            task.abort();
            assert_eq!(command.shard, owner, "{method} {uri}");
            let (forwarded, _) = packet_into_request(&command.payload).unwrap();
            assert_eq!(forwarded.method().as_str(), method);
            assert_eq!(forwarded.uri().to_string(), uri);
        }
    }

    /// A DELETE /api/orders body reaches the owner OMS unchanged, so the
    /// OMS can refuse it (400) instead of seeing a bare "cancel all".
    #[tokio::test]
    async fn delete_orders_body_is_forwarded_for_the_oms_to_refuse() {
        let router = rest_router();
        let mut req = request("DELETE", "/api/pri/v1/orders");
        *req.body_mut() = Body::from(r#"{"order_id":"5"}"#);
        let task = tokio::spawn(forward_request(router.clone(), req));
        let command = loop {
            if let Some(command) = router.gateway.commands.pop() {
                break command;
            }
            tokio::task::yield_now().await;
        };
        task.abort();
        let (forwarded, _) = packet_into_request(&command.payload).unwrap();
        let body = to_bytes(forwarded.into_body(), MAX_BODY).await.unwrap();
        assert_eq!(&body[..], br#"{"order_id":"5"}"#);
    }
}
