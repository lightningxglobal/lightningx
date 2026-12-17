use super::*;
use serde_json::Value;
use std::{collections::HashMap, time::Duration};
const EVENTS: &[&str] = &[
    "login_new_address",
    "login_new_device",
    "password_set",
    "password_changed",
    "password_reset",
    "totp_enabled",
    "totp_disabled",
    "recovery_code_used",
    "recovery_codes_regenerated",
    "api_key_created",
    "api_key_revoked",
    "logout_all",
    "self_frozen",
    "self_unfrozen",
    "email_changed",
    "withdrawal_address_added",
    "anti_phishing_changed",
    "notification_prefs_changed",
    "google_link",
];

fn prefs(address: bool, device: bool) -> Json<Value> {
    let rows = EVENTS
        .iter()
        .map(|&kind| {
            let flag = match kind {
                "login_new_address" => Some(address),
                "login_new_device" => Some(device),
                _ => None,
            };
            json!({"kind":kind,"enabled":flag.unwrap_or(true),"can_disable":flag.is_some()})
        })
        .collect::<Vec<_>>();
    Json(json!({"prefs":rows}))
}

pub async fn list(State(s): State<AppState>, h: HeaderMap) -> Result<Json<Value>> {
    let (a, mut tx) = authorize(&s.db, &h).await?;
    let (address, device) =
        sqlx::query_as("SELECT notify_address,notify_device FROM users WHERE id=$1")
            .bind(a.uid)
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;
    Ok(prefs(address, device))
}
#[derive(Deserialize)]
pub struct Update {
    prefs: HashMap<String, bool>,
}
pub async fn update(
    State(s): State<AppState>,
    h: HeaderMap,
    JsonBody(req): JsonBody<Update>,
) -> Result<Json<Value>> {
    if req.prefs.is_empty()
        || req
            .prefs
            .keys()
            .any(|k| !matches!(k.as_str(), "login_new_address" | "login_new_device"))
    {
        return Err(Failure::Input);
    }
    let (a, mut tx) = authorize(&s.db, &h).await?;
    let (address,device)=sqlx::query_as("UPDATE users SET notify_address=coalesce($1,notify_address),
        notify_device=coalesce($2,notify_device) WHERE id=$3 RETURNING notify_address,notify_device")
        .bind(req.prefs.get("login_new_address")).bind(req.prefs.get("login_new_device")).bind(a.uid).fetch_one(&mut *tx).await?;
    if req.prefs.values().any(|v| !*v) {
        audit(&mut tx, a.uid, "notification_prefs_changed").await?
    }
    tx.commit().await?;
    Ok(prefs(address, device))
}

pub async fn login(tx: &mut Tx, uid: i64, summary: &str, source: &str) -> Result<()> {
    let (history, known_source, known): (bool, bool, bool) = sqlx::query_as(
        "SELECT count(*)>0,
        count(*) FILTER(WHERE source=$2)>0,count(*) FILTER(WHERE source=$2 AND summary=$3)>0
        FROM account_known_devices WHERE user_id=$1",
    )
    .bind(uid)
    .bind(source)
    .bind(summary)
    .fetch_one(&mut **tx)
    .await?;
    if history && !known_source {
        queue(tx, uid, "login_new_address").await?
    }
    if history && !known {
        queue(tx, uid, "login_new_device").await?
    }
    Ok(())
}

pub async fn queue(tx: &mut Tx, uid: i64, kind: &str) -> Result<()> {
    if !EVENTS.contains(&kind) {
        return Ok(());
    }
    sqlx::query("INSERT INTO account_notices(user_id,address,kind,phrase)
        SELECT id,email,$2,anti_phishing FROM users WHERE id=$1 AND email_verified_at IS NOT NULL
        AND ($2<>'login_new_address' OR notify_address) AND ($2<>'login_new_device' OR notify_device)
        AND NOT EXISTS(SELECT 1 FROM account_notices WHERE user_id=$1 AND kind=$2 AND created_at>now()-interval '5 minutes')
        AND (SELECT count(*) FROM account_notices WHERE user_id=$1 AND created_at>now()-interval '1 hour')<10")
        .bind(uid).bind(kind).execute(&mut **tx).await?;
    Ok(())
}

pub fn start(db: Arc<PgPool>) {
    let Ok(mail) = email::Mail::configured() else {
        return;
    };
    tokio::spawn(async move {
        loop {
            if deliver_one(&db, &mail).await.is_err() {
                tracing::warn!("account security notice delivery failed")
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
}
async fn deliver_one(db: &PgPool, mail: &email::Mail) -> Result<()> {
    sqlx::query("DELETE FROM account_notices WHERE created_at<now()-interval '1 hour'")
        .execute(db)
        .await?;
    let item:Option<(i64,String,String,String)>=sqlx::query_as("UPDATE account_notices SET attempts=attempts+1,next_attempt=now()+interval '1 minute'
        WHERE id=(SELECT id FROM account_notices WHERE next_attempt<=now() ORDER BY next_attempt LIMIT 1 FOR UPDATE SKIP LOCKED)
        RETURNING id,address,kind,phrase").fetch_optional(db).await?;
    let Some((id, address, kind, phrase)) = item else {
        return Ok(());
    };
    let mut text = format!(
        "LightningX security notice\n\n{}\n\nIf you did not authorize this action, freeze your account and contact support.",
        kind.replace('_', " ")
    );
    if !phrase.is_empty() {
        text.push_str(&format!("\n\nAnti-phishing phrase: {phrase}"))
    }
    email::client()?.post(email::endpoint("https://api.resend.com/emails","emails")).bearer_auth(&mail.key)
        .header("Idempotency-Key",format!("account-notice-{id}"))
        .json(&json!({"from":mail.from,"to":[address],"subject":"LightningX security notice","text":text}))
        .send().await.and_then(|r|r.error_for_status()).map_err(|_|Failure::Busy)?;
    sqlx::query(
        "UPDATE account_notices SET address='',phrase='',next_attempt='infinity' WHERE id=$1",
    )
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_login_notices_are_optional() {
        let rows = prefs(false, false).0;
        let optional = rows["prefs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p["can_disable"] == true)
            .count();
        assert_eq!(optional, 2);
        assert!(
            rows["prefs"].as_array().unwrap()[2..]
                .iter()
                .all(|p| p["enabled"] == true)
        );
    }
}
