use super::*;
use axum::{extract::Request, middleware::Next};
use ring::digest::{SHA256, digest};
use std::collections::HashMap;

pub struct Trust(HashMap<u16, ring::digest::Digest>);

impl Trust {
    pub fn load(host: &str) -> anyhow::Result<Self> {
        let mut peers = HashMap::new();
        if let Some(path) = std::env::var_os("ACCOUNT_GATEWAY_CONFIG") {
            let names: HashMap<u16, String> = serde_json::from_slice(&std::fs::read(path)?)?;
            anyhow::ensure!(!names.is_empty(), "empty gateway trust");
            for (id, name) in names {
                let secret = std::env::var(name)?;
                anyhow::ensure!(
                    secret.len() == 64 && secret.bytes().all(|c| c.is_ascii_hexdigit()),
                    "expected 32-byte hex gateway secret"
                );
                let hash = digest(&SHA256, secret.as_bytes());
                anyhow::ensure!(
                    !peers
                        .values()
                        .any(|v: &ring::digest::Digest| v.as_ref() == hash.as_ref()),
                    "gateway secrets must differ"
                );
                peers.insert(id, hash);
            }
        } else {
            anyhow::ensure!(
                host.parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
                    && matches!(
                        std::env::var("EXCHANGE_ENV").as_deref(),
                        Ok("development" | "test")
                    ),
                "ACCOUNT_GATEWAY_CONFIG required outside explicit local development"
            );
        }
        Ok(Self(peers))
    }
    fn accept(&self, h: &HeaderMap) -> bool {
        let mut ids = h.get_all("x-lx-gateway").iter();
        let mut keys = h.get_all("x-lx-credential").iter();
        let Some(id) = ids
            .next()
            .and_then(|s| s.to_str().ok()?.parse::<u16>().ok())
        else {
            return false;
        };
        let (Some(expected), Some(key)) = (self.0.get(&id), keys.next()) else {
            return false;
        };
        ids.next().is_none()
            && keys.next().is_none()
            && digest(&SHA256, key.as_bytes()).as_ref() == expected.as_ref()
    }
}
pub async fn require(State(trust): State<Arc<Trust>>, mut r: Request, next: Next) -> Response {
    if !trust.0.is_empty()
        && !matches!(r.uri().path(), "/health" | "/metrics")
        && !trust.accept(r.headers())
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    r.headers_mut().remove("x-lx-credential");
    next.run(r).await
}

#[test]
fn distinct_gateway_credentials() {
    let mut headers = HeaderMap::new();
    let key = "a".repeat(64);
    let trust = Trust(HashMap::from([(7, digest(&SHA256, key.as_bytes()))]));
    assert!(!trust.accept(&headers));
    headers.insert("x-lx-gateway", "8".parse().unwrap());
    headers.insert("x-lx-credential", key.parse().unwrap());
    assert!(!trust.accept(&headers));
    headers.insert("x-lx-gateway", "7".parse().unwrap());
    assert!(trust.accept(&headers));
    headers.append("x-lx-gateway", "7".parse().unwrap());
    assert!(!trust.accept(&headers));
}
