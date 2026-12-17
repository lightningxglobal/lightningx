use super::*;
use data_encoding::HEXLOWER;
use std::{collections::BTreeMap, sync::OnceLock};

struct Ring {
    active: i32,
    keys: BTreeMap<i32, [u8; 32]>,
}
static KEYS: OnceLock<Ring> = OnceLock::new();

fn decode(value: &str) -> anyhow::Result<[u8; 32]> {
    HEXLOWER
        .decode(value.as_bytes())
        .ok()
        .and_then(|v| v.try_into().ok())
        .ok_or_else(|| anyhow::anyhow!("invalid TOTP key"))
}

fn load() -> anyhow::Result<Ring> {
    let mut keys = BTreeMap::new();
    if let Ok(value) = std::env::var("ACCOUNT_TOTP_KEY") {
        keys.insert(1, decode(&value)?);
    }
    let mut active = 1;
    if let Some(path) = std::env::var_os("ACCOUNT_TOTP_CONFIG") {
        #[derive(Deserialize)]
        struct Config {
            active: i32,
            keys: BTreeMap<i32, String>,
        }
        let cfg: Config = serde_json::from_slice(&std::fs::read(path)?)?;
        active = cfg.active;
        for (version, name) in cfg.keys {
            anyhow::ensure!(version > 0, "invalid TOTP version");
            let key = decode(&std::env::var(name)?)?;
            anyhow::ensure!(
                keys.insert(version, key).is_none_or(|k| k == key),
                "conflicting TOTP version"
            );
        }
        anyhow::ensure!(keys.contains_key(&active), "missing active TOTP key");
    }
    Ok(Ring { active, keys })
}

pub fn key(version: i32) -> Result<&'static [u8; 32]> {
    KEYS.get()
        .and_then(|r| r.keys.get(&version))
        .ok_or(Failure::Busy)
}

pub fn active() -> Result<i32> {
    KEYS.get().map(|r| r.active).ok_or(Failure::Busy)
}

pub async fn start(db: Arc<PgPool>) -> anyhow::Result<()> {
    let ring = load()?;
    let active = ring.active;
    // Check one authenticated record per live version before accepting requests.
    let rows: Vec<(i64, i32, Vec<u8>)> = sqlx::query_as(
        "SELECT DISTINCT ON(key_version) user_id,key_version,encrypted_seed FROM account_totp ORDER BY key_version,user_id"
    ).fetch_all(&*db).await?;
    for (uid, version, encrypted) in rows {
        let k = ring
            .keys
            .get(&version)
            .ok_or_else(|| anyhow::anyhow!("missing TOTP version {version}"))?;
        totp::open(k, uid, &encrypted)
            .map_err(|_| anyhow::anyhow!("TOTP key mismatch for version {version}"))?;
    }
    KEYS.set(ring)
        .map_err(|_| anyhow::anyhow!("TOTP already initialized"))?;
    if active > 1 {
        tokio::spawn(async move {
            loop {
                let delay = match rotate_batch(&db, active).await {
                    Ok(0) => 30_000,
                    Ok(_) => 100,
                    Err(_) => {
                        metrics::ROTATION_FAILED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        tracing::error!("TOTP rotation failed, batch rolled back");
                        30_000
                    }
                };
                tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
            }
        });
    }
    Ok(())
}

async fn rotate_batch(db: &PgPool, active: i32) -> Result<usize> {
    let mut tx = db.begin().await?;
    let rows: Vec<(i64, i32, Vec<u8>)> = sqlx::query_as(
        "SELECT user_id,key_version,encrypted_seed FROM account_totp WHERE key_version<$1
         ORDER BY key_version,user_id LIMIT 100 FOR UPDATE SKIP LOCKED",
    )
    .bind(active)
    .fetch_all(&mut *tx)
    .await?;
    for (uid, version, encrypted) in &rows {
        let seed = totp::open(key(*version)?, *uid, encrypted)?;
        let next = totp::seal(key(active)?, *uid, &seed)?;
        sqlx::query("UPDATE account_totp SET key_version=$1,encrypted_seed=$2 WHERE user_id=$3")
            .bind(active)
            .bind(next)
            .bind(uid)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(rows.len())
}
