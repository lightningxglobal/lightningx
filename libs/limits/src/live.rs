use super::*;
use arc_swap::ArcSwap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{net::SocketAddr, sync::Arc, time::Duration};
static IP_DENIED: AtomicU64 = AtomicU64::new(0);
static SHORT_DENIED: AtomicU64 = AtomicU64::new(0);
static LONG_DENIED: AtomicU64 = AtomicU64::new(0);
pub(super) fn count_denied(short: bool, long: bool) {
    if short {
        SHORT_DENIED.fetch_add(1, Ordering::Relaxed);
    }
    if long {
        LONG_DENIED.fetch_add(1, Ordering::Relaxed);
    }
}
use axum::{
    Router,
    extract::{ConnectInfo, Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::Response,
};
use tokio::sync::watch;

fn chrono_seconds() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs()
}

impl Policy {
    fn validate_required(&self, reader: control::Reader) -> Result<()> {
        if reader == control::Reader::Oms {
            ensure!(self.enabled() && self.cancels.default.is_some() && self.all.default.is_some(),
                "required OMS policy needs order, cancel and cancel-all quotas");
        } else {
            ensure!(self.connections.is_some(), "required gateway policy needs connection limits");
        }
        Ok(())
    }
}

/// Per socket. Only authentication and subscription frames spend this quota.
#[derive(Default)]
pub struct ConnectionBudget {
    attempts: u32,
    changes: u32,
    bucket: u64,
}

impl ConnectionBudget {
    pub fn login(&mut self, access: &Access) -> bool {
        let Some(c) = access.connections() else { return true };
        if self.attempts >= c.login_attempts { return false; }
        self.attempts += 1;
        true
    }

    pub fn change(&mut self, access: &Access, public: bool) -> bool {
        let Some(c) = access.connections() else { return true };
        let limit = if public { c.public_changes_10s } else { c.private_changes_10s };
        let bucket = chrono_seconds() / 10;
        if bucket != self.bucket {
            self.bucket = bucket;
            self.changes = 0;
        }
        if self.changes >= limit { return false; }
        self.changes += 1;
        true
    }
}

#[derive(Clone, Default)]
pub struct Live(Arc<Inner>);
#[derive(Default)]
struct Inner {
    current: ArcSwap<Policy>,
    version: AtomicU64,
    changed: watch::Sender<u64>,
    last_refresh: AtomicU64,
    loaded_at: AtomicU64,
}
impl Live {
    pub fn version(&self) -> u64 {
        self.0.version.load(Ordering::Acquire)
    }
    pub fn policy(&self) -> arc_swap::Guard<Arc<Policy>> {
        self.0.current.load()
    }
    fn install(&self, next: Policy) {
        let version = next.version;
        if version <= self.policy().version {
            return;
        }
        let previous = self.0.current.swap(Arc::new(next));
        // Release large policy maps off the order worker.
        if Arc::strong_count(&previous) > 1 {
            tokio::spawn(async move {
                while Arc::strong_count(&previous) > 1 {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            });
        }
        self.0.loaded_at.store(chrono_seconds(), Ordering::Relaxed);
        self.0.version.store(version, Ordering::Release);
        self.0.changed.send_replace(version);
        tracing::info!(version, "admission policy loaded");
    }
    pub async fn load(reader: control::Reader) -> Result<Option<Self>> {
        let required = match std::env::var("LIMIT_REQUIRED").as_deref() {
            Ok("true" | "1") => true,
            Ok("false" | "0") | Err(std::env::VarError::NotPresent) => false,
            _ => anyhow::bail!("invalid LIMIT_REQUIRED"),
        };
        let file = std::env::var("LIMIT_POLICY_FILE").ok();
        let url = std::env::var("LIMIT_POLICY_GRPC").ok();
        if file.is_none() && url.is_none() {
            ensure!(!required, "LIMIT_REQUIRED needs an admission policy source");
            return Ok(None);
        }
        ensure!(
            file.is_none() || url.is_none(),
            "choose one limit policy source"
        );
        let live = Self::default();
        let mut notifications = if url.is_some() {
            Some(control::subscribe()?)
        } else {
            None
        };
        let reporting = url.clone();
        let refresh = move |live: Self| {
            let file = file.clone();
            let url = url.clone();
            async move {
                let last = live.policy().version;
                let doc = if let Some(path) = file {
                    tokio::fs::read_to_string(path).await?
                } else {
                    control::download(url.unwrap(), last, reader).await?
                };
                if !doc.is_empty() {
                    let policy = Policy::parse(&doc)?;
                    if required {
                        policy.validate_required(reader)?;
                    }
                    live.install(policy);
                }
                live.0.last_refresh.store(chrono_seconds(), Ordering::Relaxed);
                Ok::<_, anyhow::Error>(())
            }
        };
        refresh(live.clone()).await?;
        ensure!(live.policy().version > 0, "no initial admission snapshot");
        let background = live.clone();
        let metrics = live.clone();
        tokio::spawn(async move {
            let mut interval=tokio::time::interval(Duration::from_secs(30));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let instance=std::env::var("LIMIT_INSTANCE").unwrap_or_default();
            let mut initial=true;
            loop {
                interval.tick().await;
                let version=metrics.version();
                let last_refresh_unix=metrics.0.last_refresh.load(Ordering::Relaxed);
                let mut sample=control::Sample {
                    instance:instance.clone(),reader:reader as i32,version:version as i64,
                    loaded_at:metrics.0.loaded_at.load(Ordering::Relaxed) as i64,
                    refreshed_at:last_refresh_unix as i64,..Default::default()
                };
                if !initial {
                    let ip=IP_DENIED.swap(0,Ordering::Relaxed);
                    let short=SHORT_DENIED.swap(0,Ordering::Relaxed);
                    let long=LONG_DENIED.swap(0,Ordering::Relaxed);
                    tracing::info!(instance,last_refresh_unix,version,ip,short,long,"admission status and refusals in last 30s");
                    if reader==control::Reader::Oms {
                        sample.denied_short=Some(short as i64);
                        sample.denied_long=Some(long as i64);
                    }else{
                        sample.denied_ip=Some(ip as i64);
                    }
                }
                initial=false;
                if let Some(url)=&reporting && control::report(url,sample).await.is_err() {
                    tracing::warn!("admission instance report unavailable");
                }
            }
        });
        tokio::spawn(async move {
            loop {
                if let Some(rx) = &mut notifications {
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(5)) => {}
                        event = rx.recv() => match event {
                            Ok(msg) => {
                                use rdkafka::Message;
                                if msg.payload().is_some_and(|p| p == background.version().to_be_bytes()) {
                                    continue;
                                }
                            }
                            Err(e) => {
                                tracing::warn!(%e, "policy subscription interrupted");
                                tokio::time::sleep(Duration::from_secs(1)).await;
                            }
                        }
                    }
                } else {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                if let Err(error) = refresh(background.clone()).await {
                    tracing::warn!(%error,version=background.policy().version,"keeping previous admission policy");
                }
            }
        });
        Ok(Some(live))
    }
}
#[derive(Clone)]
pub struct Access {
    live: Live,
    peer: IpAddr,
    ip: IpAddr,
    proxied: bool,
    changed: watch::Receiver<u64>,
    checked: u64,
}
pub type Identity = std::sync::OnceLock<(i64, Option<String>)>;

impl Access {
    pub fn connections(&self) -> Option<Connections> { self.live.policy().connections }

    pub fn client_ip(&self) -> IpAddr { self.ip }

    fn permitted(&self, u: Option<i64>, key: Option<&str>) -> bool {
        let p = self.live.policy();
        let ok = self.proxied == p.trusted.contains(self.peer) && p.allows(self.ip, u, key);
        if !ok {
            IP_DENIED.fetch_add(1, Ordering::Relaxed);
        }
        ok
    }
    pub fn permits(&self, uid: i64, key: Option<&str>) -> bool {
        self.permitted(Some(uid), key)
    }
    #[inline]
    pub fn valid(&mut self, identity: &Identity) -> bool {
        let version = self.live.version();
        if self.checked == version {
            return true;
        }
        let ok = match identity.get() {
            Some((uid, key)) => self.permits(*uid, key.as_deref()),
            None => self.permitted(None, None),
        };
        if ok {
            self.checked = version;
        }
        ok
    }

    // One persistent wait per connection, independent of the frame rate.
    pub async fn revoked(mut guard: Option<Self>, identity: &Identity) {
        let Some(ref mut access) = guard else {
            return std::future::pending().await;
        };
        while access.valid(identity) {
            if access.changed.changed().await.is_err() {
                return;
            }
        }
    }
}
pub fn customer(ext: &axum::http::Extensions, h: &axum::http::HeaderMap, u: i64) -> bool {
    let Some(a) = ext.get::<Access>() else {
        return true;
    };
    let key = if h.contains_key("authorization") {
        None
    } else {
        h.get("x-api-key").and_then(|k| k.to_str().ok()).map(key_id)
    };
    a.permits(u, key.as_deref())
}
async fn check(
    State(live): State<Live>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    mut req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let access = {
        let p = live.policy();
        let peer = peer.ip().to_canonical();
        let ip = p.source(peer, req.headers()).ok_or(StatusCode::FORBIDDEN)?;
        if !p.allows(ip, None, None) {
            IP_DENIED.fetch_add(1, Ordering::Relaxed);
            return Err(StatusCode::FORBIDDEN);
        }
        Access {
            peer,
            ip,
            checked: p.version,
            proxied: p.trusted.contains(peer),
            changed: live.0.changed.subscribe(),
            live: live.clone(),
        }
    };
    req.extensions_mut().insert(access);
    Ok(next.run(req).await)
}
pub async fn protect(router: Router, reader: control::Reader) -> Result<Router> {
    Ok(match Live::load(reader).await? {
        Some(live) => router.layer(middleware::from_fn_with_state(live, check)),
        None => router,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn required_policy_and_socket_budgets() {
        let p = Policy::parse(r#"{"version":1,"connections":{"login_timeout_secs":2,
            "login_attempts":1,"private_changes_10s":1,"public_changes_10s":2}}"#).unwrap();
        assert!(p.validate_required(control::Reader::Oms).is_err());
        assert!(p.validate_required(control::Reader::Private).is_ok());
        assert!(Policy::default().validate_required(control::Reader::Public).is_err());
        let live = Live::default();
        live.install(p);
        let ip = "127.0.0.1".parse().unwrap();
        let a = Access { peer:ip, ip, checked:1, proxied:false,
            changed:live.0.changed.subscribe(),live };
        let mut b = ConnectionBudget::default();
        assert!(b.login(&a));
        assert!(!b.login(&a));
        assert!(b.change(&a,false));
        assert!(b.change(&a,true));
        assert!(ConnectionBudget::default().change(&a,false));
    }

    #[tokio::test]
    async fn idle_ban_and_recovery() {
        let live = Live::default();
        live.install(Policy::parse(r#"{"version":1}"#).unwrap());
        let ip = "127.0.0.1".parse().unwrap();
        let access = Access {
            peer: ip,
            ip,
            checked: 1,
            proxied: false,
            changed: live.0.changed.subscribe(),
            live: live.clone(),
        };
        let identity = Identity::from((7, None));
        let mut active = access.clone();
        let handle = tokio::spawn(async move { Access::revoked(Some(access), &identity).await });
        tokio::task::yield_now().await;
        assert!(!handle.is_finished());
        live.install(Policy::parse(r#"{"version":3,"users":{"7":[]}}"#).unwrap());
        live.install(Policy::parse(r#"{"version":2}"#).unwrap());
        assert_eq!(live.version(), 3);
        assert!(!active.valid(&Identity::from((7, None))));
        tokio::time::timeout(Duration::from_secs(1), handle)
            .await
            .unwrap()
            .unwrap();
    }
}
