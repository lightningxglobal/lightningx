use super::*;
use axum::http::Method;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_account_routes_with_canonical_ids() {
        assert_eq!(
            permission(&Method::GET, "accounts/42/tier"),
            Some("risk.read")
        );
        assert_eq!(
            permission(&Method::POST, "users/42/freeze"),
            Some("user.freeze")
        );
        assert_eq!(
            permission(&Method::POST, "users/42/unfreeze"),
            Some("user.unfreeze")
        );
        assert_eq!(permission(&Method::POST, "users/42/kyc"), Some("user.kyc"));
        for invalid in [
            "users/0/status",
            "users/../accounts",
            "accounts/2/password",
            "users/1/mail/retry",
            "users/1/../../secret",
            "accounts/1?other",
        ] {
            assert!(permission(&Method::GET, invalid).is_none());
        }
    }

    #[test]
    fn client_cannot_send_false_to_the_freeze_action() {
        assert!(prepare("users/4/freeze", json!({"frozen":false,"reason":"x"})).is_err());
        let (target, body) = prepare("users/4/unfreeze", json!({"ref":"1","reason":"x"})).unwrap();
        assert_eq!(target, "users/4/freeze");
        assert_eq!(body, json!({"frozen":false,"reason":"x"}));
    }
}

fn permission(method: &Method, path: &str) -> Option<&'static str> {
    let id = |s: &str| s.parse::<i64>().is_ok_and(|n| n > 0 && n.to_string() == s);
    match (method, path.split('/').collect::<Vec<_>>().as_slice()) {
        (&Method::GET, ["users", n, "status" | "accounts" | "mail"]) if id(n) => {
            Some("user.freeze")
        }
        (&Method::GET, ["accounts", n]) if id(n) => Some("account.restrict"),
        (&Method::GET, ["accounts", n, "tier"]) if id(n) => Some("risk.read"),
        (&Method::GET, ["admission", "account"]) => Some("admission.account"),
        (&Method::POST, ["admission", "account", "changes"]) => Some("admission.account.write"),
        (&Method::GET, ["system-accounts"]) => Some("sysacct"),
        (&Method::GET, ["insurance-ledger" | "commission-balances" | "fund-requests"]) => {
            Some("risk.read")
        }
        (&Method::POST, ["users", n, "freeze"]) if id(n) => Some("user.freeze"),
        (&Method::POST, ["users", n, "unfreeze"]) if id(n) => Some("user.unfreeze"),
        (&Method::POST, ["users", n, "kyc"]) if id(n) => Some("user.kyc"),
        (&Method::POST, ["accounts", n, "tier", "pin" | "unpin"]) if id(n) => Some("tier.pin"),
        (&Method::POST, ["system-accounts"]) => Some("system.account.open"),
        _ => None,
    }
}

fn prepare(path: &str, mut body: Value) -> Result<(String, Value)> {
    let fields = body.as_object_mut().ok_or(Error::Invalid)?;
    fields.remove("ref");
    if path.ends_with("/freeze") || path.ends_with("/unfreeze") {
        if fields.len() != 1 || !fields.contains_key("reason") {
            return Err(Error::Invalid);
        }
        fields.insert("frozen".into(), json!(path.ends_with("/freeze")));
    } else if path.ends_with("/pin")
        && let Some(Value::String(tier)) = fields.get("tier")
    {
        let n = tier.parse::<u8>().map_err(|_| Error::Invalid)?;
        fields.insert("tier".into(), json!(n));
    }
    Ok((path.replace("/unfreeze", "/freeze"), body))
}

pub fn action(path: &str) -> Option<&'static str> {
    permission(&Method::POST, path)
}
pub fn command(path: &str, bytes: &[u8]) -> Result<(String, operations::Command)> {
    let input: Value = serde_json::from_slice(bytes).map_err(|_| Error::Invalid)?;
    let ticket = input
        .get("ref")
        .map_or(Ok(""), |v| v.as_str().ok_or(Error::Invalid))?
        .to_owned();
    let (target, body) = prepare(path, input)?;
    Ok((
        target,
        operations::Command {
            reason: body["reason"].as_str().ok_or(Error::Invalid)?.to_owned(),
            ticket,
            version: 0,
            body,
        },
    ))
}

#[derive(serde::Deserialize, serde::Serialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Page {
    pub group: Option<u16>,
    before: Option<i64>,
    limit: Option<i64>,
    kind: Option<String>,
    pending: Option<bool>,
}

pub async fn read(app: &App, actor: &auth::Actor, path: &str, page: Page) -> Result<Response> {
    let feature = permission(&Method::GET, path).ok_or(Error::Unavailable)?;
    if feature == "risk.read" {
        actor.require(feature)?
    } else if !(actor.feature(feature)
        || (feature == "account.restrict" && actor.feature("user.freeze")))
    {
        return Err(Error::Denied);
    }
    let dest = app.account.as_ref().ok_or(Error::Unavailable)?;
    sqlx::query("INSERT INTO admin_audit_events(operator,business,action,target,result) VALUES($1,'account','read',$2,'requested')")
 .bind(&actor.name).bind(path).execute(&app.db).await?;
    let response = dest
        .request(Method::GET, path)
        .query(&page)
        .send()
        .await
        .map_err(|_| Error::Busy)?;
    if !response.status().is_success() {
        return Ok((
            response.status(),
            Json(json!({"err_msg":"Account query unavailable","err_code":9000})),
        )
            .into_response());
    }
    let v = response.json::<Value>().await.map_err(|_| Error::Busy)?;
    Ok(Json(v).into_response())
}
