use super::*;
use std::{sync::OnceLock, time::Duration};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    interval_seconds: u64,
    batch: i64,
    session_days: i32,
}
static CONFIG: OnceLock<Config> = OnceLock::new();

impl Config {
    fn valid(&self) -> bool {
        (1..=86400).contains(&self.interval_seconds)
            && (1..=50000).contains(&self.batch)
            && (1..=36500).contains(&self.session_days)
    }
}
pub fn start(db: Arc<PgPool>) -> anyhow::Result<()> {
    let config = match std::env::var_os("ACCOUNT_RETENTION_CONFIG") {
        Some(file) => serde_json::from_slice(&std::fs::read(file)?)?,
        None => Config {
            interval_seconds: 60,
            batch: 2000,
            session_days: 30,
        },
    };
    anyhow::ensure!(config.valid(), "invalid retention settings");
    let interval = Duration::from_secs(config.interval_seconds);
    let config_batch = config.batch;
    CONFIG.get_or_init(|| config);
    let partitions = db.clone();
    tokio::spawn(async move {
        loop {
            if prepare(&partitions).await.is_err() {
                tracing::error!("account partition creation failed");
            }
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
    });
    tokio::spawn(async move {
        loop {
            let delay = match sweep(&db).await {
                Ok(stats)
                    if stats
                        .as_object()
                        .is_some_and(|s| s.values().any(|n| n.as_i64() == Some(config_batch))) =>
                {
                    Duration::from_millis(100)
                }
                Ok(_) => interval,
                Err(_) => {
                    tracing::error!("account cleanup failed");
                    interval
                }
            };
            tokio::time::sleep(delay).await;
        }
    });
    Ok(())
}
pub async fn run(State(s): State<AppState>) -> Result<Json<serde_json::Value>> {
    sweep(&s.db).await.map(Json)
}

pub static LAST: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
pub static REMOVED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
async fn prepare(db: &PgPool) -> Result<()> {
    let mut tx = db.begin().await?;
    sqlx::query("SET LOCAL lock_timeout='250ms'")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT prepare_account_days()")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    // A busy or oversized repair must not roll back tomorrow's partitions.
    let mut tx = db.begin().await?;
    sqlx::query("SET LOCAL lock_timeout='250ms'").execute(&mut *tx).await?;
    sqlx::query("SET LOCAL statement_timeout='2s'").execute(&mut *tx).await?;
    sqlx::query("SELECT repair_account_day()")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

async fn sweep(db: &PgPool) -> Result<serde_json::Value> {
    let cfg = CONFIG.get().ok_or(Failure::Busy)?;
    let mut counts = json!({});
    // Only fixed internal identifiers and predicates. Limit the lock lifetime to one table.
    for (table, column, filter) in [
        (
            "account_sessions",
            "expires_at",
            "expires_at<=now()-make_interval(days=>$2)",
        ),
        ("account_login_tickets", "expires_at", "expires_at<=now()"),
        ("account_webauthn", "expires_at", "expires_at<=now()"),
        ("google_challenges", "expires_at", "expires_at<=now()"),
        (
            "account_email_codes",
            "expires_at",
            "expires_at<=now() AND (locked_until IS NULL OR locked_until<=now())",
        ),
        (
            "account_totp",
            "pending_until",
            "NOT enabled AND pending_until<=now() AND (locked_until IS NULL OR locked_until<=now())",
        ),
        (
            "account_email_sends",
            "sent_at",
            "sent_at<=now()-interval '1 hour'",
        ),
        (
            "account_mail_delivery",
            "created_at",
            "created_at<=now()-interval '30 days'",
        ),
        (
            "account_auth_outbox",
            "revision",
            "published_at < now()-interval '1 hour' OR created_at < now()-interval '7 days'",
        ),
        ("account_signatures", "expires_at", "expires_at<=now()"),
    ] {
        let mut tx = db.begin().await?;
        sqlx::query("SET LOCAL lock_timeout='250ms'")
            .execute(&mut *tx)
            .await?;
        let stmt = format!(
            "DELETE FROM {table} WHERE ctid IN (SELECT ctid FROM {table} WHERE {filter} ORDER BY {column} LIMIT $1 FOR UPDATE SKIP LOCKED)"
        );
        let mut query = sqlx::query(&stmt).bind(cfg.batch);
        if table == "account_sessions" {
            query = query.bind(cfg.session_days);
        }
        counts[table] = json!(query.execute(&mut *tx).await?.rows_affected());
        tx.commit().await?;
    }
    REMOVED.fetch_add(
        counts
            .as_object()
            .unwrap()
            .values()
            .filter_map(|n| n.as_u64())
            .sum(),
        std::sync::atomic::Ordering::Relaxed,
    );
    LAST.store(
        chrono::Utc::now().timestamp(),
        std::sync::atomic::Ordering::Relaxed,
    );
    Ok(counts)
}
#[test]
fn invalid_cleanup_limits() {
    let mut c = Config {
        interval_seconds: 60,
        batch: 2000,
        session_days: 30,
    };
    assert!(c.valid());
    c.session_days = 0;
    assert!(!c.valid());
    c.session_days = 1;
    c.batch = -1;
    assert!(!c.valid());
}
