use super::{
    wire::{
        Batch, Cursor,
        authorization_client::AuthorizationClient,
        authorization_server::{Authorization, AuthorizationServer},
    },
    *,
};
use arc_swap::ArcSwap;
use rdkafka::{
    ClientConfig, Message,
    consumer::{Consumer, StreamConsumer},
    producer::{FutureProducer, FutureRecord},
};
use ring::hmac;
use sqlx::PgPool;
use std::{
    net::SocketAddr,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::{SystemTime, UNIX_EPOCH},
};
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    grpc: SocketAddr,
    brokers: String,
    topic: String,
    secret_env: String,
}
impl Config {
    fn load() -> Result<Option<Self>> {
        let Some(p) = std::env::var_os("ACCOUNT_PROJECTION_CONFIG") else {
            return Ok(None);
        };
        let c: Self = serde_json::from_slice(&std::fs::read(p)?)?;
        ensure!(c.grpc.ip().is_loopback() && !c.topic.is_empty() && !c.brokers.is_empty());
        Ok(Some(c))
    }
    fn key(&self) -> Result<hmac::Key> {
        let s = std::env::var(&self.secret_env)?;
        ensure!(s.len() >= 32);
        Ok(hmac::Key::new(hmac::HMAC_SHA256, s.as_bytes()))
    }
}
pub fn credentials() -> Result<String> {
    let value = match std::env::var_os("GATEWAY_ACCOUNT_TOKEN_FILE") {
        Some(p) => std::fs::read_to_string(p)?.trim().to_owned(),
        None => std::env::var("GATEWAY_ACCOUNT_TOKEN")?,
    };
    ensure!(
        value.len() == 64 && value.bytes().all(|x| x.is_ascii_hexdigit()),
        "invalid gateway token"
    );
    Ok(value)
}
type Check = Arc<dyn Fn(u16, &str) -> bool + Send + Sync>;
struct Source(PgPool, Check);
const HEAD: &str = "SELECT revision FROM account_auth_head";
#[tonic::async_trait]
impl Authorization for Source {
    type ReadStream = ReceiverStream<Result<Batch, Status>>;
    async fn read(&self, req: Request<Cursor>) -> Result<Response<Self::ReadStream>, Status> {
        let get = |k: &'static str| {
            req.metadata()
                .get(k)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
        };
        if !get("x-lx-gateway")
            .parse()
            .is_ok_and(|id| (self.1)(id, get("x-lx-credential")))
        {
            return Err(Status::permission_denied("gateway"));
        }
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        let db = self.0.clone();
        let after = req.into_inner().after;
        tokio::spawn(async move {
            if !matches!(
                tokio::time::timeout(Duration::from_secs(60), read(&db, after, &tx)).await,
                Ok(Ok(()))
            ) {
                let _ = tx
                    .send(Err(Status::unavailable("snapshot unavailable")))
                    .await;
            }
        });
        Ok(Response::new(ReceiverStream::new(rx)))
    }
}
async fn read(
    db: &PgPool,
    after: i64,
    send: &tokio::sync::mpsc::Sender<Result<Batch, Status>>,
) -> Result<()> {
    let mut tx = db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let version: i64 = sqlx::query_scalar(HEAD).fetch_one(&mut *tx).await?;
    ensure!(version >= after);
    if after >= 0 && version - after <= 2048 {
        let changes:Vec<String>=sqlx::query_scalar("SELECT (change||jsonb_build_object('emitted',floor(extract(epoch FROM created_at)*1000)::bigint))::text FROM account_auth_outbox WHERE revision>$1 ORDER BY revision").bind(after).fetch_all(&mut *tx).await?;
        if changes.len() as i64 == version - after {
            tx.commit().await?;
            send.send(Ok(Batch {
                version,
                snapshot: false,
                changes,
            }))
            .await?;
            return Ok(());
        }
    }
    sqlx::query("DECLARE auth_rows CURSOR FOR SELECT change::text FROM account_auth_snapshot")
        .execute(&mut *tx)
        .await?;
    loop {
        let changes: Vec<String> = sqlx::query_scalar("FETCH 512 FROM auth_rows")
            .fetch_all(&mut *tx)
            .await?;
        let done = changes.len() < 512;
        send.send(Ok(Batch {
            version,
            snapshot: true,
            changes,
        }))
        .await?;
        if done {
            break;
        }
    }
    tx.commit().await?;
    Ok(())
}

pub async fn serve(db: PgPool, check: Check) -> Result<()> {
    let Some(c) = Config::load()? else {
        return Ok(());
    };
    let addr = c.grpc;
    let key = c.key()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let producer: FutureProducer = ClientConfig::new()
        .set("bootstrap.servers", &c.brokers)
        .set("message.timeout.ms", "2000")
        .set("linger.ms", "1")
        .create()?;
    let source = Source(db.clone(), check);
    tokio::spawn(async move {
        if tonic::transport::Server::builder()
            .add_service(AuthorizationServer::new(source))
            .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener))
            .await
            .is_err()
        {
            tracing::error!("authorization listener stopped")
        }
    });
    tokio::spawn(async move {
        let mut beat = Instant::now();
        loop {
            let wait = match publish(&db, &producer, &c.topic, &key, &mut beat).await {
                Ok(true) => 0,
                Ok(false) => 20,
                Err(e) => {
                    tracing::warn!(%e,"authorization publish failed");
                    500
                }
            };
            tokio::time::sleep(Duration::from_millis(wait)).await;
        }
    });
    Ok(())
}
pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn should_attest(head: Option<i64>, last: Option<i64>) -> bool {
    head.is_some() && (last.is_none() || last == head)
}

async fn publish(
    db: &PgPool,
    p: &FutureProducer,
    topic: &str,
    key: &hmac::Key,
    beat: &mut Instant,
) -> Result<bool> {
    let mut tx = db.begin().await?;
    if !sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_xact_lock(29082026)")
        .fetch_one(&mut *tx)
        .await?
    {
        return Ok(false);
    }
    let stamp = now();
    // Cap the batch at the sampled head so concurrent commits cannot starve heartbeats.
    let head = if beat.elapsed() >= Duration::from_millis(500) {
        Some(sqlx::query_scalar::<_, i64>(HEAD).fetch_one(&mut *tx).await?)
    } else {
        None
    };
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT revision,(change||jsonb_build_object('emitted',floor(extract(epoch FROM created_at)*1000)::bigint))::text
         FROM account_auth_outbox WHERE published_at IS NULL AND revision <= $1 ORDER BY revision LIMIT 256"
    ).bind(head.unwrap_or(i64::MAX)).fetch_all(&mut *tx).await?;
    let full = rows.len() == 256;
    let last = rows.last().map(|r| r.0);
    if let Some(version) = last {
        let changes: Vec<_> = rows.into_iter().map(|(_, v)| v).collect();
        send_batch(p, topic, key, stamp, version, &changes).await?;
        sqlx::query("UPDATE account_auth_outbox SET published_at=now() WHERE published_at IS NULL AND revision<=$1").bind(version).execute(&mut *tx).await?;
    }
    if should_attest(head, last) {
        send_batch(p, topic, key, stamp, head.unwrap(), &[]).await?;
        *beat = Instant::now();
    }
    tx.commit().await?;
    Ok(full)
}

async fn send_batch(
    p: &FutureProducer,
    topic: &str,
    key: &hmac::Key,
    stamp: u64,
    version: i64,
    changes: &[String],
) -> Result<()> {
    let payload = serde_json::to_vec(&(topic, stamp, version, &changes))?;
    let tag = hmac::sign(key, &payload);
    let data = [tag.as_ref(), &payload].concat();
    p.send(
        FutureRecord::to(topic).key("account").payload(&data),
        Duration::ZERO,
    )
    .await
    .map_err(|(e, _)| e)?;
    Ok(())
}

pub struct View {
    pub wake: tokio::sync::Notify,
    pub state: ArcSwap<Snapshot>,
    pub gaps: AtomicU64,
    pub received: AtomicU64,
}
type Client = AuthorizationClient<tonic::transport::Channel>;
async fn refresh(
    client: &mut Client,
    id: u16,
    view: &View,
    token: &(impl Fn() -> Result<String> + Sync),
) -> Result<()> {
    let mut s = (**view.state.load()).clone();
    loop {
        let started = Instant::now();
        let mut req = Request::new(Cursor { after: s.version });
        req.metadata_mut()
            .insert("x-lx-gateway", id.to_string().parse()?);
        let mut secret = token()?.parse::<tonic::metadata::AsciiMetadataValue>()?;
        secret.set_sensitive(true);
        req.metadata_mut().insert("x-lx-credential", secret);
        let mut stream = client.read(req).await?.into_inner();
        let first = stream
            .message()
            .await?
            .ok_or_else(|| anyhow::anyhow!("missing batch"))?;
        let full = first.snapshot;
        s.apply(first.version, full, &first.changes)?;
        while let Some(next) = stream.message().await? {
            ensure!(full && next.snapshot && next.version == s.version);
            for change in next.changes {
                s.insert(&change)?;
            }
        }
        if !full {
            s.loaded = Some(started);
            ensure!(s.fresh());
            // The broker may have overtaken this request while the RPC awaited I/O.
            // Both writers run on the SDK's single thread. Do not yield before store.
            let current = view.state.load();
            if s.version >= current.version {
                s.loaded = s.loaded.max(current.loaded);
                view.state.store(Arc::new(s));
            }
            return Ok(());
        }
    }
}
fn bus(view: &View, topic: &str, key: &hmac::Key, data: &[u8]) -> Result<()> {
    ensure!(data.len() > 32);
    hmac::verify(key, &data[32..], &data[..32]).map_err(|_| anyhow::anyhow!("signature"))?;
    let (name, stamp, version, rows): (String, u64, i64, Vec<String>) =
        serde_json::from_slice(&data[32..])?;
    ensure!(name == topic);
    let mut s = (**view.state.load()).clone();
    if version < s.version || version == s.version && !rows.is_empty() {
        return Ok(());
    }
    s.apply(version, false, &rows)?;
    // Only an empty signed watermark attests to the publisher's current head.
    if let Some(age) = now()
        .checked_sub(stamp)
        .filter(|age| rows.is_empty() && *age < 5000)
    {
        s.loaded = s
            .loaded
            .max(Instant::now().checked_sub(Duration::from_millis(age)));
    }
    view.state.store(Arc::new(s));
    view.received.fetch_add(1, Relaxed);
    Ok(())
}
pub async fn connect(
    id: u16,
    token: impl Fn() -> Result<String> + Send + Sync + 'static,
) -> Result<Option<Arc<View>>> {
    let Some(c) = Config::load()? else {
        return Ok(None);
    };
    // Keep broker, RPC and shard rebuilds off the socket runtime.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("account-sync".into())
        .spawn(move || {
            runtime.block_on(async move {
                let result = start(c, id, token).await;
                match result {
                    Ok((view, task)) => {
                        if tx.send(Ok(Some(view))).is_ok() {
                            let _ = task.await;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e));
                    }
                }
            });
        })?;
    rx.await?
}
async fn start(
    c: Config,
    id: u16,
    token: impl Fn() -> Result<String> + Send + Sync + 'static,
) -> Result<(Arc<View>, tokio::task::JoinHandle<()>)> {
    let key = c.key()?;
    let mut client = Client::new(
        tonic::transport::Endpoint::from_shared(format!("http://{}", c.grpc))?
            .connect_timeout(Duration::from_secs(1))
            .connect_lazy(),
    );
    let consumer: StreamConsumer = ClientConfig::new()
        .set("bootstrap.servers", &c.brokers)
        .set("group.id", format!("{}.gateway.{id}", c.topic))
        .set("auto.offset.reset", "latest")
        .set("enable.auto.commit", "false")
        .create()?;
    consumer.subscribe(&[&c.topic])?;
    let view = Arc::new(View {
        wake: tokio::sync::Notify::new(),
        state: ArcSwap::from_pointee(Snapshot::default()),
        gaps: 0.into(),
        received: 0.into(),
    });
    let end = Instant::now() + Duration::from_secs(65);
    loop {
        if matches!(
            tokio::time::timeout(
                Duration::from_secs(62),
                refresh(&mut client, id, &view, &token)
            )
            .await,
            Ok(Ok(()))
        ) {
            break;
        }
        ensure!(Instant::now() < end, "authorization startup unavailable");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let worker = view.clone();
    let task = tokio::spawn(async move {
        let broker = async {
            loop {
                match consumer.recv().await {
                    Ok(m) => {
                        if bus(&worker, &c.topic, &key, m.payload().unwrap_or_default()).is_err() {
                            worker.gaps.fetch_add(1, Relaxed);
                            worker.wake.notify_one();
                        }
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                }
            }
        };
        let rpc = async {
            let mut tick = tokio::time::interval(Duration::from_millis(250));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _=tick.tick()=>{},
                    _=worker.wake.notified()=>{},
                }
                let _ = tokio::time::timeout(
                    Duration::from_secs(62),
                    refresh(&mut client, id, &worker, &token),
                )
                .await;
            }
        };
        tokio::join!(broker, rpc);
    });
    Ok((view, task))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sustained_changes_do_not_suppress_watermarks() {
        assert!(should_attest(Some(11), Some(11)));
        assert!(should_attest(Some(11), None));
        assert!(!should_attest(Some(11), Some(10)));
        assert!(!should_attest(None, Some(11)));
    }

    #[test]
    fn signed_bus_requires_contiguous_data_and_a_current_watermark() {
        let key = hmac::Key::new(hmac::HMAC_SHA256, b"test");
        let view = View {
            state: ArcSwap::from_pointee(Snapshot {
                version: 0,
                ..Snapshot::default()
            }),
            wake: tokio::sync::Notify::new(),
            gaps: 0.into(),
            received: 0.into(),
        };
        let send = |stamp: u64, n: i64, rows: &[&str]| {
            let payload = serde_json::to_vec(&("events", stamp, n, rows)).unwrap();
            let tag = hmac::sign(&key, &payload);
            bus(&view, "events", &key, &[tag.as_ref(), &payload].concat())
        };
        assert!(bus(&view, "events", &key, &[0; 64]).is_err());
        assert!(send(now(), 2, &[]).is_err());
        send(now(), 1, &[r#"{"kind":"session","id":"sid"}"#]).unwrap();
        assert!(view.state.load().ended("sid"));
        send(now() - 6000, 1, &[]).unwrap();
        assert!(!view.state.load().fresh());
        send(now(), 1, &[]).unwrap();
        assert!(view.state.load().fresh());
        send(
            now(),
            1,
            &[r#"{"kind":"session","id":"sid","removed":true}"#],
        )
        .unwrap();
        assert!(view.state.load().ended("sid"));
    }
}
