use super::{CatalogConfig, Handler, Snapshot, stream::Stream};
use crate::{
    CatalogEvent, Empty, EventRange, Version, catalog_service_client::CatalogServiceClient,
};
use anyhow::{Context, Result, ensure};
use arc_swap::ArcSwap;
use std::{
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};
use tokio::{
    task::JoinHandle,
    time::{self, sleep},
};
use tonic::transport::{Channel, Endpoint};

#[derive(Clone, Debug, serde::Serialize)]
pub struct CatalogStatus {
    pub grpc_connected: bool,
    pub redpanda_connected: bool,
    pub target_version: u64,
    pub downloaded_version: u64,
    pub delivered_version: u64,
    pub applied_version: u64,
    pub pending_updates: u64,
    pub last_update_time: SystemTime,
    pub last_error: Option<String>,
}

struct State {
    snapshot: ArcSwap<Snapshot>,
    status: Mutex<CatalogStatus>,
}

pub struct CatalogClient {
    state: Arc<State>,
    task: JoinHandle<()>,
}
impl Drop for CatalogClient {
    fn drop(&mut self) {
        self.task.abort();
    }
}

type Rpc = CatalogServiceClient<Channel>;
async fn rpc<T, F, Fut>(config: &CatalogConfig, call: F) -> Result<T>
where
    F: Fn(Rpc) -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let mut last = None;
    for url in &config.grpc_endpoints {
        let endpoint = Endpoint::from_shared(url.clone())?
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10));
        let client = Rpc::new(endpoint.connect_lazy()).max_decoding_message_size(u32::MAX as usize);
        match call(client).await {
            Ok(v) => return Ok(v),
            Err(err) => last = Some(err),
        }
    }
    Err(last.context("missing gRPC endpoint")?)
}

impl CatalogClient {
    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.state.snapshot.load_full()
    }
    pub fn version(&self) -> u64 {
        self.state.snapshot.load().version()
    }
    pub fn status(&self) -> CatalogStatus {
        let mut s = self.state.status.lock().unwrap().clone();
        s.pending_updates = s.target_version.saturating_sub(s.applied_version);
        if self.task.is_finished() {
            s.redpanda_connected = false;
            s.last_error = Some("catalog task stopped".into());
        }
        s
    }
    pub fn is_connected(&self) -> bool {
        self.status().redpanda_connected
    }
    pub async fn shutdown(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
    }

    /// Authority check for startup or a change of writer, never per order.
    pub async fn head_version(config: &CatalogConfig) -> Result<u64> {
        rpc(config, |mut c| async move {
            Ok(c.get_catalog_version(Empty {}).await?.into_inner().version)
        })
        .await
    }

    pub async fn download_version(config: &CatalogConfig, version: u64) -> Result<Snapshot> {
        rpc(config, |mut client| async move {
            let c = client.get_catalog(Version { version }).await?.into_inner();
            ensure!(
                version == 0 || c.version == version,
                "unexpected snapshot version"
            );
            Snapshot::new(c)
        })
        .await
    }

    pub async fn start(config: CatalogConfig) -> Result<Self> {
        let (client, ()) = Self::start_with(config, 0, |_| {
            Ok((|_: &Snapshot, _: &CatalogEvent| Ok(true), ()))
        })
        .await?;
        Ok(client)
    }

    /// The factory builds a background handler and returns the service's
    /// handles (for example a Vec<Worker<T>>). Zero requests the latest state.
    pub async fn start_with<H: Handler, T>(
        config: CatalogConfig,
        version: u64,
        init: impl FnOnce(&Snapshot) -> Result<(H, T)>,
    ) -> Result<(Self, T)> {
        config.validate()?;
        let stream = Stream::new(&config.redpanda)?;
        // Capture P before downloading. All records before P were committed in PG.
        let (offset, snapshot, target) = loop {
            let attempt = async {
                let (_, p) = stream.bounds().await?;
                let snapshot = Self::download_version(&config, version).await?;
                let target = if version == 0 {
                    snapshot.version()
                } else {
                    Self::head_version(&config).await?
                };
                ensure!(target >= snapshot.version(), "catalog head behind snapshot");
                stream.assign(p)?;
                Ok::<_, anyhow::Error>((p, snapshot, target))
            }
            .await;
            match attempt {
                Ok(pair) => break pair,
                Err(e)
                    if version != 0
                        && e.downcast_ref::<tonic::Status>()
                            .is_some_and(|s| s.code() == tonic::Code::NotFound) =>
                {
                    return Err(e);
                }
                Err(error) => {
                    tracing::warn!(%error,"catalog startup retry");
                    sleep(config.retry()).await;
                }
            }
        };
        let (handler, handles) = init(&snapshot)?;
        let v = snapshot.version();
        let state = Arc::new(State {
            snapshot: ArcSwap::from_pointee(snapshot),
            status: Mutex::new(CatalogStatus {
                grpc_connected: true,
                redpanda_connected: true,
                target_version: target,
                downloaded_version: v,
                delivered_version: v,
                applied_version: v,
                pending_updates: 0,
                last_update_time: SystemTime::now(),
                last_error: None,
            }),
        });
        let mut session = Session {
            config,
            handler,
            state: state.clone(),
        };
        let task = tokio::spawn(async move { session.run(stream, offset, target).await });
        Ok((Self { state, task }, handles))
    }
}

struct Session<H> {
    config: CatalogConfig,
    state: Arc<State>,
    handler: H,
}

impl<H: Handler> Session<H> {
    fn version(&self) -> u64 {
        self.state.snapshot.load().version()
    }
    fn refresh(&mut self) {
        self.handler.reclaim();
        let v = self.version();
        let applied = self.handler.applied_version(v);
        self.state.status.lock().unwrap().applied_version = applied;
    }
    fn error(&self, e: &anyhow::Error) {
        let mut s = self.state.status.lock().unwrap();
        let message = e.to_string();
        if s.last_error.as_ref() != Some(&message) {
            tracing::warn!(error=%message,"catalog update delayed");
        }
        s.last_error = Some(message);
    }

    async fn deliver(&mut self, event: CatalogEvent) -> Result<()> {
        if event.version <= self.version() {
            return Ok(());
        }
        let next = self.state.snapshot.load().advance(&event)?;
        self.state.status.lock().unwrap().downloaded_version = event.version;
        loop {
            self.refresh();
            match self.handler.try_deliver(&next, &event) {
                Ok(true) => break,
                Ok(false) => sleep(Duration::from_millis(1)).await,
                Err(e) => {
                    self.error(&e);
                    sleep(self.config.retry()).await;
                }
            }
        }
        self.state.snapshot.store(Arc::new(next));
        self.refresh();
        let mut s = self.state.status.lock().unwrap();
        s.delivered_version = event.version;
        s.last_update_time = SystemTime::now();
        s.last_error = None;
        Ok(())
    }

    fn observe(&self, v: u64) {
        let mut s = self.state.status.lock().unwrap();
        s.target_version = s.target_version.max(v);
    }
    async fn catch_up(&mut self, through: u64) -> Result<()> {
        while self.version() < through {
            let after = self.version();
            let page = rpc(&self.config, |mut c| async move {
                Ok(c.get_catalog_events(EventRange {
                    after_version: after,
                    through_version: through,
                })
                .await?
                .into_inner())
            })
            .await;
            self.state.status.lock().unwrap().grpc_connected = page.is_ok();
            let page = page?;
            ensure!(
                !page.events.is_empty(),
                "catalog history unavailable after {after}"
            );
            for event in page.events {
                ensure!(
                    event.version == self.version() + 1 && event.version <= through,
                    "broken catalog history"
                );
                self.deliver(event).await?;
            }
        }
        Ok(())
    }

    async fn receive(&mut self, event: CatalogEvent) -> Result<()> {
        ensure!(event.version > 0, "zero catalog version");
        self.observe(event.version);
        self.catch_up(event.version - 1).await?;
        self.deliver(event).await
    }

    async fn reconcile(&mut self) -> Result<()> {
        let head = CatalogClient::head_version(&self.config).await;
        self.state.status.lock().unwrap().grpc_connected = head.is_ok();
        let head = head?;
        self.observe(head);
        self.catch_up(head).await
    }

    async fn run(&mut self, stream: Stream, mut offset: i64, target: u64) {
        let mut checks =
            time::interval(Duration::from_millis(self.config.version_check_interval_ms));
        checks.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
        let mut reclaim = time::interval(Duration::from_millis(50));
        checks.tick().await;
        let mut assigned = match self.catch_up(target).await {
            Ok(()) => true,
            Err(e) => {
                self.error(&e);
                false
            }
        };
        self.state.status.lock().unwrap().redpanda_connected = assigned;
        'session: loop {
            // Preserve the in-flight broker operation across timer ticks. A broker
            // timeout must not stall gRPC gap repair or the return queues.
            let retry = self.config.retry();
            let source = &stream;
            let broker = async move {
                if assigned {
                    source.next().await.map(Incoming::Event)
                } else {
                    sleep(retry).await;
                    source.bounds().await.map(Incoming::Bounds)
                }
            };
            tokio::pin!(broker);
            let incoming = loop {
                tokio::select! {
                    _ = reclaim.tick() => self.refresh(),
                    _ = checks.tick() => {
                        if let Err(e) = self.reconcile().await { self.error(&e); }
                        if assigned && !self.state.status.lock().unwrap().redpanda_connected {
                            // Probe even an idle partition after a disconnect.
                            assigned = false;
                            continue 'session;
                        }
                    }
                    item = &mut broker => break item,
                }
            };
            // Transport notifications do not consume an offset. librdkafka
            // reconnects automatically. Reassigning for each queued notification
            // delays real records behind a backlog of stale disconnects.
            if let Err(e) = &incoming {
                if assigned && super::stream::transport_error(e) {
                    self.state.status.lock().unwrap().redpanda_connected = false;
                    self.error(e);
                    continue;
                }
            }
            let result = async {
                match incoming? {
                    Incoming::Event((next, event)) => {
                        self.receive(event).await?;
                        offset = next;
                    }
                    Incoming::Bounds((low, high)) => {
                        self.catch_up(target).await?;
                        if offset < low || offset > high {
                            self.reconcile().await?;
                            offset = high;
                        }
                        stream.assign(offset)?;
                    }
                }
                Ok::<_, anyhow::Error>(())
            }
            .await;
            assigned = result.is_ok();
            self.state.status.lock().unwrap().redpanda_connected = assigned;
            if let Err(e) = result {
                self.error(&e);
            }
        }
    }
}

enum Incoming {
    Event((i64, CatalogEvent)),
    Bounds((i64, i64)),
}
