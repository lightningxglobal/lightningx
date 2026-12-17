use super::*;
use axum::extract::Query;
use serde_json::Value;

pub async fn login(tx: &mut Tx, uid: i64, h: &HeaderMap, action: &str) -> Result<()> {
    let source = sessions::source(h);
    let summary = sessions::summary(h);
    sqlx::query(
        "INSERT INTO audit_log(actor_user_id,action,ip,detail)
        VALUES($1,$2,$3,jsonb_build_object('browser',$4::text))",
    )
    .bind(uid)
    .bind(action)
    .bind(source)
    .bind(summary)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[derive(Deserialize)]
pub struct Page {
    before: Option<i64>,
}

pub async fn list(
    State(s): State<AppState>,
    h: HeaderMap,
    Query(page): Query<Page>,
) -> Result<Json<Value>> {
    let (actor, mut tx) = authorize(&s.db, &h).await?;
    // Project only account events. Never expose arbitrary admin audit payloads.
    let events: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',id::text,'action',action,'time',created_at,
         'ip',ip,'browser',detail->>'browser') FROM audit_log
         WHERE actor_user_id=$1 AND id<$2 AND action IN
         ('login_ok','login_mfa','login_failed','password_check_failed','logout','logout_all','revoke_session','revoke_others',
          'register','email_verified','password_set','password_changed','password_reset','google_link',
          'totp_enabled','totp_disabled','recovery_code_used','recovery_codes_regenerated',
          'self_frozen','self_unfrozen','email_changed','notification_prefs_changed',
          'anti_phishing_changed','withdrawal_address_added','withdrawal_address_removed',
          'passkey_added','passkey_removed','key_created','key_revoked')
         ORDER BY id DESC LIMIT 50")
        .bind(actor.uid).bind(page.before.unwrap_or(i64::MAX)).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"events":events})))
}
