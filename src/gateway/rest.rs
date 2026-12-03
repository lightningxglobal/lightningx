use std::net::SocketAddr;
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use hyper_util::client::legacy::{Client, connect::HttpConnector};
use hyper_util::rt::TokioExecutor;

use crate::transport::oms_link::OmsShardMap;
use crate::user_service;

const MAX_BODY: usize = 1 << 20;

#[derive(Clone)]
pub(super) struct RestRouter {
    shards: OmsShardMap,
    backends: Vec<SocketAddr>,
    http: Client<HttpConnector, Body>,
}

impl RestRouter {
    pub fn new(shards: OmsShardMap, backends: Vec<SocketAddr>) -> Self {
        Self {
            shards,
            backends,
            http: Client::builder(TokioExecutor::new()).build_http(),
        }
    }

    fn owner(&self, uid: i64) -> Result<usize, StatusCode> {
        self.shards
            .owner(uid)
            .map(usize::from)
            .map_err(|_| StatusCode::BAD_REQUEST)
    }

    async fn send(
        &self,
        shard: usize,
        mut request: Request,
        path_and_query: &str,
    ) -> Result<Response, StatusCode> {
        let Some(address) = self.backends.get(shard) else {
            return Err(StatusCode::BAD_GATEWAY);
        };
        let uri = format!("http://{address}{path_and_query}")
            .parse::<Uri>()
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        *request.uri_mut() = uri;
        request.headers_mut().remove(header::HOST);
        strip_connection_headers(request.headers_mut());

        let mut response =
            tokio::time::timeout(Duration::from_secs(12), self.http.request(request))
                .await
                .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
                .map_err(|error| {
                    tracing::warn!(%error, shard, "OMS REST route failed");
                    StatusCode::BAD_GATEWAY
                })?;
        strip_connection_headers(response.headers_mut());
        Ok(response.map(Body::new))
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

async fn forward_request(router: RestRouter, request: Request) -> Result<Response, StatusCode> {
    let path = request.uri().path().to_owned();
    let origin = request
        .uri()
        .path_and_query()
        .ok_or(StatusCode::BAD_REQUEST)?
        .as_str()
        .to_owned();
    let (parts, body) = request.into_parts();
    let service_token = bearer(&parts.headers);
    let (shard, body) = match path.as_str() {
        "/api/deposit/credit" | "/api/admin/force-close" => {
            let token_var = if path == "/api/deposit/credit" {
                "EXCHANGE_DEPOSIT_TOKEN"
            } else {
                "EXCHANGE_ADMIN_TOKEN"
            };
            require_service_token(service_token, token_var)?;
            let bytes = to_bytes(body, MAX_BODY)
                .await
                .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
            let json: serde_json::Value =
                serde_json::from_slice(&bytes).map_err(|_| StatusCode::BAD_REQUEST)?;
            let uid = json["user_id"].as_i64().ok_or(StatusCode::BAD_REQUEST)?;
            (router.owner(uid)?, Body::from(bytes))
        }
        "/api/auth/login"
        | "/api/auth/register"
        | "/api/auth/refresh"
        | "/api/admin/revoke"
        | "/api/admin/unrevoke"
        | "/api/admin/config"
        | "/api/tickers"
        | "/api/klines"
        | "/api/funding" => (0, body),
        "/api/debug/mark-price" if std::env::var("TEST_ENDPOINTS").as_deref() == Ok("1") => {
            let bytes = to_bytes(body, MAX_BODY)
                .await
                .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
            let mut response = None;
            for shard in 0..router.backends.len() {
                let mut call = Request::new(Body::from(bytes.clone()));
                *call.method_mut() = parts.method.clone();
                *call.headers_mut() = parts.headers.clone();
                let result = router.send(shard, call, &origin).await?;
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
            let mut internal = Request::new(Body::empty());
            if let Some(auth) = parts.headers.get(header::AUTHORIZATION) {
                internal
                    .headers_mut()
                    .insert(header::AUTHORIZATION, auth.clone());
            }
            let response = router
                .send(0, internal, &format!("/internal/withdrawal-owner/{id}"))
                .await?;
            if !response.status().is_success() {
                return Ok(response);
            }
            let bytes = to_bytes(response.into_body(), MAX_BODY)
                .await
                .map_err(|_| StatusCode::BAD_GATEWAY)?;
            let uid = serde_json::from_slice::<i64>(&bytes).map_err(|_| StatusCode::BAD_GATEWAY)?;
            (router.owner(uid)?, body)
        }
        "/api/accounts"
        | "/api/balances"
        | "/api/orders"
        | "/api/trades"
        | "/api/positions"
        | "/api/withdrawals"
        | "/api/trigger-orders"
        | "/api/test-funds"
        | "/api/robot-funds"
        | "/api/user/password"
        | "/api/user/profile"
        | "/api/kyc" => (router.owner(authenticated_user(service_token)?)?, body),
        path if path.starts_with("/api/orders/") || path.starts_with("/api/trigger-orders/") => {
            (router.owner(authenticated_user(service_token)?)?, body)
        }
        _ => return Err(StatusCode::NOT_FOUND),
    };
    router
        .send(shard, Request::from_parts(parts, body), &origin)
        .await
}

fn require_service_token(token: Option<&str>, var: &str) -> Result<(), StatusCode> {
    let expected = std::env::var(var).map_err(|_| StatusCode::FORBIDDEN)?;
    if expected.len() < 32 || token != Some(expected.as_str()) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(())
}

fn authenticated_user(token: Option<&str>) -> Result<i64, StatusCode> {
    let claims = user_service::verify_token(token.ok_or(StatusCode::UNAUTHORIZED)?)
        .map_err(|_| StatusCode::UNAUTHORIZED)?;
    if user_service::is_revoked(claims.sub) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(claims.sub)
}

fn strip_connection_headers(headers: &mut HeaderMap) {
    let connected: Vec<_> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|header| header.to_str().ok())
        .flat_map(|header| header.split(','))
        .filter_map(|name| header::HeaderName::from_bytes(name.trim().as_bytes()).ok())
        .collect();
    for name in connected {
        if name != header::AUTHORIZATION {
            headers.remove(name);
        }
    }
    for name in [
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ] {
        headers.remove(name);
    }
}
