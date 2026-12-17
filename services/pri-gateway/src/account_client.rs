//! Only the explicitly listed account operations may reach the identity service.
use axum::{
    body::to_bytes,
    extract::{ConnectInfo, Request},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::{net::SocketAddr, time::Duration};

#[derive(Clone)]
pub(super) struct AccountClient {
    base: reqwest::Url,
    client: reqwest::Client,
    credential: Option<(u16, std::sync::Arc<arc_swap::ArcSwap<header::HeaderValue>>)>,
}

pub(super) fn customer_path(path:&str)->bool {
    (path.starts_with("auth/") || path.starts_with("user/") || path=="kyc" || path=="api-keys" || path=="subaccounts") &&
        requires_token(&format!("/api/{path}"),&Method::GET).is_some()
}

pub(super) fn requires_token(path: &str, method: &Method) -> Option<Result<bool, StatusCode>> {
    let (allowed, protected) = match path {
        "/api/subaccounts" => (method==Method::GET || method==Method::POST,true),
        "/api/api-keys" => (matches!(*method,Method::GET|Method::POST|Method::DELETE),true),
        "/api/auth/unfreeze/request" | "/api/auth/unfreeze/confirm" => (method==Method::POST,false),
        "/api/auth/freeze" | "/api/auth/email/change" => (method==Method::POST,true),
        "/api/auth/notifications"|"/api/auth/anti-phishing" => (method==Method::GET || method==Method::PUT,true),
        "/api/auth/withdrawal-addresses" => (method==Method::GET || method==Method::POST,true),
        path if path.strip_prefix("/api/auth/withdrawal-addresses/").is_some_and(|s| !s.is_empty() && s.bytes().all(|c|c.is_ascii_digit())) => (method==Method::DELETE,true),
        "/api/auth/totp/pending" => (method == Method::DELETE,true),
        "/api/auth/recovery-codes" => (method == Method::GET,true),
        "/api/auth/history" => (method == Method::GET, true),
        "/api/auth/passkeys" => (matches!(*method,Method::GET|Method::PATCH|Method::DELETE), true),
        "/api/auth/passkeys/register/start" | "/api/auth/passkeys/register/finish" => (method == Method::POST, true),
        "/api/auth/passkeys/login/start" | "/api/auth/passkeys/login/finish" |
        "/api/auth/login/mfa" | "/api/auth/google/nonce"
        | "/api/auth/google"
        | "/api/auth/password/reset/request"
        | "/api/auth/password/reset/confirm"
        | "/api/auth/login" | "/api/auth/register" => (method == Method::POST, false),
        "/api/auth/sessions" => (method == Method::GET, true),
        "/api/auth/google/password"
        | "/api/auth/google/totp/nonce"
        | "/api/auth/google/link/nonce"
        | "/api/auth/google/link"
        | "/api/auth/email/verify/send"
        | "/api/auth/email/verify/confirm"
        | "/api/auth/totp/enroll"
        | "/api/auth/totp/confirm"
        | "/api/auth/totp/disable"
        | "/api/auth/recovery-codes/regenerate"
        | "/api/auth/email/otp/send"
        | "/api/auth/logout"
        | "/api/auth/logout-all"
        | "/api/auth/sessions/revoke"
        | "/api/auth/sessions/revoke-others"
        | "/api/auth/refresh"
        | "/api/kyc" => (method == Method::POST, true),
        "/api/user/profile" => (method == Method::GET || method == Method::PATCH, true),
        "/api/user/password" => (method == Method::PATCH, true),
        _ => return None,
    };
    Some(if allowed {
        Ok(protected)
    } else {
        Err(StatusCode::METHOD_NOT_ALLOWED)
    })
}

impl AccountClient {
    pub(super) fn new(url: &str, id: u16) -> anyhow::Result<Self> {
        let base = reqwest::Url::parse(url)?;
        anyhow::ensure!(
            matches!(base.scheme(), "http" | "https")
                && base.host().is_some()
                && base.path() == "/"
                && base.username().is_empty()
                && base.password().is_none()
                && base.query().is_none()
                && base.fragment().is_none(),
            "invalid GATEWAY_ACCOUNT_URL"
        );
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()?;
        let local = base.host_str().is_some_and(|h| matches!(h,"localhost"|"[::1]") ||
            h.parse::<std::net::IpAddr>().is_ok_and(|ip|ip.is_loopback()));
        let credential=if std::env::var_os("GATEWAY_ACCOUNT_TOKEN").is_some()||std::env::var_os("GATEWAY_ACCOUNT_TOKEN_FILE").is_some(){
            fn load()->anyhow::Result<header::HeaderValue>{
                let mut value=header::HeaderValue::from_str(&lightning_authorization::credentials()?)?;
                value.set_sensitive(true);
                Ok(value)
            }
            let active=std::sync::Arc::new(arc_swap::ArcSwap::from_pointee(load()?));
            if std::env::var_os("GATEWAY_ACCOUNT_TOKEN_FILE").is_some(){
                let cell=active.clone();
                tokio::spawn(async move{
                    loop{
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        match load(){Ok(x)=>cell.store(std::sync::Arc::new(x)),Err(_)=>tracing::warn!("invalid gateway credential reload")}
                    }
                });
            }
            Some((id,active))
        }else{None};
        anyhow::ensure!(local || (base.scheme()=="https" && credential.is_some()), "remote account requires HTTPS and GATEWAY_ACCOUNT_TOKEN");
        Ok(Self { base, client, credential })
    }

    pub(super) fn rpc_credential(&self)->anyhow::Result<String>{
        let (_,value)=self.credential.as_ref().ok_or_else(||anyhow::anyhow!("gateway credential missing"))?;
        Ok(value.load().to_str()?.to_owned())
    }
    pub(super) async fn forward(&self, request: Request) -> Result<Response, StatusCode> {
        let (parts, body) = request.into_parts();
        let mut url = self.base.clone();
        url.set_path(parts.uri.path());
        url.set_query(parts.uri.query());
        let mut call = self.client.request(parts.method, url);
        if let Some((id, secret)) = &self.credential {
            call = call.header("x-lx-gateway",id.to_string()).header("x-lx-credential",secret.load().as_ref().clone());
        }
        for key in [
            "authorization",
            "content-type",
            "idempotency-key",
            "user-agent",
            "x-device-id",
        ] {
            if let Some(value) = parts.headers.get(key) {
                call = call.header(key, value);
            }
        }
        let ip = parts
            .extensions
            .get::<lightning_limits::Access>()
            .map(|a| a.client_ip())
            .or_else(|| {
                parts
                    .extensions
                    .get::<ConnectInfo<SocketAddr>>()
                    .map(|p| p.0.ip().to_canonical())
            });
        if let Some(ip) = ip {
            call = call.header("x-real-ip", ip.to_string());
        }
        let body = to_bytes(body, 1 << 20)
            .await
            .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
        let response = call.body(body).send().await.map_err(|e| {
            if e.is_timeout() {
                StatusCode::GATEWAY_TIMEOUT
            } else {
                StatusCode::BAD_GATEWAY
            }
        })?;
        if response.status().is_redirection() {
            return Err(StatusCode::BAD_GATEWAY);
        }
        // Only identity-service mutations reach this path. Avoid a stale read
        // immediately after issuing a credential. Never retry a committed write.
        if let (Some(live),Some(target))=(super::session_policy::LIVE.get(),response.headers().get("x-lx-auth-version").and_then(|v|v.to_str().ok()?.parse::<i64>().ok())){
            if live.state.load().version<target{
                live.wake.notify_one();
                let _=tokio::time::timeout(Duration::from_millis(300),async{
                    while live.state.load().version<target{tokio::time::sleep(Duration::from_millis(2)).await;}
                }).await;
            }
        }
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response
            .bytes()
            .await
            .map_err(|_| StatusCode::BAD_GATEWAY)?;
        let mut result = (status, bytes).into_response();
        for name in [header::CONTENT_TYPE, header::RETRY_AFTER] {
            if let Some(value) = headers.get(&name) {
                result.headers_mut().insert(name, value.clone());
            }
        }
        result.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
        Ok(result)
    }
}

#[test]
fn admin_paths_are_explicit_and_internal(){
 for path in ["users/3/status","users/3/accounts","accounts/7","system-accounts","insurance-ledger","commission-balances","fund-requests"] {
    assert!(admin_path(path,&Method::GET));
    assert!(!customer_path(path));
 }
 for path in ["users/0/freeze","users/../freeze","users/3/delete","users/3/status","auth/login","users/3/status/.."]{
    assert!(!admin_path(path,&Method::POST));
 }
 assert!(admin_path("users/3/kyc",&Method::POST));
 assert!(admin_path("users/3/freeze",&Method::POST));
 assert!(!admin_path("users/3/freeze",&Method::GET));
}

pub(super) fn admin_path(path:&str,method:&Method)->bool{
 let id=|s:&str|s.bytes().all(|b|b.is_ascii_digit()) && s.parse::<i64>().is_ok_and(|n|n>0);
 let parts:Vec<_>=path.split('/').collect();
 match parts.as_slice(){
 ["users",uid,"mail"]=>id(uid)&&method==Method::GET,
 ["mail",nid,"retry"]=>id(nid)&&method==Method::POST,
 ["maintenance"]=>matches!(*method,Method::GET|Method::POST),
 ["retention","run"]=>method==Method::POST,
 ["accounts",uid,"tier"]=>id(uid)&&method==Method::GET,
 ["accounts",uid,"tier","pin"|"unpin"]=>id(uid)&&method==Method::POST,
 ["users",uid,"accounts"|"status"] | ["accounts",uid]=> id(uid)&&method==Method::GET,
 ["users",uid,"kyc"|"freeze"]=> id(uid)&&method==Method::POST,
 ["system-accounts"]=> matches!(*method,Method::GET|Method::POST),
 ["insurance-ledger"|"fund-requests"|"commission-balances"]=>method==Method::GET,
 _=>false
 }
}

#[test]
fn google_password_requires_session() {
    assert!(matches!(requires_token("/api/auth/google/password", &Method::POST), Some(Ok(true))));
}

#[test]
fn google_totp_nonce_requires_session() {
    assert!(matches!(requires_token("/api/auth/google/totp/nonce", &Method::POST), Some(Ok(true))));
}
