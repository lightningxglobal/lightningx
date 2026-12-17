//! A cold-path snapshot keeps revocation checks local, including open sockets.
use arc_swap::ArcSwapOption;
use sqlx::PgPool;
use std::{
    collections::HashSet,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

#[derive(Default, Clone)]
pub(super) enum Credential {
    #[default]
    Legacy,
    Session(String),
    Key(String),
    Signed(String, Vec<String>, Vec<String>),
}

struct Snapshot {
    loaded: Instant,
    frozen: HashSet<i64>,
    migrated: HashSet<i64>,
    sessions: HashSet<String>,
    keys: HashSet<String>,
}
static POLICY: OnceLock<ArcSwapOption<Snapshot>> = OnceLock::new();

impl Snapshot {
    async fn load(pool: &PgPool) -> Result<Self, sqlx::Error> {
        let loaded = Instant::now();
        let mut frozen = HashSet::new();
        let mut migrated = HashSet::new();
        let rows: Vec<(i64, bool, bool)> = sqlx::query_as(
            "SELECT id,admin_frozen OR self_frozen,security_version>0 FROM users
            WHERE admin_frozen OR self_frozen OR security_version>0",
        )
        .fetch_all(pool)
        .await?;
        for (uid, blocked, managed) in rows {
            if blocked {
                frozen.insert(uid);
            }
            if managed {
                migrated.insert(uid);
            }
        }
        let sessions = sqlx::query_scalar(
            "SELECT sid FROM account_sessions WHERE revoked_at IS NOT NULL AND expires_at>now()",
        )
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();
        let keys = sqlx::query_scalar("SELECT fingerprint FROM account_revoked_keys")
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect();
        Ok(Self {
            loaded,
            frozen,
            migrated,
            sessions,
            keys,
        })
    }

    fn allows(&self, uid: i64, credential: &Credential) -> bool {
        let owner = lightning_domain::counter_shard::account_owner(uid);
        self.loaded.elapsed() < Duration::from_secs(5)
            && !self.frozen.contains(&uid)
            && (owner == uid || !self.frozen.contains(&owner))
            && match credential {
                Credential::Legacy => !self.migrated.contains(&uid),
                Credential::Session(sid) => !self.sessions.contains(sid),
                Credential::Key(id) | Credential::Signed(id, ..) => !self.keys.contains(id),
            }
    }
}

pub(super) static LIVE: OnceLock<Arc<lightning_authorization::View>> = OnceLock::new();

pub(super) fn allowed(uid: i64, credential: &Credential) -> bool {
    if let Some(live) = LIVE.get() {
        let s = live.state.load();
        let owner = lightning_domain::counter_shard::account_owner(uid);
        return s.fresh()
            && !s.frozen(uid)
            && (owner == uid || !s.frozen(owner))
            && match credential {
                Credential::Legacy => !s.managed(uid),
                Credential::Session(id) => !s.ended(id),
                Credential::Key(id) => !s.revoked(id),
                Credential::Signed(id, scope, ips) => {
                    !s.revoked(id)
                        && s.key(id).is_some_and(|k| {
                            k.uid == uid
                                && k.scope == *scope
                                && k.ips == *ips
                                && k.expires > chrono::Utc::now().timestamp()
                        })
                }
            };
    }
    match POLICY.get() {
        None => cfg!(test),
        Some(policy) => policy
            .load()
            .as_ref()
            .is_some_and(|p| p.allows(uid, credential)),
    }
}

pub(super) async fn start(
    db: Option<&PgPool>,
    id: u16,
    client: super::account_client::AccountClient,
) -> anyhow::Result<()> {
    if let Some(view) =
        lightning_authorization::connect(id, move || client.rpc_credential()).await?
    {
        anyhow::ensure!(
            db.is_some(),
            "signed requests require shared replay storage"
        );
        anyhow::ensure!(LIVE.set(view).is_ok());
        return Ok(());
    }
    let Some(db) = db.cloned() else { return Ok(()) };
    let policy = POLICY.get_or_init(ArcSwapOption::empty);
    policy.store(Some(Arc::new(Snapshot::load(&db).await?)));
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            match Snapshot::load(&db).await {
                Ok(next) => policy.store(Some(Arc::new(next))),
                Err(_) => tracing::warn!("account revocations unavailable"),
            }
        }
    });
    Ok(())
}

#[test]
fn policy_distinguishes_sessions_keys_and_frozen_users() {
    let mut p = Snapshot {
        loaded: Instant::now(),
        frozen: [8].into(),
        migrated: [1].into(),
        sessions: ["gone".into()].into(),
        keys: ["disabled".into()].into(),
    };
    assert!(!p.allows(1, &Credential::Legacy));
    assert!(p.allows(1, &Credential::Session("ok".into())));
    assert!(!p.allows(1, &Credential::Session("gone".into())));
    assert!(!p.allows(8, &Credential::Key("ok".into())));
    assert!(!p.allows(1, &Credential::Key("disabled".into())));
    let child = lightning_domain::counter_shard::child_id(1, 1, 4).unwrap();
    let sibling = lightning_domain::counter_shard::child_id(1, 2, 4).unwrap();
    let session = Credential::Session("ok".into());
    p.frozen.insert(child);
    assert!(!p.allows(child, &session));
    assert!(p.allows(1, &session) && p.allows(sibling, &session));
    p.frozen.remove(&child);
    p.frozen.insert(1);
    assert!(!p.allows(child, &session) && !p.allows(sibling, &session));
    p.frozen.remove(&1);
    p.loaded -= Duration::from_secs(6);
    assert!(!p.allows(1, &Credential::Session("ok".into())));
}
