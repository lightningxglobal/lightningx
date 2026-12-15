use anyhow::{Context, Result};
use lightning_domain::user::user_service::compute_api_signature;
use reqwest::RequestBuilder;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthMode {
    #[default]
    Jwt,
    Api,
}

pub enum Credentials {
    Jwt(String),
    Api { key: String, secret: String },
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
                secret: read("API_SECRET")?,
            },
        })
    }
}

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn sign(secret: &str) -> Result<(String, String)> {
    let timestamp = now()?.to_string();
    let signature = compute_api_signature(secret, &timestamp);
    Ok((timestamp, signature))
}

impl Credentials {
    pub fn ws(&self) -> Result<Value> {
        Ok(match self {
            Self::Jwt(token) => json!({"type":"auth","token":token}),
            Self::Api { key, secret } => {
                let (timestamp, signature) = sign(secret)?;
                json!({"type":"auth_key","api_key":key,"timestamp":timestamp,"signature":signature})
            }
        })
    }

    pub fn http(&self, request: RequestBuilder) -> Result<RequestBuilder> {
        Ok(match self {
            Self::Jwt(token) => request.bearer_auth(token),
            Self::Api { key, secret } => {
                let (timestamp, signature) = sign(secret)?;
                request
                    .header("X-API-KEY", key)
                    .header("X-API-TIMESTAMP", timestamp)
                    .header("X-API-SIGNATURE", signature)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_domain::user::user_service::check_api_signature;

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
        for missing in ["BOT_API_KEY", "BOT_API_SECRET"] {
            assert!(
                mode.load("BOT", |k| (k != missing).then(|| "value".into()))
                    .is_err()
            );
        }
        assert!(mode.load("BOT", |_| Some(" ".into())).is_err());
        let auth = mode
            .load("BOT", |k| {
                Some(
                    match k {
                        "BOT_API_KEY" => "id",
                        "BOT_API_SECRET" => "private",
                        _ => panic!(),
                    }
                    .into(),
                )
            })
            .unwrap();
        let ws = auth.ws().unwrap();
        assert_eq!(ws["type"], "auth_key");
        assert_eq!(ws["api_key"], "id");
        assert!(!ws.to_string().contains("private"));
        assert!(ws.get("token").is_none());
        check_api_signature(
            "private",
            ws["timestamp"].as_str().unwrap(),
            ws["signature"].as_str().unwrap(),
            now().unwrap() as i64,
        )
        .unwrap();
        let req = auth
            .http(reqwest::Client::new().get("http://localhost"))
            .unwrap()
            .build()
            .unwrap();
        let h = req.headers();
        assert_eq!(h["x-api-key"], "id");
        assert!(!h.contains_key("authorization"));
        check_api_signature(
            "private",
            h["x-api-timestamp"].to_str().unwrap(),
            h["x-api-signature"].to_str().unwrap(),
            now().unwrap() as i64,
        )
        .unwrap();
    }
}
