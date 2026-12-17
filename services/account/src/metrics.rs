use super::*;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub static SENT: AtomicU64 = AtomicU64::new(0);
pub static FAILED: AtomicU64 = AtomicU64::new(0);
pub static THROTTLED: AtomicU64 = AtomicU64::new(0);
pub static EXPIRED: AtomicU64 = AtomicU64::new(0);
pub static ROTATION_FAILED: AtomicU64 = AtomicU64::new(0);

pub static HASH_WAIT_US: AtomicU64 = AtomicU64::new(0);
pub static HASH_RUN_US: AtomicU64 = AtomicU64::new(0);
pub static HASH_COUNT: AtomicU64 = AtomicU64::new(0);
pub static HASH_BUSY: AtomicU64 = AtomicU64::new(0);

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
    let gate = admin::maintenance::snapshot().0;
    let (head,backlog,default_rows,last_archive,ok,failed):(i64,i64,i64,i64,i64,i64)=sqlx::query_as(
        "SELECT revision,(SELECT count(*) FROM account_auth_outbox WHERE published_at IS NULL),
          (SELECT count(*) FROM account_security_events_default),
          (SELECT coalesce(extract(epoch FROM max(verified_at))::bigint,0) FROM account_archive_manifest),
          (SELECT count(*) FROM account_security_events WHERE created_at>now()-interval '5 minutes' AND action IN ('login_ok','login_mfa')),
          (SELECT count(*) FROM account_security_events WHERE created_at>now()-interval '5 minutes' AND action='login_failed')
         FROM account_auth_head").fetch_one(&*s.db).await?;
    let (archive_started, archive_success, archive_failed): (i64, i64, bool) = sqlx::query_as(
        "SELECT coalesce(extract(epoch FROM started_at)::bigint,0),
                coalesce(extract(epoch FROM last_success)::bigint,0),failed FROM account_archive_job",
    )
    .fetch_one(&*s.db)
    .await?;
    let extra = format!(
        "account_auth_revision {head}
account_auth_pending {backlog}
account_auth_enabled {}
account_events_default {default_rows}
account_archive_verified_seconds {last_archive}
account_archive_started_seconds {archive_started}
account_archive_success_seconds {archive_success}
account_archive_failed {}
account_login_ok_5m {ok}
account_login_failed_5m {failed}
account_maintenance {}
account_in_flight {}
account_gateway_rejected_total {}
account_trust_reload_errors_total {}
account_cleanup_last_seconds {}
account_cleanup_rows_total {}
account_password_wait_us_total {}
account_password_run_us_total {}
account_password_count_total {}
account_password_busy_total {}
",
        u8::from(std::env::var_os("ACCOUNT_PROJECTION_CONFIG").is_some()),
        u8::from(archive_failed),
        u8::from(gate["paused"].as_bool().unwrap_or(true)),
        gate["in_flight"],
        gateway_auth::REJECTED.load(Relaxed),
        gateway_auth::RELOAD_ERRORS.load(Relaxed),
        retention::LAST.load(Relaxed),
        retention::REMOVED.load(Relaxed),
        HASH_WAIT_US.load(Relaxed),
        HASH_RUN_US.load(Relaxed),
        HASH_COUNT.load(Relaxed),
        HASH_BUSY.load(Relaxed)
    );
    let extra = extra + &gateway_auth::versions();
    Ok(format!(
        "{extra}account_mail_configured {}\naccount_mail_sent_total {}\naccount_mail_failed_total {}\n\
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
