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
