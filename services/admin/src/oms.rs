use super::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_is_a_check_and_never_a_route_override() {
        let owner = json!({"account_id":"90001","owner_id":"80000","oms_shard":0});
        assert_eq!(shard(&owner, "90001", Some(0)).unwrap(), 0);
        assert!(shard(&owner, "90001", Some(1)).is_err());
        assert!(shard(&owner, "80000", None).is_err());
        assert!(shard(&json!({"account_id":"90001"}), "90001", None).is_err());
    }

    #[test]
    fn quantities_keep_precision_and_mode() {
        let raw = json!({"symbol":"BTC_USDT","quantity":"0.00000001","side":"short","margin_mode":"isolated","cost":"1.00"});
        let row = position(raw).unwrap();
        assert_eq!(row["qty"], "-0.00000001");
        assert_eq!(row["margin_mode"], "isolated");
        assert_eq!(row["cost_basis"], "1.00");
    }
}

pub struct Peer {
    pub address: std::net::SocketAddr,
    pub token: String,
    pub client: reqwest::Client,
}

fn shard(owner: &Value, id: &str, expected: Option<u16>) -> Result<u16> {
    let shard = owner["oms_shard"]
        .as_u64()
        .and_then(|n| u16::try_from(n).ok())
        .ok_or(Error::Unavailable)?;
    if owner["account_id"] != id
        || !owner["owner_id"].is_string()
        || expected.is_some_and(|group| group != shard)
    {
        return Err(Error::Invalid);
    }
    Ok(shard)
}
fn position(mut row: Value) -> Result<Value> {
    let qty = row["quantity"].as_str().ok_or(Error::Busy)?;
    let signed = match row["side"].as_str() {
        Some("long") => qty.to_owned(),
        Some("short") => format!("-{qty}"),
        _ => return Err(Error::Busy),
    };
    row["qty"] = json!(signed);
    row["instrument"] = row["symbol"].clone();
    row["cost_basis"] = row["cost"].clone();
    row["mark_age_ms"] = json!("");
    if row["mark_price"].is_null() {
        row["mark_price"] = json!("");
    }
    Ok(row)
}

async fn get(request: reqwest::RequestBuilder) -> Result<Value> {
    let res = request.send().await.map_err(|_| Error::Busy)?;
    if !res.status().is_success() {
        return Err(Error::Unavailable);
    }
    res.json().await.map_err(|_| Error::Busy)
}

pub async fn read(
    app: &App,
    actor: &auth::Actor,
    id: &str,
    path: &str,
    group: Option<u16>,
) -> Result<Response> {
    actor.require("risk.read")?;
    if !id
        .parse::<i64>()
        .is_ok_and(|v| v > 0 && v.to_string() == id)
    {
        return Err(Error::Invalid);
    }
    let directory = app.account.as_ref().ok_or(Error::Unavailable)?;
    sqlx::query("INSERT INTO admin_audit_events(operator,business,action,target,result) VALUES($1,'oms','read',$2,'requested')")
        .bind(&actor.name).bind(path).execute(&app.db).await?;
    let owner = get(directory.request(axum::http::Method::GET, &format!("accounts/{id}"))).await?;
    let number = shard(&owner, id, group)?;
    let peer = app.monitor.oms(number)?;
    let transfers = path.ends_with("/transfers");
    let route = if transfers { "transfers" } else { "overview" };
    let mut raw = get(peer
        .client
        .get(format!("http://{}/mgmt/v1/{route}", peer.address))
        .bearer_auth(&peer.token)
        .query(&[("user_id", id)]))
    .await?;
    let mut v = json!({"account":id,"group":number.to_string(),"status":"ok","as_of":chrono::Utc::now(),"source":"OMS"});
    if transfers {
        if !raw["transfers"].is_array() {
            return Err(Error::Busy);
        }
        for row in raw["transfers"].as_array_mut().ok_or(Error::Busy)? {
            if let Some(id) = row["transfer_id"].as_i64() {
                row["transfer_id"] = json!(id.to_string());
            }
        }
        v["source"] = json!("OMS transfer ledger");
        v["items"] = raw["transfers"].take();
    } else {
        if raw["account_id"] != id || raw["shard"] != number || !raw["account"].is_object() {
            return Err(Error::Busy);
        }
        let Value::Array(rows) = raw["positions"].take() else {
            return Err(Error::Busy);
        };
        v["positions"] = json!(rows.into_iter().map(position).collect::<Result<Vec<_>>>()?);
        v["trading"] = raw["account"].take();
    }
    Ok(Json(v).into_response())
}

#[test]
fn transfer_is_bound_to_one_exact_receipt() {
    let body = json!({"account":"123","direction":"to_funding","atoms":"100"});
    assert_eq!(
        transfer_target(&body).unwrap(),
        "funds/transfers/123/to_funding/100"
    );
    for (field, value) in [
        ("account", "0"),
        ("direction", "mint"),
        ("atoms", "-1"),
        ("atoms", "9223372036854775808"),
    ] {
        let mut invalid = body.clone();
        invalid[field] = json!(value);
        assert!(transfer_target(&invalid).is_err());
    }
    let mut v = json!({"account":"123","asset":"USDT","direction":"to_funding","atoms":"100","client_transfer_id":"abc","status":"done"});
    assert_eq!(outcome(&v, "abc", "123", "to_funding", "100"), "applied");
    for field in [
        "account",
        "direction",
        "asset",
        "atoms",
        "client_transfer_id",
    ] {
        let mut wrong = v.clone();
        wrong[field] = json!("x");
        assert_eq!(
            outcome(&wrong, "abc", "123", "to_funding", "100"),
            "unknown"
        );
    }
    v["status"] = json!("rejected");
    assert_eq!(outcome(&v, "abc", "123", "to_funding", "100"), "failed");
    v["status"] = json!("pending");
    assert_eq!(outcome(&v, "abc", "123", "to_funding", "100"), "unknown");
}

pub fn transfer_target(body: &Value) -> Result<String> {
    let positive = |key: &str| {
        body[key]
            .as_str()
            .and_then(|s| {
                s.parse::<i64>()
                    .ok()
                    .filter(|n| *n > 0 && n.to_string() == s)
            })
            .ok_or(Error::Invalid)
    };
    let direction = body["direction"].as_str().ok_or(Error::Invalid)?;
    if !matches!(direction, "to_trading" | "to_funding")
        || body.as_object().map(|o| o.len()) != Some(3)
    {
        return Err(Error::Invalid);
    }
    Ok(format!(
        "funds/transfers/{}/{direction}/{}",
        positive("account")?,
        positive("atoms")?
    ))
}

fn outcome(v: &Value, id: &str, account: &str, direction: &str, atoms: &str) -> &'static str {
    if v["account"] != account
        || v["asset"] != "USDT"
        || v["direction"] != direction
        || v["atoms"] != atoms
        || v["client_transfer_id"] != id
    {
        return "unknown";
    }
    match v["status"].as_str() {
        Some("done") => "applied",
        Some("rejected") => "failed",
        _ => "unknown",
    }
}

pub async fn transfer(
    app: &App,
    target: &str,
    id: &str,
    submit: bool,
) -> (&'static str, Option<Value>) {
    let parts = target.split('/').collect::<Vec<_>>();
    let ["funds", "transfers", account, direction, atoms] = parts.as_slice() else {
        return ("unknown", None);
    };
    let lookup = async {
        let directory = app.account.as_ref()?;
        let owner = get(directory.request(axum::http::Method::GET, &format!("accounts/{account}")))
            .await
            .ok()?;
        app.monitor.oms(shard(&owner, account, None).ok()?).ok()
    };
    let Some(peer) = lookup.await else {
        return (if submit { "failed" } else { "unknown" }, None);
    };
    let endpoint = format!("http://{}/mgmt/v1/transfers", peer.address);
    if submit {
        let (Ok(user), Ok(amount)) = (account.parse::<i64>(), atoms.parse::<i64>()) else {
            return ("failed", None);
        };
        let response=peer.client.post(&endpoint).bearer_auth(&peer.token).json(&json!({"user_id":user,"direction":direction,"amount_atoms":amount,"client_transfer_id":id})).send().await;
        if let Ok(r) = response
            && matches!(r.status().as_u16(), 400 | 401 | 403 | 421)
        {
            return ("failed", Some(json!({"http_status":r.status().as_u16()})));
        }
    }
    let receipt = get(peer
        .client
        .get(endpoint)
        .bearer_auth(&peer.token)
        .query(&[("user_id", *account), ("client_transfer_id", id)]))
    .await;
    match receipt {
        Ok(v) if v["client_transfer_id"] == id => {
            (outcome(&v, id, account, direction, atoms), Some(v))
        }
        _ => ("unknown", None),
    }
}
