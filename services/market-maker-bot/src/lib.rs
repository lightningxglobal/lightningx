use anyhow::{Context, Result};
use ring::signature::Ed25519KeyPair;
use data_encoding::BASE64;
use reqwest::RequestBuilder;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicI64, Ordering};

#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthMode {
    #[default]
    Jwt,
    Api,
}

pub enum Credentials {
    Jwt(String),
    Api { key: String, signer: Ed25519KeyPair },
}

impl AuthMode {
    pub fn from_env(&self, prefix: &str) -> Result<Credentials> {
        self.load(prefix, |name| std::env::var(name).ok())
    }

    fn load(&self, prefix: &str, get: impl Fn(&str) -> Option<String>) -> Result<Credentials> {
        let read = |suffix: &str| {
            let name = format!("{prefix}_{suffix}");
            get(&name)
                .filter(|v| !v.trim().is_empty())
                .with_context(|| format!("missing {name}"))
        };
        Ok(match self {
            Self::Jwt => Credentials::Jwt(read("TOKEN")?),
            Self::Api => Credentials::Api {
                key: read("API_KEY")?,
                signer: Ed25519KeyPair::from_seed_unchecked(
                    &BASE64.decode(read("API_PRIVATE_KEY")?.as_bytes())?
                ).map_err(|_| anyhow::anyhow!("expected a Base64 Ed25519 seed (32 bytes)"))?,
            },
        })
    }
}

// Concurrent logins with the same key and timestamp would produce identical signatures.
fn sign(signer: &Ed25519KeyPair, method: &str, target: &str, body: &[u8]) -> Result<(String, String)> {
    static LAST: AtomicI64 = AtomicI64::new(0);
    let now = chrono::Utc::now().timestamp_millis();
    let prev = LAST.try_update(Ordering::Relaxed, Ordering::Relaxed, |last| {
        Some(now.max(last + 1))
    }).unwrap();
    let timestamp = chrono::DateTime::from_timestamp_millis(now.max(prev + 1))
        .context("invalid signing time")?.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let mut bytes = format!("{timestamp}\n{method}\n{target}\n").into_bytes();
    bytes.extend_from_slice(body);
    Ok((timestamp, BASE64.encode(signer.sign(&bytes).as_ref())))
}

impl Credentials {
    pub fn ws(&self) -> Result<Value> {
        Ok(match self {
            Self::Jwt(token) => json!({"type":"auth","token":token}),
            Self::Api { key, signer } => {
                let (timestamp, signature) = sign(signer, "GET", "/api/pri/v1/ws", b"")?;
                json!({"op":"login","api_key":key,"timestamp":timestamp,"sign":signature})
            }
        })
    }

    pub fn http(&self, request: RequestBuilder) -> Result<RequestBuilder> {
        Ok(match self {
            Self::Jwt(token) => request.bearer_auth(token),
            Self::Api { key, signer } => {
                let req = request.try_clone().context("cannot sign streaming body")?.build()?;
                let body = match req.body() {
                    Some(b) => b.as_bytes().context("cannot sign streaming body")?,
                    None => &[],
                };
                let mut target = req.url().path().to_owned();
                if let Some(q) = req.url().query() { target.push('?'); target.push_str(q); }
                let (timestamp, signature) = sign(signer, req.method().as_str(), &target, body)?;
                request.header("X-Access-Key", key)
                    .header("X-Access-Timestamp", timestamp)
                    .header("X-Access-Sign", signature)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{KeyPair, UnparsedPublicKey, ED25519, Ed25519KeyPair};

    #[test]
    fn jwt_is_default_and_exclusive() {
        let auth = AuthMode::default()
            .load("BOT", |k| {
                assert_eq!(k, "BOT_TOKEN");
                Some("jwt".into())
            })
            .unwrap();
        assert_eq!(auth.ws().unwrap(), json!({"type":"auth","token":"jwt"}));
        let req = auth
            .http(reqwest::Client::new().get("http://localhost"))
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(req.headers()["authorization"], "Bearer jwt");
        assert!(!req.headers().contains_key("x-api-key"));
    }

    #[test]
    fn api_requires_both_credentials_and_signs_each_transport() {
        let mode: AuthMode = serde_json::from_str(r#""api""#).unwrap();
        let seed = [19;32];
        let pair = Ed25519KeyPair::from_seed_unchecked(&seed).unwrap();
        let auth = mode.load("BOT", |name| match name {
            "BOT_API_KEY" => Some("ab".repeat(12)),
            "BOT_API_PRIVATE_KEY" => Some(data_encoding::BASE64.encode(&seed)),
            _ => None,
        }).unwrap();
        assert!(mode.load("BOT", |_| Some("legacy".into())).is_err());
        let public = UnparsedPublicKey::new(&ED25519, pair.public_key());
        let verify = |timestamp:&str, target:&str, sig:&str| {
            let bytes = data_encoding::BASE64.decode(sig.as_bytes()).unwrap();
            public.verify(format!("{timestamp}\n{target}").as_bytes(), &bytes).unwrap();
        };
        let ws = auth.ws().unwrap();
        assert_eq!(ws["op"], "login");
        verify(ws["timestamp"].as_str().unwrap(), "GET\n/api/pri/v1/ws\n", ws["sign"].as_str().unwrap());
        let req = auth.http(reqwest::Client::new().post("http://localhost/api/pri/v1/orders?q=a%20b").body("payload")).unwrap().build().unwrap();
        let h = req.headers();
        assert_eq!(h["x-access-key"], "ab".repeat(12));
        verify(h["x-access-timestamp"].to_str().unwrap(), "POST\n/api/pri/v1/orders?q=a%20b\npayload",h["x-access-sign"].to_str().unwrap());
    }
}
