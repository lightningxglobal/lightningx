use super::{
    wire::{
        Batch, Interests,
        authorization_server::{Authorization, AuthorizationServer},
    },
    *,
};
use rdkafka::{
    ClientConfig, Message,
    consumer::{Consumer, StreamConsumer},
    producer::{FutureProducer, FutureRecord},
};
use ring::hmac;
use sqlx::PgPool;
use std::{
    net::SocketAddr,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    pub(super) grpc: SocketAddr,
    #[serde(default)]
    pub(super) alternates: Vec<SocketAddr>,
    #[serde(default)]
    brokers: String,
    #[serde(default)]
    topic: String,
    #[serde(default)]
    secret_env: String,
}
impl Config {
    pub(super) fn load() -> Result<Option<Self>> {
        let Some(p) = std::env::var_os("ACCOUNT_PROJECTION_CONFIG") else {
            return Ok(None);
        };
        let c: Self = serde_json::from_slice(&std::fs::read(p)?)?;
        ensure!(c.grpc.ip().is_loopback() && c.alternates.iter().all(|a| a.ip().is_loopback()));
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
const HEAD: &str = "SELECT revision FROM account_auth_head";
type Targets = HashMap<String, String>;
struct Source(PgPool, Check, tokio::sync::watch::Receiver<(i64, u64)>);

pub async fn serve(db: PgPool, check: Check) -> Result<()> {
    let Some(c) = Config::load()? else {
        return Ok(());
    };
    ensure!(!c.topic.is_empty() && !c.brokers.is_empty());
    let addr = c.grpc;
    let key = c.key()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let producer: FutureProducer = ClientConfig::new()
        .set("bootstrap.servers", &c.brokers)
        .set("message.timeout.ms", "2000")
        .set("linger.ms", "1")
        .create()?;
    let heads = follow(&c, db.clone())?;
    let source = Source(db.clone(), check, heads);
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
        Some(
            sqlx::query_scalar::<_, i64>(HEAD)
                .fetch_one(&mut *tx)
                .await?,
        )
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
}

// A notification wakes one database reader per Account replica. Only the committed
// database head can refresh gateway authorization, even after a broker reconnect.
fn follow(c: &Config, db: PgPool) -> Result<tokio::sync::watch::Receiver<(i64, u64)>> {
    let consumer: StreamConsumer = ClientConfig::new()
        .set("bootstrap.servers", &c.brokers)
        .set(
            "group.id",
            format!("{}.account.{}.{}", c.topic, std::process::id(), now()),
        )
        .set("auto.offset.reset", "latest")
        .set("enable.auto.commit", "false")
        .create()?;
    consumer.subscribe(&[&c.topic])?;
    let key = c.key()?;
    let topic = c.topic.clone();
    let wake = Arc::new(tokio::sync::Notify::new());
    let notify = wake.clone();
    tokio::spawn(async move {
        loop {
            match consumer.recv().await {
                Ok(msg) => {
                    let bytes = msg.payload().unwrap_or_default();
                    if bytes.len() > 32
                        && hmac::verify(&key, &bytes[32..], &bytes[..32]).is_ok()
                        && serde_json::from_slice::<(String, u64, i64, Vec<String>)>(&bytes[32..])
                            .is_ok_and(|(name, _, _, rows)| name == topic && !rows.is_empty())
                    {
                        notify.notify_one();
                    }
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    });
    let (tx, rx) = tokio::sync::watch::channel((-1, 0));
    tokio::spawn(async move {
        loop {
            let stamp = now();
            if let Ok(version) = sqlx::query_scalar::<_, i64>(HEAD).fetch_one(&db).await {
                if tx.send((version, stamp)).is_err() {
                    break;
                }
            }
            tokio::select! {
                _=wake.notified()=>{},
                _=tokio::time::sleep(Duration::from_millis(250))=>{},
            }
        }
    });
    Ok(rx)
}

#[tonic::async_trait]
impl Authorization for Source {
    type WatchStream = ReceiverStream<Result<Batch, Status>>;
    async fn watch(
        &self,
        req: Request<tonic::Streaming<Interests>>,
    ) -> Result<Response<Self::WatchStream>, Status> {
        let get = |name: &'static str| {
            req.metadata()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
        };
        let id = get("x-lx-gateway")
            .parse()
            .map_err(|_| Status::permission_denied("gateway"))?;
        let token = get("x-lx-credential").to_owned();
        if !(self.1)(id, &token) {
            return Err(Status::permission_denied("gateway"));
        }
        let check = self.1.clone();
        let mut progress = self.2.clone();
        let db = self.0.clone();
        let mut stream = req.into_inner();
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        tokio::spawn(async move {
            let mut targets = Targets::new();
            let mut cursor = -1;
            let mut generation = 0;
            let mut request = Interests::default();
            loop {
                if !check(id, &token) {
                    break;
                }
                let batch = tokio::select! {
                    _=tx.closed()=>break,
                    incoming=stream.message()=>{
                        let Ok(Some(part))=incoming else {break};
                        request.add.extend(part.add);
                        request.remove.extend(part.remove);
                        if part.more {continue}
                        generation=part.generation;
                        read(&db,&mut targets,cursor,std::mem::take(&mut request)).await
                    }
                    changed=progress.changed(), if cursor>=0 && request.add.is_empty() && request.remove.is_empty()=>{
                        if changed.is_err(){break}
                        let (head,sampled_ms)=*progress.borrow_and_update();
                        if head<cursor {continue}
                        if head==cursor || targets.is_empty() {
                            Ok(Batch{version:head,previous:cursor,sampled_ms,..Default::default()})
                        } else {
                            read(&db,&mut targets,cursor,Interests::default()).await
                        }
                    }
                };
                let Ok(mut batch) = batch else { break };
                batch.generation = generation;
                cursor = batch.version;
                let mut rows = std::mem::take(&mut batch.changes).into_iter();
                loop {
                    let mut part = batch.clone();
                    part.changes = rows.by_ref().take(256).collect();
                    part.more = rows.len() > 0;
                    if tx.send(Ok(part)).await.is_err() {
                        return;
                    }
                    if rows.len() == 0 {
                        break;
                    }
                }
            }
        });
        Ok(Response::new(ReceiverStream::new(rx)))
    }
}

// The owner suffix lets key baselines use account_public_keys_owner, while a
// deletion in the outbox carries only the fingerprint.
fn name(target: &str) -> &str {
    if target.starts_with("key:") || target.starts_with("session:") {
        target.rsplit_once(':').unwrap().0
    } else {
        target
    }
}

pub(super) fn select_rows(active: &Targets, rows: Vec<String>) -> Result<Vec<String>> {
    let mut selected = Vec::new();
    for raw in rows {
        let row: Row = serde_json::from_str(&raw)?;
        if active.contains_key(&format!("{}:{}", row.kind, row.id)) {
            selected.push(raw)
        }
    }
    Ok(selected)
}

async fn read(
    db: &PgPool,
    active: &mut Targets,
    previous: i64,
    request: Interests,
) -> Result<Batch> {
    let mut changes = Vec::new();
    for target in request.remove {
        let key = name(&target);
        active.remove(key);
        let (kind, id) = key
            .split_once(':')
            .ok_or_else(|| anyhow::anyhow!("target"))?;
        changes.push(serde_json::json!({"kind":kind,"id":id,"removed":true}).to_string());
    }
    for target in &request.add {
        active.insert(name(target).to_string(), target.clone());
    }
    let mut tx = db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let sampled_ms = now();
    let version: i64 = sqlx::query_scalar(HEAD).fetch_one(&mut *tx).await?;
    ensure!(version >= previous);
    let mut snapshot = previous < 0 || version - previous > 2048;
    if !snapshot && previous < version && !active.is_empty() {
        let rows:Vec<String>=sqlx::query_scalar("SELECT (change||jsonb_build_object('emitted',floor(extract(epoch FROM created_at)*1000)::bigint))::text FROM account_auth_outbox WHERE revision>$1 ORDER BY revision")
            .bind(previous).fetch_all(&mut *tx).await?;
        snapshot = rows.len() as i64 != version - previous;
        if !snapshot {
            changes.extend(select_rows(active, rows)?)
        }
    }
    let add = if snapshot {
        changes.clear();
        active.values().cloned().collect()
    } else {
        request.add
    };
    for chunk in add.chunks(512) {
        let mut principals = Vec::new();
        let (mut users, mut sessions, mut revoked, mut owners, mut keys) =
            (vec![], vec![], vec![], vec![], vec![]);
        for target in chunk {
            let (kind, id) = target
                .split_once(':')
                .ok_or_else(|| anyhow::anyhow!("target"))?;
            match kind {
                "user" => users.push(id.parse::<i64>()?),
                "session" => {
                    let (sid, owner) = id
                        .rsplit_once(':')
                        .ok_or_else(|| anyhow::anyhow!("owner"))?;
                    sessions.push(sid);
                    principals.push(owner.parse::<i64>()?);
                }
                "revoked" => revoked.push(id),
                "key" => {
                    let (fp, owner) = id.split_once(':').ok_or_else(|| anyhow::anyhow!("owner"))?;
                    keys.push(fp);
                    owners.push(owner.parse::<i64>()?);
                }
                _ => anyhow::bail!("unknown target"),
            }
        }
        let rows:Vec<String>=sqlx::query_scalar(
            "SELECT auth_user_row(u)::text FROM users u WHERE id=ANY($1)
             UNION ALL SELECT jsonb_build_object('kind','session','id',t.sid)::text
                FROM unnest($2::text[],$6::bigint[]) t(sid,owner)
                WHERE NOT EXISTS (SELECT 1 FROM account_sessions s JOIN users u ON u.id=s.user_id
                   WHERE s.sid=t.sid AND s.user_id=t.owner AND s.security_version=u.security_version
                   AND s.revoked_at IS NULL AND s.expires_at>now() AND s.last_seen>now()-interval '30 minutes')
             UNION ALL SELECT jsonb_build_object('kind','revoked','id',fingerprint)::text FROM account_revoked_keys
                WHERE fingerprint=ANY($3)
             UNION ALL SELECT auth_key_row(k)::text FROM account_public_keys k
                WHERE user_id=ANY($4) AND encode(sha256(convert_to(key_id,'UTF8')),'hex')=ANY($5)
                AND revoked_at IS NULL AND expires_at>now()")
            .bind(users).bind(sessions).bind(revoked).bind(owners).bind(keys).bind(principals)
            .fetch_all(&mut *tx).await?;
        changes.extend(rows);
    }
    tx.commit().await?;
    Ok(Batch {
        version,
        previous,
        snapshot,
        sampled_ms,
        changes,
        ..Default::default()
    })
}
