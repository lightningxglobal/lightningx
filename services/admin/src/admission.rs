use super::*;
use lightning_limits::control::{self, Owner};

pub const GLOBAL: &str = "admission/changes";

pub async fn read(app: &App, actor: &auth::Actor) -> Result<Response> {
    actor.require("admission.read")?;
    let pool = app.policy.as_ref().ok_or(Error::Unavailable)?;
    sqlx::query("INSERT INTO admin_audit_events(operator,business,action,target,result) VALUES($1,'admission','read','admission','requested')")
        .bind(&actor.name).execute(&app.db).await?;
    Ok(Json(control::snapshot(pool, Owner::Admin).await?).into_response())
}

pub async fn apply(
    pool: &PgPool,
    cmd: operations::Command,
    id: &str,
) -> Result<(&'static str, Option<Value>)> {
    let mut tx = pool.begin().await?;
    let Some(version) = control::change(&mut tx, Owner::Admin, cmd.version, cmd.body, id).await?
    else {
        return Ok((
            "failed",
            Some(json!({"reason":"invalid_policy_or_stale_version"})),
        ));
    };
    tx.commit().await?;
    Ok(("applied", Some(json!({"version":version}))))
}

#[test]
fn status_distinguishes_missing_stale_and_behind() {
    assert_eq!(status(None, false, 8), "missing");
    assert_eq!(status(Some(8), true, 8), "stale");
    assert_eq!(status(Some(7), false, 8), "behind");
    assert_eq!(status(Some(8), false, 8), "loaded");
    assert_eq!(status(Some(9), false, 8), "mismatch");
}

fn status(version: Option<i64>, stale: bool, target: i64) -> &'static str {
    match version {
        None => "missing",
        Some(_) if stale => "stale",
        Some(v) if v < target => "behind",
        Some(v) if v > target => "mismatch",
        _ => "loaded",
    }
}

pub async fn instances(app: &App, actor: &auth::Actor) -> Result<Response> {
    if !actor.feature("admission") && !actor.feature("admission.account") {
        return Err(Error::Denied);
    }
    let pool = app.policy.as_ref().ok_or(Error::Unavailable)?;
    let target: i64 = sqlx::query_scalar("SELECT coalesce(max(version),0) FROM admission_policies")
        .fetch_one(pool)
        .await?;
    let mut items:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(i) || jsonb_build_object('stale',received_at<now()-interval '75 seconds') FROM admission_instances i ORDER BY kind,instance")
      .fetch_all(pool).await?;
    for (kind, names) in &app.expected {
        for name in names {
            if !items
                .iter()
                .any(|v| v["kind"] == kind.as_str() && v["instance"] == name.as_str())
            {
                items.push(json!({"kind":kind,"instance":name}));
            }
        }
    }
    for item in &mut items {
        item["status"] = json!(status(
            item["version"].as_i64(),
            item["stale"] == true,
            target
        ));
    }
    Ok(Json(json!({"version":target,"items":items})).into_response())
}
