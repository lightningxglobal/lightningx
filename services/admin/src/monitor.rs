use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn probes_only_publish_allowlisted_details() {
        assert!(decode("account", json!({"status":"ok","service":"query-service"})).is_err());
        let sample = decode(
            "oms",
            json!({"status":"ok","service":"oms","marks_fresh":false,"shard":2,"secret":"hidden"}),
        )
        .unwrap();
        assert_eq!(sample["status"], "degraded");
        assert_eq!(sample["details"]["shard"], "2");
        assert!(!sample.to_string().contains("hidden"));
        assert!(decode("query", json!({})).is_err());
    }
    #[test]
    fn failures_do_not_make_cached_data_current() {
        let old =
            json!({"status":"ok","checked_at":"2026-01-01T00:00:00Z","details":{"shard":"1"}});
        let stale = failed("timeout", &old);
        assert_eq!(stale["status"], "down");
        assert_eq!(stale["details"]["last_success"], old["checked_at"]);
        assert_eq!(
            failed("unreachable", &stale)["details"]["last_success"],
            old["checked_at"]
        );
    }
}

use chrono::Utc;
use std::{collections::BTreeMap, time::Duration};
use tokio::sync::RwLock;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Endpoint {
    id: String,
    service: String,
    addr: Option<String>,
    token_env: Option<String>,
    shard: Option<u16>,
}

type Sample = std::result::Result<Value, &'static str>;
#[derive(Clone, Default)]
pub struct Cache(
    Arc<RwLock<BTreeMap<String, Value>>>,
    BTreeMap<u16, Arc<oms::Peer>>,
);

impl Cache {
    pub fn oms(&self, shard: u16) -> Result<&oms::Peer> {
        self.1
            .get(&shard)
            .map(Arc::as_ref)
            .ok_or(Error::Unavailable)
    }
    pub async fn start() -> anyhow::Result<Self> {
        let mut cache = Self::default();
        let Ok(file) = env::var("ADMIN_INSTANCES") else {
            return Ok(cache);
        };
        let endpoints: Vec<Endpoint> = serde_json::from_slice(&std::fs::read(file)?)?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(2))
            .build()?;
        for endpoint in endpoints {
            let Endpoint {
                id,
                service,
                addr,
                token_env,
                shard,
            } = endpoint;
            anyhow::ensure!(
                !id.is_empty() && !service.is_empty() && !cache.0.read().await.contains_key(&id),
                "invalid instance ID"
            );
            cache.0.write().await.insert(id.clone(),json!({"id":id,"name":format!("{service} · {id}"),"configured":addr.is_some(),"readonly":true,"state":"unknown"}));
            let Some(addr) = addr else { continue };
            let address = lightning_catalog::internal_addr(&addr)?;
            let (path, authenticated) = match service.as_str() {
                "account" | "query" | "pri-gateway" | "pub-gateway" => ("health", false),
                "oms" => ("mgmt/v1/health", true),
                "oms-catalog" | "liquidator" => ("mgmt/v1/catalog/status", true),
                "public-catalog" => ("internal/v1/catalog/status", false),
                "pg-writer" => ("mgmt/v1/matching-events", true),
                "lightning-data" => ("api/instruments", false),
                _ => anyhow::bail!("unsupported probe {service}"),
            };
            let secret = token_env.map(env::var).transpose()?;
            anyhow::ensure!(
                authenticated == secret.is_some() && secret.as_ref().is_none_or(|v| !v.is_empty()),
                "invalid probe credential for {id}"
            );
            if let Some(number) = shard {
                anyhow::ensure!(service == "oms", "only OMS can own a shard");
                let peer = oms::Peer {
                    address,
                    client: client.clone(),
                    token: secret.clone().unwrap(),
                };
                anyhow::ensure!(
                    cache.1.insert(number, Arc::new(peer)).is_none(),
                    "duplicate OMS shard"
                );
            }
            let url = format!("http://{address}/{path}");
            let client = client.clone();
            let store = cache.0.clone();
            tokio::spawn(async move {
                loop {
                    let mut request = client.get(&url);
                    if let Some(token) = &secret {
                        request = request.bearer_auth(token)
                    }
                    let sample = probe(request, &service).await;
                    {
                        let mut items = store.write().await;
                        let Some(item) = items.get_mut(&id) else {
                            return;
                        };
                        let mut health = sample.unwrap_or_else(|e| failed(e, &item["health"]));
                        health["checked_at"] = json!(Utc::now());
                        health["source"] = json!(service);
                        item["state"] = json!(if health["status"] == "ok" {
                            "readonly"
                        } else {
                            "unknown"
                        });
                        item["health"] = health;
                    }
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            });
        }
        Ok(cache)
    }

    pub async fn items(&self) -> Vec<Value> {
        let mut items: Vec<_> = self.0.read().await.values().cloned().collect();
        for item in &mut items {
            if let Some(t) = item["health"]["checked_at"]
                .as_str()
                .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                && (Utc::now() - t.to_utc()).num_seconds() > 15
            {
                item["health"]["status"] = json!("unknown");
                item["health"]["reasons"] = json!(["stale"]);
                item["state"] = json!("unknown");
            }
        }
        items
    }
}

async fn probe(req: reqwest::RequestBuilder, service: &str) -> Sample {
    let res = req.send().await.map_err(|e| {
        if e.is_timeout() {
            "timeout"
        } else {
            "unreachable"
        }
    })?;
    match res.status().as_u16() {
        200 => {}
        401 | 403 => return Err("unauthorized"),
        404 => return Err("not_supported"),
        _ => return Err("bad_response"),
    }
    let v = if service == "pri-gateway" {
        Value::String(res.text().await.map_err(|_| "bad_response")?)
    } else {
        res.json().await.map_err(|_| "bad_response")?
    };
    decode(service, v)
}

fn decode(service: &str, v: Value) -> Sample {
    let mut details = json!({});
    let mut reasons = Vec::new();
    let data = match service {
        "pri-gateway" if v == "ok" => &v,
        "lightning-data" if v.is_array() => {
            details["instruments"] = json!(v.as_array().unwrap().len().to_string());
            &v
        }
        "pg-writer" if v["enabled"].is_boolean() => &v,
        "oms-catalog" | "public-catalog" | "liquidator" => {
            let c = v.get("sdk").unwrap_or(&v);
            if !c["applied_version"].is_number() {
                return Err("bad_response");
            }
            if c["redpanda_connected"] == false {
                reasons.push("catalog disconnected")
            }
            if c["pending_updates"].as_u64().unwrap_or_default() > 0 {
                reasons.push("catalog behind")
            }
            c
        }
        "account" | "query" | "oms" | "pub-gateway" if v["status"] == "ok" => {
            let expected = match service {
                "account" => "account-service",
                "query" => "query-service",
                "pub-gateway" => "market-data-gateway",
                _ => "oms",
            };
            if v["service"] != expected {
                return Err("bad_response");
            }
            if v["marks_fresh"] == false {
                reasons.push("marks stale")
            }
            &v
        }
        _ => return Err("bad_response"),
    };
    for field in [
        "shard",
        "marks_fresh",
        "applied_version",
        "target_version",
        "pending_updates",
        "redpanda_connected",
        "enabled",
        "queued",
        "delivered",
        "skipped",
        "dropped",
        "trading_version",
        "public_version",
    ] {
        if let Some(value) = data.get(field).or_else(|| v.get(field))
            && (value.is_boolean() || value.is_number())
        {
            details[field] = json!(value.to_string());
        }
    }
    Ok(
        json!({"status":if reasons.is_empty(){"ok"}else{"degraded"},"details":details,"reasons":reasons}),
    )
}
fn failed(reason: &str, previous: &Value) -> Value {
    let mut details = previous["details"].clone();
    if details.is_null() {
        details = json!({})
    }
    if previous["probe_error"].is_null() && previous["checked_at"].is_string() {
        details["last_success"] = previous["checked_at"].clone()
    }
    json!({"status":if matches!(reason,"unreachable"|"timeout"){"down"}else{"unknown"},"probe_error":reason,"reasons":[reason],"details":details})
}

pub async fn list(State(app): State<App>, headers: HeaderMap) -> Result<Json<Value>> {
    auth::session(&app, &headers, false)
        .await?
        .require("state.read")?;
    Ok(Json(json!({"subsystems":app.monitor.items().await})))
}
