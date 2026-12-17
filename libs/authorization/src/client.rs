use super::{
    feed::{Config, now},
    wire::{Interests, authorization_client::AuthorizationClient},
    *,
};
use arc_swap::ArcSwap;
use std::{
    net::SocketAddr,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
};
use tokio::sync::{Notify, watch};
use tokio_stream::wrappers::ReceiverStream;
use tonic::Request;

#[derive(Default)]
struct Desired {
    refs: HashMap<String, usize>,
    pending: HashMap<String, bool>,
    generation: u64,
}
pub struct View {
    desired: Mutex<Desired>,
    applied: watch::Sender<Option<u64>>,
    wake: Notify,
    pub state: ArcSwap<Snapshot>,
    pub gaps: AtomicU64,
    pub received: AtomicU64,
    pub changes: AtomicU64,
}
impl Default for View {
    fn default() -> Self {
        Self {
            desired: Mutex::default(),
            applied: watch::channel(None).0,
            wake: Notify::new(),
            state: ArcSwap::from_pointee(Snapshot::default()),
            gaps: 0.into(),
            received: 0.into(),
            changes: 0.into(),
        }
    }
}
pub struct Subscription {
    view: Arc<View>,
    targets: Vec<String>,
    pub(crate) generation: u64,
}
impl Drop for Subscription {
    fn drop(&mut self) {
        let mut d = self.view.desired.lock().unwrap();
        for target in self.targets.drain(..) {
            let count = d.refs.get_mut(&target).unwrap();
            *count -= 1;
            if *count == 0 {
                d.refs.remove(&target);
                d.pending.insert(target, false);
                d.generation += 1;
                self.view.wake.notify_one();
            }
        }
    }
}
impl View {
    pub fn target_count(&self) -> usize {
        self.desired.lock().unwrap().refs.len()
    }
    pub fn connected(&self) -> bool {
        self.applied.borrow().is_some()
    }
    pub(crate) fn acquire(self: &Arc<Self>, targets: Vec<String>) -> Subscription {
        let mut d = self.desired.lock().unwrap();
        for target in &targets {
            let count = d.refs.entry(target.clone()).or_default();
            *count += 1;
            if *count == 1 {
                d.pending.insert(target.clone(), true);
                d.generation += 1;
                self.wake.notify_one();
            }
        }
        Subscription {
            view: self.clone(),
            targets,
            generation: d.generation,
        }
    }
    pub async fn subscribe(self: &Arc<Self>, targets: Vec<String>) -> Result<Subscription> {
        let sub = self.acquire(targets);
        let mut applied = self.applied.subscribe();
        tokio::time::timeout(Duration::from_secs(5), async {
            applied
                .wait_for(|n| n.is_some_and(|v| v >= sub.generation))
                .await
                .map(|_| ())
        })
        .await??;
        ensure!(self.state.load().fresh(), "stale authorization");
        Ok(sub)
    }
    pub(crate) fn targets(&self, full: bool) -> Interests {
        let mut d = self.desired.lock().unwrap();
        let mut req = Interests {
            generation: d.generation,
            ..Default::default()
        };
        if full {
            req.add.extend(d.refs.keys().cloned());
            d.pending.clear();
        } else {
            for (target, add) in d.pending.drain() {
                if add {
                    req.add.push(target)
                } else {
                    req.remove.push(target)
                }
            }
        }
        req
    }
}

pub async fn connect(
    id: u16,
    token: impl Fn() -> Result<String> + Send + Sync + 'static,
) -> Result<Option<Arc<View>>> {
    let Some(config) = Config::load()? else {
        return Ok(None);
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let view = Arc::new(View::default());
    let worker = view.clone();
    std::thread::Builder::new()
        .name("account-sync".into())
        .spawn(move || {
            runtime.block_on(async move {
                let endpoints: Vec<_> = std::iter::once(config.grpc)
                    .chain(config.alternates)
                    .collect();
                for addr in endpoints.iter().cycle() {
                    if let Ok(secret) = token() {
                        let _ = follow(&worker, *addr, id, secret, &token).await;
                    }
                    worker.applied.send_replace(None);
                    worker.gaps.fetch_add(1, Relaxed);
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
        })?;
    Ok(Some(view))
}

async fn send(tx: &tokio::sync::mpsc::Sender<Interests>, req: Interests) -> Result<()> {
    let mut add = req.add.into_iter();
    let mut remove = req.remove.into_iter();
    loop {
        let part = Interests {
            generation: req.generation,
            add: add.by_ref().take(512).collect(),
            remove: remove.by_ref().take(512).collect(),
            more: add.len() + remove.len() > 0,
        };
        tx.send(part).await?;
        if add.len() + remove.len() == 0 {
            return Ok(());
        }
    }
}

async fn follow(
    view: &View,
    addr: SocketAddr,
    id: u16,
    secret: String,
    token: &(impl Fn() -> Result<String> + Sync),
) -> Result<()> {
    let channel = tonic::transport::Endpoint::from_shared(format!("http://{addr}"))?
        .connect_timeout(Duration::from_secs(1))
        .connect()
        .await?;
    let mut client = AuthorizationClient::new(channel);
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    let mut req = Request::new(ReceiverStream::new(rx));
    req.metadata_mut()
        .insert("x-lx-gateway", id.to_string().parse()?);
    let mut value = secret.parse::<tonic::metadata::AsciiMetadataValue>()?;
    value.set_sensitive(true);
    req.metadata_mut().insert("x-lx-credential", value);
    let mut stream = tokio::time::timeout(Duration::from_secs(1), client.watch(req))
        .await??
        .into_inner();
    let mut full = true;
    let mut pending = None;
    let mut rows = vec![];
    let mut initialized = false;
    let mut deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        tokio::select! {
            _=tokio::time::sleep_until(deadline)=>anyhow::bail!("authorization stream stalled"),
            _=async {if !full {view.wake.notified().await}}, if pending.is_none()=>{
                let delta=view.targets(full);
                if !full && delta.add.is_empty() && delta.remove.is_empty(){continue}
                full=false;
                pending=Some(delta.generation);
                tokio::time::timeout(Duration::from_secs(2),send(&tx,delta)).await??;
            }
            incoming=stream.message()=>{
                let Some(batch)=incoming? else {break};
                ensure!(token()?==secret);
                rows.extend(batch.changes);
                if batch.more {continue}
                let mut state=(**view.state.load()).clone();
                ensure!(initialized || batch.snapshot);
                state.apply(batch.version,batch.snapshot,batch.previous,&rows)?;
                let age=now().saturating_sub(batch.sampled_ms);
                ensure!(age<5000 && batch.sampled_ms<=now()+1000);
                state.loaded=Instant::now().checked_sub(Duration::from_millis(age));
                view.state.store(Arc::new(state));
                view.received.fetch_add(1,Relaxed);
                view.changes.fetch_add(rows.len() as u64,Relaxed);
                rows.clear();
                initialized=true;
                if pending==Some(batch.generation) {pending=None}
                view.applied.send_replace(Some(batch.generation));
                deadline=tokio::time::Instant::now()+Duration::from_secs(2);
            }
        }
    }
    Ok(())
}
