use super::*;
use axum::{extract::Request, middleware::Next};
use ring::digest::{SHA256, digest};
use std::collections::HashMap;

use std::sync::{
    RwLock,
    atomic::{AtomicU64, Ordering::Relaxed},
};
pub static REJECTED: AtomicU64 = AtomicU64::new(0);
pub static RELOAD_ERRORS: AtomicU64 = AtomicU64::new(0);
#[derive(Deserialize)]
#[serde(untagged)]
enum Keys {
    Single(String),
    Versions(HashMap<String, String>),
}
type Peers = HashMap<u16, Vec<(u32, ring::digest::Digest)>>;
static VERSIONS: RwLock<Option<HashMap<(u16, u32), u64>>> = RwLock::new(None);
pub fn versions() -> String {
    let mut out = String::new();
    if let Some(all) = VERSIONS.read().unwrap().as_ref() {
        for ((id, v), t) in all {
            out.push_str(&format!(
                "account_gateway_last_seen_seconds{{gateway=\"{id}\",version=\"{v}\"}} {t}\n"
            ));
        }
    }
    out
}
pub struct Trust(RwLock<Peers>);

impl Trust {
    pub fn load(host: &str) -> anyhow::Result<Self> {
        let mut peers = HashMap::new();
        if let Some(path) = std::env::var_os("ACCOUNT_GATEWAY_CONFIG") {
            let names: HashMap<u16, Keys> = serde_json::from_slice(&std::fs::read(path)?)?;
            anyhow::ensure!(!names.is_empty(), "empty gateway trust");
            let mut used = std::collections::HashSet::new();
            for (id, list) in names {
                let keys = match list {
                    Keys::Single(name) => HashMap::from([("1".into(), name)]),
                    Keys::Versions(map) => map,
                };
                anyhow::ensure!(!keys.is_empty());
                for (v, name) in keys {
                    let version = v.parse::<u32>()?;
                    anyhow::ensure!(version.to_string() == v);
                    let secret = if let Some(file) = name.strip_prefix("file:") {
                        std::fs::read_to_string(file)?.trim().to_owned()
                    } else {
                        std::env::var(name)?
                    };
                    anyhow::ensure!(
                        version > 0
                            && secret.len() == 64
                            && secret.bytes().all(|b| b.is_ascii_hexdigit())
                    );
                    let hash = digest(&SHA256, secret.as_bytes());
                    anyhow::ensure!(
                        used.insert(hash.as_ref().to_vec()),
                        "gateway secrets must differ"
                    );
                    peers
                        .entry(id)
                        .or_insert_with(Vec::new)
                        .push((version, hash));
                }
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
        Ok(Self(RwLock::new(peers)))
    }
    pub fn watch(self: &Arc<Self>, host: String) {
        if std::env::var_os("ACCOUNT_GATEWAY_CONFIG").is_none() {
            return;
        }
        let current = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                match Trust::load(&host) {
                    Ok(new) => *current.0.write().unwrap() = new.0.into_inner().unwrap(),
                    Err(_) => {
                        RELOAD_ERRORS.fetch_add(1, Relaxed);
                    }
                }
            }
        });
    }
    pub fn matches(&self, id: u16, key: &str) -> bool {
        let hash = digest(&SHA256, key.as_bytes());
        let peers = self.0.read().unwrap();
        let Some((v, _)) = peers
            .get(&id)
            .and_then(|xs| xs.iter().find(|(_, h)| h.as_ref() == hash.as_ref()))
        else {
            return false;
        };
        VERSIONS
            .write()
            .unwrap()
            .get_or_insert_with(HashMap::new)
            .insert((id, *v), chrono::Utc::now().timestamp() as u64);
        true
    }
    pub fn configured(&self) -> bool {
        !self.0.read().unwrap().is_empty()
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
        keys.next()
            .and_then(|k| k.to_str().ok())
            .is_some_and(|k| self.matches(id, k))
            && ids.next().is_none()
            && keys.next().is_none()
    }
}
pub async fn require(State(trust): State<Arc<Trust>>, mut r: Request, next: Next) -> Response {
    if trust.configured()
        && !matches!(r.uri().path(), "/health" | "/metrics")
        && !trust.accept(r.headers())
    {
        REJECTED.fetch_add(1, Relaxed);
        return StatusCode::FORBIDDEN.into_response();
    }
    r.headers_mut().remove("x-lx-credential");
    next.run(r).await
}

pub async fn progress(State(db): State<Arc<PgPool>>, req: Request, next: Next) -> Response {
    let write = req.method() != axum::http::Method::GET;
    let mut response = next.run(req).await;
    if write && response.status().is_success() {
        if let Ok(n) = sqlx::query_scalar::<_, i64>("SELECT revision FROM account_auth_head")
            .fetch_one(&*db)
            .await
        {
            response.headers_mut().insert("x-lx-auth-version", n.into());
        }
    }
    response
}

#[test]
fn overlap_config() {
    let map: HashMap<u16, Keys> =
        serde_json::from_str(r#"{"7":{"1":"V1","2":"file:/path"},"8":"V8"}"#).unwrap();
    assert!(matches!(map[&7], Keys::Versions(_)));
}
#[test]
fn distinct_gateway_credentials() {
    let mut headers = HeaderMap::new();
    let key = "a".repeat(64);
    let trust = Trust(RwLock::new(HashMap::from([(
        7,
        vec![(1, digest(&SHA256, key.as_bytes()))],
    )])));
    assert!(!trust.accept(&headers));
    headers.insert("x-lx-gateway", "8".parse().unwrap());
    headers.insert("x-lx-credential", key.parse().unwrap());
    assert!(!trust.accept(&headers));
    headers.insert("x-lx-gateway", "7".parse().unwrap());
    assert!(trust.accept(&headers));
    headers.append("x-lx-gateway", "7".parse().unwrap());
    assert!(!trust.accept(&headers));
}
