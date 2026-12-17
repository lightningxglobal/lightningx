use super::{
    Gateway,
    session_policy::{self, Credential},
};
use axum::{
    body::{Body, to_bytes},
    extract::{ConnectInfo, Request},
    http::StatusCode,
};
use chrono::{DateTime, SecondsFormat, Utc};
use data_encoding::BASE64;
use lightning_domain::user::user_service;
use ring::{digest, signature};
use std::net::{IpAddr, SocketAddr};

#[derive(Clone)]
pub(super) struct Verified(pub i64);
pub(super) struct Grant {
    pub uid: i64,
    pub expires: u64,
    pub trade: bool,
    pub scope: Vec<String>,
    pub ips: Vec<String>,
}

pub(super) fn ip(req: &Request) -> Option<IpAddr> {
    req.extensions()
        .get::<lightning_limits::Access>()
        .map(|a| a.client_ip())
        .or_else(|| {
            req.extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .map(|p| p.0.ip().to_canonical())
        })
}
fn message(stamp: &str, method: &str, path: &str, body: &[u8]) -> Vec<u8> {
    let mut bytes = format!("{stamp}\n{method}\n{path}\n").into_bytes();
    bytes.extend_from_slice(body);
    bytes
}
fn timestamp(s: &str) -> Option<i64> {
    let t = DateTime::parse_from_rfc3339(s).ok()?.to_utc();
    (t.to_rfc3339_opts(SecondsFormat::Millis, true) == s).then_some(t.timestamp_millis())
}
pub(super) struct Proof<'a> {
    pub key: &'a str,
    pub stamp: &'a str,
    pub sign: &'a str,
    pub ip: Option<IpAddr>,
}
pub(super) async fn verify(
    g: &Gateway,
    p: Proof<'_>,
    method: &str,
    path: &str,
    body: &[u8],
    scope: &str,
) -> Result<Grant, StatusCode> {
    let denied = StatusCode::UNAUTHORIZED;
    let busy = StatusCode::SERVICE_UNAVAILABLE;
    let ts = timestamp(p.stamp).ok_or(denied)?;
    if Utc::now().timestamp_millis().abs_diff(ts) > 30000
        || p.key.len() != 24
        || !p
            .key
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || p.sign.len() != 88
    {
        return Err(denied);
    }
    let sig = BASE64.decode(p.sign.as_bytes()).map_err(|_| denied)?;
    let db = g.api_keys.as_ref().ok_or(busy)?;
    let(uid,pk,scopes,ips,expires):(i64,Vec<u8>,Vec<String>,Vec<String>,i64)=sqlx::query_as(
 "SELECT trading_id,public_key,scope,ip_allowlist,floor(extract(epoch from expires_at))::bigint
 FROM account_public_keys k JOIN users u ON u.id=k.user_id WHERE (trading_id=k.user_id OR EXISTS(SELECT 1 FROM users child WHERE child.id=k.trading_id AND child.owner_id=k.user_id AND NOT child.admin_frozen)) AND key_id=$1 AND revoked_at IS NULL AND expires_at>now()
 AND NOT admin_frozen AND NOT self_frozen AND (NOT verification_required OR email_verified_at IS NOT NULL)")
 .bind(p.key).fetch_optional(db).await.map_err(|_|busy)?.ok_or(denied)?;
    let fingerprint = lightning_limits::key_id(p.key);
    if user_service::is_revoked(uid) || !session_policy::request_allowed(g, uid, &Credential::Key(fingerprint)).await?
    {
        return Err(denied);
    }
    if !ips.is_empty()
        && !ips.iter().any(|n| {
            n.parse::<ipnet::IpNet>()
                .is_ok_and(|net| p.ip.is_some_and(|ip| net.contains(&ip)))
        })
    {
        return Err(denied);
    }
    signature::UnparsedPublicKey::new(&signature::ED25519, pk)
        .verify(&message(p.stamp, method, path, body), &sig)
        .map_err(|_| denied)?;
    if !scopes.iter().any(|s| s == scope) {
        return Err(StatusCode::FORBIDDEN);
    }
    // One shared insert elects the first gateway to accept this signature.
    let hash = digest::digest(&digest::SHA256, &sig);
    let result = sqlx::query(
        "INSERT INTO account_signatures VALUES($1,now()+interval '65 seconds') ON CONFLICT DO NOTHING",
    )
    .bind(hash.as_ref())
    .execute(db)
    .await
    .map_err(|_| busy)?;
    if result.rows_affected() != 1 {
        return Err(denied);
    }
    Ok(Grant {
        uid,
        expires: expires as u64,
        trade: scopes.iter().any(|s| s == "trade"),
        scope:scopes,ips,
    })
}
pub(super) async fn authenticate(
    g: &Gateway,
    req: &mut Request,
    limit: usize,
) -> Result<(), StatusCode> {
    let names = ["x-access-key", "x-access-timestamp", "x-access-sign"];
    if !names.iter().any(|n| req.headers().contains_key(*n)) {
        return Ok(());
    }
    let denied = StatusCode::UNAUTHORIZED;
    if [
        "authorization",
        "x-api-key",
        "x-api-signature",
        "x-api-timestamp",
    ]
    .iter()
    .any(|n| req.headers().contains_key(*n))
    {
        return Err(denied);
    }
    let bytes = to_bytes(std::mem::replace(req.body_mut(), Body::empty()), limit)
        .await
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    let headers = req.headers();
    let field = |name: &str| {
        let mut values = headers.get_all(name).iter();
        let value = values.next().ok_or(denied)?.to_str().map_err(|_| denied)?;
        if values.next().is_some() {
            return Err(denied);
        }
        Ok(value)
    };
    let key = field(names[0])?;
    let method = req.method().as_str();
    let scope = match (method, req.uri().path().strip_prefix("/api/pri/v1/")) {
        (
            "GET",
            Some(
                "orders" | "balances" | "positions" | "accounts" | "trades" | "fills" | "transfers"
                | "trading-account" | "trigger-orders",
            ),
        ) => "read",
        ("POST" | "DELETE", Some("orders" | "trigger-orders")) => "trade",
        ("POST", Some("transfers")) => "transfer",
        _ => return Err(StatusCode::FORBIDDEN),
    };
    let grant = verify(
        g,
        Proof {
            key,
            stamp: field(names[1])?,
            sign: field(names[2])?,
            ip: ip(req),
        },
        method,
        req.uri().path_and_query().ok_or(denied)?.as_str(),
        &bytes,
        scope,
    )
    .await?;
    if req
        .extensions()
        .get::<lightning_limits::Access>()
        .is_some_and(|a| !a.permits(lightning_domain::counter_shard::account_owner(grant.uid), Some(&lightning_limits::key_id(key))))
    {
        return Err(StatusCode::FORBIDDEN);
    }
    req.extensions_mut().insert(Verified(grant.uid));
    for name in names {
        req.headers_mut().remove(name);
    }
    *req.body_mut() = Body::from(bytes);
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signing_bytes_preserve_query_and_body() {
        assert_eq!(
            message("stamp", "POST", "/a?z=+&a=%2B", b" { }"),
            b"stamp\nPOST\n/a?z=+&a=%2B\n { }"
        );
    }
    #[test]
    fn only_canonical_timestamps() {
        assert_eq!(timestamp("1970-01-01T00:00:01.123Z"), Some(1123));
        for bad in [
            "1970-01-01T00:00:01Z",
            "1970-01-01T00:00:01.000+00:00",
            "123",
        ] {
            assert_eq!(timestamp(bad), None)
        }
    }
}
