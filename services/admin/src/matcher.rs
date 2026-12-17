use super::*;
use axum::http::Method;
use operations::{Command, Destination};
use std::collections::BTreeMap;
use tokio::sync::RwLock;

pub struct Pair {
    pub dest: Destination,
    status: Arc<RwLock<Value>>,
}

fn label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
        && !matches!(s, "." | "..")
}

pub fn configure() -> anyhow::Result<BTreeMap<String, Pair>> {
    let mut pairs = BTreeMap::new();
    let config: BTreeMap<String, String> =
        serde_json::from_str(&env::var("ADMIN_MATCHERS").unwrap_or_else(|_| "{}".into()))?;
    for (id, prefix) in config {
        anyhow::ensure!(
            label(&id) && prefix.starts_with("MATCHER_"),
            "invalid matcher configuration"
        );
        let dest = Destination::configured(&prefix, "console")?
            .ok_or_else(|| anyhow::anyhow!("missing matcher address"))?;
        anyhow::ensure!(dest.local_controller(), "local matcher controller required");
        let status = Arc::new(RwLock::new(Value::Null));
        let request = dest.request(Method::GET, "status");
        let cache = status.clone();
        tokio::spawn(async move {
            loop {
                let data = async {
                    request
                        .try_clone()?
                        .send()
                        .await
                        .ok()?
                        .error_for_status()
                        .ok()?
                        .json::<Value>()
                        .await
                        .ok()
                }
                .await;
                *cache.write().await = json!({"checked_at":chrono::Utc::now(),"data":data});
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            }
        });
        pairs.insert(id, Pair { dest, status });
    }
    Ok(pairs)
}

pub async fn list(State(app): State<App>, headers: HeaderMap) -> Result<Json<Value>> {
    let actor = auth::session(&app, &headers, false).await?;
    actor.require("matcher.read")?;
    let mut items = vec![];
    for (id, pair) in &app.pairs {
        let mut item = pair.status.read().await.clone();
        item["id"] = json!(id);
        items.push(item);
    }
    let recent=sqlx::query_scalar::<_,Value>("SELECT jsonb_build_object('id', operation_id, 'target',target, 'state',state, 'at',created_at,'receipt',receipt) FROM admin_operations WHERE target LIKE 'matchers/%' AND (operator=$1 OR $2) ORDER BY created_at DESC LIMIT 50")
        .bind(actor.name.clone()).bind(actor.require("audit.read").is_ok()).fetch_all(&app.db).await?;
    Ok(Json(json!({"items":items,"recent":recent})))
}

pub fn target(path: &str, cmd: &Command) -> Result<String> {
    let parts = path.split('/').collect::<Vec<_>>();
    let ["matchers", pair, action @ ("role" | "upgrade")] = parts.as_slice() else {
        return Err(Error::Invalid);
    };
    let slot = cmd.body["slot"].as_str().ok_or(Error::Invalid)?;
    let release = cmd.body["version"].as_str().unwrap_or("");
    if !label(pair)
        || !matches!(slot, "a" | "b")
        || cmd.version < 0
        || (if *action == "upgrade" {
            !label(release)
        } else {
            !release.is_empty()
        })
    {
        return Err(Error::Invalid);
    }
    Ok(format!("{path}/{slot}/{}/{release}", cmd.version))
}

pub async fn execute(
    app: &App,
    target: &str,
    id: &str,
    submit: bool,
) -> (&'static str, Option<Value>) {
    let parts = target.split('/').collect::<Vec<_>>();
    let ["matchers", pair, action, slot, epoch, version] = parts.as_slice() else {
        return ("unknown", None);
    };
    let Some(pair) = app.pairs.get(*pair) else {
        return ("unknown", None);
    };
    let req = if submit {
        pair.dest
            .request(Method::POST, action)
            .json(&json!({"id":id,"slot":slot,"epoch":epoch,"version":version}))
    } else {
        pair.dest.request(Method::GET, &format!("operations/{id}"))
    };
    if let Ok(r) = req.send().await
        && r.status().is_success()
        && let Ok(v) = r.json::<Value>().await
        && v["id"] == id
        && v["action"] == *action
        && v["slot"] == *slot
        && v["epoch"] == *epoch
        && v["version"] == *version
    {
        let state = match v["result"].as_str() {
            Some("applied") => "applied",
            Some("failed") => "failed",
            _ => "unknown",
        };
        return (state, Some(v));
    }
    ("unknown", None)
}

#[test]
fn receipts_bind_epoch_slot_and_release() {
    let mut cmd = Command {
        reason: "maintenance".into(),
        ticket: String::new(),
        version: 3,
        body: json!({"slot":"b","version":"v2"}),
    };
    assert_eq!(
        target("matchers/btc/upgrade", &cmd).unwrap(),
        "matchers/btc/upgrade/b/3/v2"
    );
    cmd.body["version"] = json!("/tmp/arbitrary");
    assert!(target("matchers/btc/upgrade", &cmd).is_err());
    assert!(target("matchers/btc/takeover", &cmd).is_err());
}
