//! Forwards the customer transfer routes to the owning OMS shard's HTTP
//! management port. Transfers are not hot-path traffic and never use Aeron.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Result, bail};
use axum::Json;
use axum::body::to_bytes;
use axum::extract::{Query, Request};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use super::{Gateway, LOG_TARGET};

const TIMEOUT: Duration = Duration::from_secs(5);
/// Same floor as the OMS management port applies to `OMS_MGMT_TOKEN`.
const MIN_TOKEN_LEN: usize = 32;
const MAX_BODY: usize = 64 * 1024;

pub(super) struct MgmtClient {
    http: reqwest::Client,
    /// `http://host:port` of each shard's management port, indexed by shard.
    targets: Vec<String>,
    token: String,
}

impl MgmtClient {
    /// `None` when `GATEWAY_OMS_MGMT_TARGETS` is unset: the transfer routes
    /// then answer 503. A malformed setting is a startup error.
    pub(super) fn from_env(shard_count: u16) -> Result<Option<Self>> {
        let Ok(targets) = std::env::var("GATEWAY_OMS_MGMT_TARGETS") else {
            return Ok(None);
        };
        let token = std::env::var("OMS_MGMT_TOKEN").unwrap_or_default();
        Self::new(&targets, token, shard_count).map(Some)
    }

    /// `targets` is a comma-separated `host:port` list; entry i is shard i.
    fn new(targets: &str, token: String, shard_count: u16) -> Result<Self> {
        let mut urls = Vec::new();
        for target in targets.split(',').map(str::trim) {
            if target.is_empty() || target.contains(['/', '?', '#', '@', ' ']) {
                bail!("GATEWAY_OMS_MGMT_TARGETS entries must be host:port, got {target:?}");
            }
            urls.push(format!("http://{target}"));
        }
        if urls.len() != usize::from(shard_count) {
            bail!(
                "GATEWAY_OMS_MGMT_TARGETS lists {} targets but OMS_SHARD_COUNT is {shard_count}",
                urls.len()
            );
        }
        if token.len() < MIN_TOKEN_LEN {
            bail!("OMS_MGMT_TOKEN must be at least {MIN_TOKEN_LEN} characters");
        }
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(TIMEOUT)
            .build()?;
        Ok(Self {
            http,
            targets: urls,
            token,
        })
    }
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

/// Serves `/api/transfers` (GET, POST) and `/api/trading-account` (GET).
/// The user comes only from the customer's credential; any `user_id` in the
/// body or query is dropped. Only the three management routes can be called,
/// and only numbers from the customer reach the management URL.
pub(super) async fn forward(
    gateway: &Gateway,
    client: Option<&MgmtClient>,
    request: Request,
) -> Response {
    let Some(client) = client else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "transfers are not enabled on this gateway",
        );
    };
    let (parts, body) = request.into_parts();
    let user = if let Some(id)=parts.extensions.get::<super::signed::Verified>() {id.0} else {match super::rest::customer(gateway, &parts.headers,parts.method==Method::POST).await {
        Ok(user) => user,
        Err(status) => return status.into_response(),
    }};
    if !lightning_limits::customer(&parts.extensions, &parts.headers, lightning_domain::counter_shard::account_owner(user)) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(shard) = gateway.shards.owner(user) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let base = &client.targets[usize::from(shard)];
    let call = match (&parts.method, parts.uri.path()) {
        (&Method::POST, "/api/transfers") => {
            let Ok(bytes) = to_bytes(body, MAX_BODY).await else {
                return StatusCode::PAYLOAD_TOO_LARGE.into_response();
            };
            let Ok(body) = serde_json::from_slice::<Value>(&bytes) else {
                return error(StatusCode::BAD_REQUEST, "body must be JSON");
            };
            // Customers send `amount` as a decimal string only; the
            // management port keeps taking atoms.
            let amount_atoms = body["amount"]
                .as_str()
                .and_then(|s| lightning_domain::money::AmountAtoms::from_decimal_str(s).ok())
                .map(|a| a.atoms())
                .filter(|&atoms| atoms > 0);
            let Some(amount_atoms) = amount_atoms else {
                return error(StatusCode::BAD_REQUEST, "invalid_amount");
            };
            client
                .http
                .post(format!("{base}/mgmt/v1/transfers"))
                .json(&json!({
                    "user_id": user,
                    "direction": body["direction"],
                    "amount_atoms": amount_atoms,
                    "client_transfer_id": body["client_transfer_id"],
                }))
        }
        (&Method::GET, "/api/transfers") => {
            let Ok(Query(query)) = Query::<HashMap<String, String>>::try_from_uri(&parts.uri)
            else {
                return error(StatusCode::BAD_REQUEST, "invalid query");
            };
            let call = client
                .http
                .get(format!("{base}/mgmt/v1/transfers"))
                .query(&[("user_id", user)]);
            // An empty `limit=` means the default, like an absent one.
            let limit = query.get("limit").filter(|limit| !limit.is_empty());
            match limit.map(|limit| limit.parse::<i64>()) {
                None => call,
                Some(Ok(limit)) => call.query(&[("limit", limit)]),
                Some(Err(_)) => return error(StatusCode::BAD_REQUEST, "limit must be an integer"),
            }
        }
        (&Method::GET, "/api/trading-account") => client
            .http
            .get(format!("{base}/mgmt/v1/trading-account"))
            .query(&[("user_id", user)]),
        _ => return StatusCode::METHOD_NOT_ALLOWED.into_response(),
    };
    send(call.bearer_auth(&client.token), shard).await
}

/// Returns the management reply as-is, except that a 401 (the gateway's
/// token is wrong), a 421 (the target list is not in shard order) and a
/// transport failure or timeout become 502.
async fn send(call: reqwest::RequestBuilder, shard: u16) -> Response {
    let unavailable = || error(StatusCode::BAD_GATEWAY, "OMS management port unavailable");
    let reply = match call.send().await {
        Ok(reply) => reply,
        Err(error) => {
            tracing::warn!(target: LOG_TARGET, shard, %error, "OMS management call failed");
            return unavailable();
        }
    };
    let status = reply.status();
    if status == StatusCode::UNAUTHORIZED {
        tracing::error!(target: LOG_TARGET, shard, "OMS management port rejected OMS_MGMT_TOKEN");
        return unavailable();
    }
    if status == StatusCode::MISDIRECTED_REQUEST {
        tracing::error!(target: LOG_TARGET, shard, "GATEWAY_OMS_MGMT_TARGETS is not in shard order");
        return unavailable();
    }
    let content_type = reply.headers().get(header::CONTENT_TYPE).cloned();
    let bytes = match reply.bytes().await {
        Ok(bytes) => bytes,
        Err(error) => {
            tracing::warn!(target: LOG_TARGET, shard, %error, "OMS management reply failed");
            return unavailable();
        }
    };
    let mut response = (status, bytes).into_response();
    if let Some(content_type) = content_type {
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, content_type);
    }
    response
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU64;
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::body::Body;
    use axum::http::HeaderMap;
    use axum::routing::any;
    use crossbeam_queue::ArrayQueue;
    use dashmap::DashMap;
    use lightning_domain::user::user_service;
    use lightning_transport::gateway_link::oms_link::OmsShardMap;

    use super::*;

    const TOKEN: &str = "gateway-test-mgmt-token-0123456789abcdef";

    /// What a fake management port saw: path and query, Authorization, body.
    type Seen = Arc<Mutex<Vec<(String, String, Value)>>>;

    /// A management port on 127.0.0.1 that records each call and answers
    /// `reply_status` with `{"shard": shard}`.
    async fn fake_mgmt(shard: u16, reply_status: StatusCode) -> (String, Seen) {
        let seen = Seen::default();
        let recorded = seen.clone();
        let app = Router::new().route(
            "/*path",
            any(move |headers: HeaderMap, request: Request| {
                let recorded = recorded.clone();
                async move {
                    let uri = request.uri().to_string();
                    let auth = headers
                        .get(header::AUTHORIZATION)
                        .map(|v| v.to_str().unwrap().to_owned())
                        .unwrap_or_default();
                    let bytes = to_bytes(request.into_body(), MAX_BODY).await.unwrap();
                    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                    recorded.lock().unwrap().push((uri, auth, body));
                    (reply_status, Json(json!({"shard": shard})))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move { axum::serve(listener, app).await });
        (addr, seen)
    }

    fn gateway(shard_count: u16) -> Gateway {
        Gateway {
            id: 1,
            epoch: 1,
            shards: OmsShardMap::new(shard_count).unwrap(),
            next_connection: AtomicU64::new(1),
            commands: ArrayQueue::new(1),
            connections: DashMap::new(),
            subscriptions: Default::default(),
            pending_rest: DashMap::new(),
            api_keys: None,
            admission: Default::default(),
        }
    }

    fn jwt(user: i64) -> String {
        user_service::refresh_token(&user_service::Claims {
            sub: user,
            email: format!("user-{user}@test.invalid"),
            exp: 4_000_000_000,
        })
        .unwrap()
    }

    fn request(method: Method, uri: &str, user: Option<i64>, body: Option<Value>) -> Request {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(user) = user {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {}", jwt(user)));
        }
        let body = body.map_or_else(Body::empty, |body| Body::from(body.to_string()));
        builder.body(body).unwrap()
    }

    async fn body_json(response: Response) -> Value {
        let bytes = to_bytes(response.into_body(), MAX_BODY).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn routes_to_the_owning_shard() {
        let (addr0, seen0) = fake_mgmt(0, StatusCode::OK).await;
        let (addr1, seen1) = fake_mgmt(1, StatusCode::OK).await;
        let client = MgmtClient::new(&format!("{addr0}, {addr1}"), TOKEN.into(), 2).unwrap();
        let gateway = gateway(2);

        for (user, shard) in [(4, 0), (5, 1)] {
            let response = forward(
                &gateway,
                Some(&client),
                request(Method::GET, "/api/trading-account", Some(user), None),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(body_json(response).await, json!({"shard": shard}));
        }
        let anonymous = request(Method::GET, "/api/trading-account", None, None);
        let response = forward(&gateway, Some(&client), anonymous).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let seen0 = seen0.lock().unwrap().clone();
        let seen1 = seen1.lock().unwrap().clone();
        assert_eq!(seen0.len(), 1, "an anonymous call must not reach OMS");
        assert_eq!(seen0[0].0, "/mgmt/v1/trading-account?user_id=4");
        assert_eq!(seen0[0].1, format!("Bearer {TOKEN}"));
        assert_eq!(seen1.len(), 1);
        assert_eq!(seen1[0].0, "/mgmt/v1/trading-account?user_id=5");
    }

    #[tokio::test]
    async fn passes_user_id_from_the_token_not_from_the_body() {
        let (addr, seen) = fake_mgmt(0, StatusCode::OK).await;
        let client = MgmtClient::new(&addr, TOKEN.into(), 1).unwrap();
        let gateway = gateway(1);

        let forged = json!({
            "user_id": 6,
            "direction": "to_trading",
            "amount": "0.000001",
            "client_transfer_id": "t-1",
        });
        let response = forward(
            &gateway,
            Some(&client),
            request(Method::POST, "/api/transfers", Some(5), Some(forged)),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let response = forward(
            &gateway,
            Some(&client),
            request(
                Method::GET,
                "/api/transfers?user_id=6&limit=10",
                Some(5),
                None,
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);

        let injected = "/api/transfers?limit=1%26user_id%3D6";
        let response = forward(
            &gateway,
            Some(&client),
            request(Method::GET, injected, Some(5), None),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let response = forward(
            &gateway,
            Some(&client),
            request(Method::GET, "/api/transfers?limit=", Some(5), None),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);

        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[2].0, "/mgmt/v1/transfers?user_id=5");
        assert_eq!(seen[0].0, "/mgmt/v1/transfers");
        assert_eq!(
            seen[0].2,
            json!({
                "user_id": 5,
                "direction": "to_trading",
                "amount_atoms": 100,
                "client_transfer_id": "t-1",
            })
        );
        assert_eq!(seen[1].0, "/mgmt/v1/transfers?user_id=5&limit=10");
    }

    /// Transfer amounts are decimal strings only: a JSON number (or a
    /// missing, zero or malformed amount) is a 400 that never reaches OMS.
    #[tokio::test]
    async fn transfer_rejects_json_numbers() {
        let (addr, seen) = fake_mgmt(0, StatusCode::OK).await;
        let client = MgmtClient::new(&addr, TOKEN.into(), 1).unwrap();
        let gateway = gateway(1);
        for amount in [json!(100), json!(1.5), json!("0"), json!("1x"), Value::Null] {
            let body =
                json!({"direction": "to_trading", "amount": amount, "client_transfer_id": "t-1"});
            let response = forward(
                &gateway,
                Some(&client),
                request(Method::POST, "/api/transfers", Some(5), Some(body)),
            )
            .await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{amount}");
            assert_eq!(
                body_json(response).await,
                json!({"error": "invalid_amount"})
            );
        }
        assert!(seen.lock().unwrap().is_empty(), "nothing reached OMS");
    }

    #[tokio::test]
    async fn unreachable_target_is_502() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        drop(listener);
        let client = MgmtClient::new(&addr, TOKEN.into(), 1).unwrap();

        let response = forward(
            &gateway(1),
            Some(&client),
            request(Method::GET, "/api/trading-account", Some(5), None),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    }

    #[tokio::test]
    async fn management_401_is_502_without_the_token() {
        let (addr, _) = fake_mgmt(0, StatusCode::UNAUTHORIZED).await;
        let client = MgmtClient::new(&addr, TOKEN.into(), 1).unwrap();

        let response = forward(
            &gateway(1),
            Some(&client),
            request(Method::GET, "/api/transfers", Some(5), None),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        let headers = format!("{:?}", response.headers());
        let body = body_json(response).await.to_string();
        assert!(!headers.contains(TOKEN) && !body.contains(TOKEN));
    }

    #[tokio::test]
    async fn management_421_is_502() {
        let (addr, seen) = fake_mgmt(0, StatusCode::MISDIRECTED_REQUEST).await;
        let client = MgmtClient::new(&addr, TOKEN.into(), 1).unwrap();

        let response = forward(
            &gateway(1),
            Some(&client),
            request(Method::GET, "/api/trading-account", Some(5), None),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn unconfigured_routes_are_503() {
        let response = forward(
            &gateway(1),
            None,
            request(Method::GET, "/api/trading-account", Some(5), None),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[test]
    fn targets_must_match_the_shard_count() {
        assert!(MgmtClient::new("127.0.0.1:1", TOKEN.into(), 2).is_err());
        assert!(MgmtClient::new("127.0.0.1:1,127.0.0.1:2", TOKEN.into(), 2).is_ok());
        assert!(MgmtClient::new("127.0.0.1:1/x", TOKEN.into(), 1).is_err());
        assert!(MgmtClient::new("127.0.0.1:1", "short".into(), 1).is_err());
    }
}
