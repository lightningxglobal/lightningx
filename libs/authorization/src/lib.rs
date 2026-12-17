//! Immutable authorization shards. No network calls on an established session.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    sync::Arc,
    time::{Duration, Instant},
};
pub mod wire {
    tonic::include_proto!("authorization");
}
mod client;
mod feed;
pub use client::{Subscription, View, connect};
pub use feed::{credentials, serve};

#[derive(Clone, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct Row {
    pub emitted: u64,
    pub kind: String,
    pub id: String,
    pub removed: bool,
    pub frozen: bool,
    pub managed: bool,
    pub verified: bool,
    pub owner: Option<i64>,
    pub uid: i64,
    pub scope: Vec<String>,
    pub ips: Vec<String>,
    pub expires: i64,
}
#[derive(Clone, Default)]
struct Shard {
    users: HashMap<i64, Row>,
    keys: HashMap<String, Row>,
    sessions: HashMap<String, bool>,
    revoked: HashMap<String, bool>,
}
fn bucket(v: impl Hash) -> usize {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish() as usize % 256
}
#[derive(Clone)]
pub struct Snapshot {
    pub version: i64,
    pub lag_ms: u64,
    loaded: Option<Instant>,
    parts: Vec<Arc<Shard>>,
}
impl Default for Snapshot {
    fn default() -> Self {
        Self {
            version: -1,
            lag_ms: 0,
            loaded: None,
            parts: vec![Arc::default(); 256],
        }
    }
}
impl Snapshot {
    pub fn fresh(&self) -> bool {
        self.loaded
            .is_some_and(|t| t.elapsed() < Duration::from_secs(5))
    }
    pub fn age(&self) -> f64 {
        self.loaded
            .map_or(f64::INFINITY, |t| t.elapsed().as_secs_f64())
    }
    fn user(&self, id: i64) -> Option<&Row> {
        self.parts[bucket(id)].users.get(&id)
    }
    pub fn frozen(&self, id: i64) -> bool {
        self.user(id).is_none_or(|u| u.frozen)
    }
    pub fn belongs_to(&self, uid: i64, owner: i64) -> bool {
        self.user(uid).is_some_and(|u| u.owner == Some(owner))
    }
    pub fn managed(&self, id: i64) -> bool {
        self.user(id).is_none_or(|u| u.managed)
    }
    pub fn revoked(&self, id: &str) -> bool {
        self.parts[bucket(id)].revoked.contains_key(id)
    }
    pub fn ended(&self, id: &str) -> bool {
        self.parts[bucket(id)].sessions.contains_key(id)
    }
    pub fn key(&self, id: &str) -> Option<&Row> {
        let k = self.parts[bucket(id)].keys.get(id)?;
        let owner = k.owner?;
        let u = self.user(owner)?;
        let t = self.user(k.uid)?;
        (self.fresh()
            && u.verified
            && !u.frozen
            && !t.frozen
            && (k.uid == owner || t.owner == Some(owner)))
        .then_some(k)
    }
    fn insert(&mut self, s: &str) -> Result<()> {
        let row: Row = serde_json::from_str(s)?;
        if row.emitted > 0 {
            self.lag_ms = self.lag_ms.max(feed::now().saturating_sub(row.emitted));
        }
        let id = row.id.clone();
        ensure!(!id.is_empty());
        if row.kind == "user" {
            let uid = id.parse::<i64>()?;
            let users = &mut Arc::make_mut(&mut self.parts[bucket(uid)]).users;
            if row.removed {
                users.remove(&uid);
            } else {
                users.insert(uid, row);
            }
            return Ok(());
        }
        let shard = Arc::make_mut(&mut self.parts[bucket(&id)]);
        match row.kind.as_str() {
            "key" => {
                if row.removed {
                    shard.keys.remove(&id);
                } else {
                    shard.keys.insert(id, row);
                }
            }
            "session" => {
                if row.removed {
                    shard.sessions.remove(&id);
                } else {
                    shard.sessions.insert(id, true);
                }
            }
            "revoked" => {
                if row.removed {
                    shard.revoked.remove(&id);
                } else {
                    shard.revoked.insert(id, true);
                }
            }
            _ => anyhow::bail!("unknown authorization event"),
        }
        Ok(())
    }
    fn apply(&mut self, version: i64, full: bool, previous: i64, rows: &[String]) -> Result<()> {
        ensure!(
            version >= self.version && (full || self.version >= 0 && previous == self.version),
            "authorization gap"
        );
        if full {
            *self = Self::default();
        }
        if !rows.is_empty() {
            self.lag_ms = 0;
        }
        for row in rows {
            self.insert(row)?;
        }
        self.version = version;
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "explicit local lookup benchmark"]
    fn lookup_latency() {
        let mut s = Snapshot::default();
        let entries = (0..100000)
            .map(|id| format!(r#"{{"kind":"user","id":"{id}","verified":true}}"#))
            .collect::<Vec<_>>();
        s.apply(1, true, -1, &entries).unwrap();
        s.loaded = Some(Instant::now());
        let active = arc_swap::ArcSwap::from_pointee(s);
        let mut times = Vec::with_capacity(100000);
        for i in 0..100000 {
            let now = Instant::now();
            let p = active.load();
            let ok = p.fresh()
                && !p.frozen((i * 997) % 100000)
                && !p.ended(std::hint::black_box("test-session"));
            drop(p);
            times.push(now.elapsed().as_nanos());
            assert!(ok);
        }
        times.sort_unstable();
        println!(
            "lookup ns p50={} p90={} p99={} p99.9={} max={}",
            times[49999], times[89999], times[98999], times[99899], times[99999]
        );
    }
    #[test]
    fn one_subscription_until_last_socket_drops() {
        let view = Arc::new(View::default());
        let a = view.acquire(vec!["user:7".into(), "session:s1:7".into()]);
        let b = view.acquire(vec!["user:7".into(), "session:s2:7".into()]);
        let c = view.acquire(vec!["user:7".into(), "session:s2:7".into()]);
        assert_eq!(b.generation, c.generation);
        assert_eq!(view.targets(true).add.len(), 3);
        drop(a);
        assert_eq!(view.targets(false).remove, ["session:s1:7"]);
        drop(b);
        assert!(view.targets(false).remove.is_empty());
        assert_eq!(view.targets(true).add.len(), 2);
        drop(c);
        assert_eq!(view.targets(false).remove.len(), 2);
        assert!(view.targets(true).add.is_empty());
    }

    #[test]
    fn only_interested_rows_cross_the_stream() {
        let active = [("user:7".to_owned(), "user:7".to_owned())]
            .into_iter()
            .collect();
        let rows = vec![
            r#"{"kind":"user","id":"8"}"#.to_string(),
            r#"{"kind":"user","id":"7","frozen":true}"#.to_string(),
        ];
        let filtered = feed::select_rows(&active, rows).unwrap();
        assert_eq!(filtered.len(), 1);
        assert!(filtered[0].contains("frozen"));
    }

    #[test]
    fn expires_without_progress() {
        let mut s = Snapshot::default();
        s.loaded = Some(Instant::now() - Duration::from_secs(5));
        assert!(!s.fresh());
    }
    #[test]
    fn closed_until_current_and_old_events_cannot_unfreeze() {
        let mut s = Snapshot::default();
        assert!(!s.fresh());
        s.apply(
            4,
            true,
            -1,
            &[r#"{"kind":"user","id":"1","frozen":true,"verified":true,"managed":true}"#.into()],
        )
        .unwrap();
        assert!(s.frozen(1));
        assert!(s.apply(6, false, 5, &[]).is_err());
        assert!(s.apply(3, false, 4, &[]).is_err());
        assert!(s.frozen(1));
    }
}
