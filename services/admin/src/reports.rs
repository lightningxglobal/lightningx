use super::*;
use axum::extract::{Path, Query};
use chrono::{DateTime, Utc};

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    account: Option<i64>,
    symbol: Option<String>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
}

fn allowed(report: &str, account: Option<i64>) -> bool {
    (matches!(report, "wallet" | "volume" | "fill-gaps" | "fund-policy") && account.is_none())
        || matches!(report, "adl" | "insurance")
        || (matches!(report, "orders" | "fills" | "pnl") && account.is_some())
}

pub async fn read(
    State(app): State<App>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Query(f): Query<Filter>,
) -> Result<Json<Value>> {
    let actor = auth::session(&app, &headers, false).await?;
    actor.require(
        if matches!(name.as_str(), "wallet" | "volume" | "fill-gaps") {
            "reconcile.read"
        } else {
            "risk.read"
        },
    )?;
    if !allowed(&name, f.account)
        || (matches!(name.as_str(), "wallet" | "fund-policy") && f.symbol.is_some())
        || f.from >= f.to
        || f.account.is_some_and(|n| n <= 0)
        || f.symbol.as_ref().is_some_and(|s| {
            s.is_empty()
                || s.len() > 16
                || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
    {
        return Err(Error::Invalid);
    }
    let dst = app.reports.as_ref().ok_or(Error::Unavailable)?;
    let target = format!(
        "{name}/{}/{} {}..{}",
        f.account.map(|n| n.to_string()).unwrap_or_default(),
        f.symbol.as_deref().unwrap_or_default(),
        f.from,
        f.to
    );
    sqlx::query("INSERT INTO admin_audit_events(operator,business,action,target,result) VALUES($1,'risk','read',$2,'requested')")
        .bind(actor.name).bind(target).execute(&app.db).await?;
    let response = dst
        .request(axum::http::Method::GET, &name)
        .query(&f)
        .send()
        .await
        .map_err(|_| Error::Busy)?;
    if !response.status().is_success() {
        return Err(Error::Busy);
    }
    Ok(Json(response.json().await.map_err(|_| Error::Busy)?))
}

#[test]
fn reports_do_not_forward_arbitrary_paths() {
    assert!(!allowed("../orders", Some(1)));
    assert!(!allowed("orders", None));
    assert!(allowed("orders", Some(1)));
    assert!(allowed("adl", None));
}
