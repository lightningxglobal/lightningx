use super::*;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub static SENT: AtomicU64 = AtomicU64::new(0);
pub static FAILED: AtomicU64 = AtomicU64::new(0);
pub static THROTTLED: AtomicU64 = AtomicU64::new(0);
pub static EXPIRED: AtomicU64 = AtomicU64::new(0);
pub static ROTATION_FAILED: AtomicU64 = AtomicU64::new(0);

// Only the internal account listener exposes this endpoint. Never label by recipient.
pub async fn scrape(State(s): State<AppState>) -> Result<String> {
    let (pending, age, retries): (i64, i64, i64) = sqlx::query_as(
        "SELECT count(*),coalesce(extract(epoch from now()-min(created_at))::bigint,0),
         count(*) FILTER (WHERE attempts>0) FROM account_notices WHERE next_attempt<'infinity'",
    )
    .fetch_one(&*s.db)
    .await?;
    let old: i64 = sqlx::query_scalar("SELECT count(*) FROM account_totp WHERE key_version<$1")
        .bind(totp_keys::active()?)
        .fetch_one(&*s.db)
        .await?;
    Ok(format!(
        "account_mail_configured {}\naccount_mail_sent_total {}\naccount_mail_failed_total {}\n\
        account_mail_rate_limited_total {}\naccount_notice_expired_total {}\n\
        account_notice_pending {pending}\naccount_notice_oldest_seconds {age}\naccount_notice_retrying {retries}\n\
        account_totp_rotation_failed_total {}\naccount_totp_rotation_pending {old}\n",
        u8::from(mail::Mail::configured().is_ok()),
        SENT.load(Relaxed),
        FAILED.load(Relaxed),
        THROTTLED.load(Relaxed),
        EXPIRED.load(Relaxed),
        ROTATION_FAILED.load(Relaxed)
    ))
}
