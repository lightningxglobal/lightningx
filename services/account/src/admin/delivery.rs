use super::*;

#[derive(Deserialize)]
pub(super) struct Page {
    before: Option<i64>,
}

pub(super) async fn list(
    State(s): State<AppState>,
    Path(uid): Path<i64>,
    Query(page): Query<Page>,
) -> Result<Json<Value>> {
    let attempts:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id::text,'notice_id',notice_id::text,'purpose',purpose,'outcome',outcome,'time',created_at)
 FROM account_mail_delivery WHERE user_id=$1 AND id<$2 ORDER BY id DESC LIMIT 50")
 .bind(uid).bind(page.before.unwrap_or(i64::MAX)).fetch_all(&*s.db).await?;
    let pending:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id::text,'purpose',kind,'attempts',attempts,'retryable',retryable,'next_attempt',next_attempt)
 FROM account_notices WHERE user_id=$1 AND next_attempt<'infinity' AND created_at>now()-interval '1 hour' ORDER BY id DESC LIMIT 50")
 .bind(uid).fetch_all(&*s.db).await?;
    Ok(Json(json!({"attempts":attempts,"pending":pending})))
}

pub(super) async fn retry(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Extension(Operator(actor)): Extension<Operator>,
) -> Result<Json<Value>> {
    let mut tx = s.db.begin().await?;
    let uid:i64=sqlx::query_scalar("UPDATE account_notices SET next_attempt=now(),retryable=false
 WHERE id=$1 AND retryable AND attempts>0 AND attempts<60 AND next_attempt>now() AND next_attempt<'infinity'
 AND created_at>now()-interval '1 hour' RETURNING user_id").bind(id).fetch_optional(&mut *tx).await?.ok_or(Failure::Conflict)?;
    sqlx::query("INSERT INTO audit_log(actor_user_id,action,detail) VALUES($1,'admin_mail_retry',jsonb_build_object('notice',$2::bigint,'user',$3::bigint))")
 .bind(actor).bind(id).bind(uid).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"scheduled":true})))
}
