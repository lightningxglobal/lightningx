// Internal snapshot server and transactional notification outbox.
use super::*;
use rdkafka::{
    ClientConfig,
    consumer::{Consumer, StreamConsumer},
    producer::{FutureProducer, FutureRecord},
};
use sqlx::PgPool;
use std::{env, time::Duration};
use tonic::{Request, Response, Status};
mod rpc {
    tonic::include_proto!("limits");
}
pub use rpc::Reader;
pub(crate) use rpc::Sample;
use rpc::{
    Cursor, Document,
    rules_server::{Rules, RulesServer},
};
use serde_json::{Value, json};

fn broker() -> Result<(ClientConfig, String)> {
    let mut c = ClientConfig::new();
    c.set("bootstrap.servers", env::var("LIMIT_BROKERS")?);
    let topic = env::var("LIMIT_TOPIC")?;
    ensure!(!topic.is_empty(), "empty policy topic");
    Ok((c, topic))
}
pub(crate) fn subscribe() -> Result<StreamConsumer> {
    let (mut c, t) = broker()?;
    let name = env::var("LIMIT_INSTANCE")?;
    ensure!(!name.is_empty(), "unique LIMIT_INSTANCE required");
    let rx: StreamConsumer = c
        .set("group.id", format!("limits-{name}"))
        .set("enable.auto.commit", "false")
        .set("auto.offset.reset", "latest")
        .create()?;
    rx.subscribe(&[&t])?;
    Ok(rx)
}
fn token() -> Result<String> {
    let t = env::var("LIMIT_TOKEN")?;
    ensure!(t.len() >= 32 && t.is_ascii(), "invalid policy token");
    Ok(t)
}
pub(crate) async fn download(url: String, version: u64, reader: Reader) -> Result<String> {
    let endpoint = tonic::transport::Endpoint::from_shared(url)?
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(4));
    let mut client = rpc::rules_client::RulesClient::new(endpoint.connect().await?)
        .max_decoding_message_size(64 << 20);
    let mut req = Request::new(Cursor {
        version,
        reader: reader as i32,
    });
    req.metadata_mut()
        .insert("authorization", token()?.parse()?);
    Ok(String::from_utf8(
        client.snapshot(req).await?.into_inner().json,
    )?)
}
pub(crate) async fn report(url:&str, sample:Sample)->Result<()> {
    let channel=tonic::transport::Endpoint::from_shared(url.to_owned())?
        .connect_timeout(Duration::from_secs(2)).timeout(Duration::from_secs(2)).connect().await?;
    let mut request=Request::new(sample);
    request.metadata_mut().insert("authorization",token()?.parse()?);
    rpc::rules_client::RulesClient::new(channel).report(request).await?;
    Ok(())
}

struct Service {
    db: PgPool,
    token: String,
}
#[tonic::async_trait]
impl Rules for Service {
    async fn report(&self, r:Request<Sample>)->Result<Response<rpc::Empty>, Status>{
        if r.metadata().get("authorization").and_then(|v|v.to_str().ok())!=Some(&self.token) {
            return Err(Status::unauthenticated("denied"));
        }
        let s=r.into_inner();
        let kind=Reader::try_from(s.reader).map_err(|_|Status::invalid_argument("reader"))?.as_str_name();
        if s.instance.is_empty() || s.instance.len()>128 || s.version<=0 {
            return Err(Status::invalid_argument("invalid instance or version"));
        }
        sqlx::query("INSERT INTO admission_instances(kind,instance,version,loaded_at,refreshed_at,denied_ip,denied_10s,denied_60s)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(kind,instance) DO UPDATE SET
            version=$3,loaded_at=$4,refreshed_at=$5,denied_ip=$6,denied_10s=$7,denied_60s=$8,received_at=now()")
            .bind(kind).bind(s.instance).bind(s.version).bind(s.loaded_at).bind(s.refreshed_at)
            .bind(s.denied_ip).bind(s.denied_short).bind(s.denied_long)
            .execute(&self.db).await.map_err(|_|Status::unavailable("report unavailable"))?;
        Ok(Response::new(rpc::Empty{}))
    }

    async fn snapshot(&self, r: Request<Cursor>) -> Result<Response<Document>, Status> {
        if r.metadata()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            != Some(&self.token)
        {
            return Err(Status::unauthenticated("denied"));
        }
        let cursor = r.into_inner();
        let omit: &[&str] = match cursor.reader() {
            Reader::Public => &["users", "keys", "order_rate_limit", "cancel_rate_limit", "cancel_all_rate_limit"],
            Reader::Private => &["order_rate_limit", "cancel_rate_limit", "cancel_all_rate_limit"],
            Reader::Oms => &["users", "keys", "trusted_proxies", "deny", "connections"],
        };
        let body = sqlx::query_scalar::<_, String>(
            "SELECT (body::jsonb - $1::text[])::text FROM admission_policies
             WHERE version > $2 ORDER BY version DESC LIMIT 1",
        )
        .bind(omit)
        .bind(cursor.version as i64)
        .fetch_optional(&self.db)
        .await
        .map_err(|_| Status::unavailable("policy unavailable"))?;
        Ok(Response::new(Document {
            json: body.unwrap_or_default().into_bytes(),
        }))
    }
}

pub enum Owner {
    Admin,
    Account,
}
fn merge(mut current: Value, input: Value, owner: Owner, version: i64) -> Result<String> {
    let fields = input
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("expected policy object"))?;
    ensure!(!fields.is_empty(), "empty policy");
    for (k, v) in fields {
        match (&owner, k.as_str()) {
            (Owner::Account, "users" | "keys") | (Owner::Admin, "deny" | "trusted_proxies" | "connections") => {
                current[k] = v.clone()
            }
            (Owner::Account, "user_tiers") => current["order_rate_limit"]["user_tiers"] = v.clone(),
            (Owner::Admin, "order_rate_limit" | "cancel_rate_limit" | "cancel_all_rate_limit") => {
                ensure!(
                    v.is_object() && v.get("user_tiers").is_none(),
                    "user_tiers belongs to Account"
                );
                let tiers = current[k]
                    .get("user_tiers")
                    .cloned()
                    .unwrap_or(json!({}));
                current[k] = v.clone();
                current[k]["user_tiers"] = tiers;
            }
            _ => anyhow::bail!("unsupported policy field for owner"),
        }
    }
    current["version"] = json!(version);
    let body = current.to_string();
    Policy::parse(&body)?;
    Ok(body)
}
async fn publish(db: PgPool, producer: FutureProducer, topic: String) -> Result<()> {
    while let Some(v) = sqlx::query_scalar::<_, i64>(
        "SELECT version FROM admission_policies WHERE NOT sent ORDER BY version LIMIT 1",
    )
    .fetch_optional(&db)
    .await?
    {
        producer
            .send(
                FutureRecord::to(&topic)
                    .key("policy")
                    .payload(&v.to_be_bytes()),
                Duration::from_secs(2),
            )
            .await
            .map_err(|(e, _)| e)?;
        sqlx::query("UPDATE admission_policies SET sent=true WHERE version=$1")
            .bind(v)
            .execute(&db)
            .await?;
    }
    Ok(())
}
pub async fn start(owner: Owner) -> Result<bool> {
    let input = env::var("LIMIT_IMPORT").ok();
    let addr = env::var("LIMIT_LISTEN")
        .ok()
        .filter(|_| matches!(owner, Owner::Admin));
    if input.is_none() && addr.is_none() {
        return Ok(false);
    }
    let db = PgPool::connect(&env::var("DATABASE_URL")?).await?;
    sqlx::query("CREATE TABLE IF NOT EXISTS admission_policies(version bigint PRIMARY KEY, body text NOT NULL, sent boolean NOT NULL DEFAULT false)").execute(&db).await?;
    if let Some(file) = input {
        let data = serde_json::from_slice(&tokio::fs::read(file).await?)?;
        let mut tx = db.begin().await?;
        sqlx::query("LOCK TABLE admission_policies IN EXCLUSIVE MODE")
            .execute(&mut *tx)
            .await?;
        let (v, previous) = sqlx::query_as::<_, (i64, String)>(
            "SELECT version,body FROM admission_policies ORDER BY version DESC LIMIT 1",
        )
        .fetch_optional(&mut *tx)
        .await?
        .unwrap_or((0, "{}".into()));
        let body = merge(serde_json::from_str(&previous)?, data, owner, v + 1)?;
        sqlx::query("INSERT INTO admission_policies(version,body) VALUES($1,$2)")
            .bind(v + 1)
            .bind(body)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        println!("policy version {} committed", v + 1);
        return Ok(true);
    }
    let listener = tokio::net::TcpListener::bind(addr.unwrap()).await?;
    let svc = Service {
        db: db.clone(),
        token: token()?,
    };
    let (mut cfg, topic) = broker()?;
    let producer: FutureProducer = cfg.set("message.timeout.ms", "3000").create()?;
    tokio::spawn(async move {
        loop {
            if let Err(e) = publish(db.clone(), producer.clone(), topic.clone()).await {
                tracing::warn!(%e,"policy notification pending");
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    });
    let server = tonic::transport::Server::builder()
        .add_service(RulesServer::new(svc))
        .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener));
    if env::var_os("ADMIN_ADDR").is_none() {
        server.await?;
        return Ok(true);
    }
    tokio::spawn(async move {
        if let Err(e) = server.await {
            tracing::error!(%e,"policy server stopped");
        }
    });
    Ok(false)
}

#[test]
fn ownership() {
    let admin = merge(
        json!({}),
        json!({"order_rate_limit":{"enabled":true,"default":{"orders_10s":1,"orders_60s":2}}}),
        Owner::Admin,
        1,
    )
    .unwrap();
    let old = serde_json::from_str(&admin).unwrap();
    assert!(merge(old, json!({"deny":[]}), Owner::Account, 2).is_err());
    assert!(merge(json!({}), json!({"users":{}}), Owner::Admin, 2).is_err());
}

#[test]
fn independent_policy_views_preserve_empty_whitelists() {
    let all = json!({"version":8,"deny":["192.0.2.1"],"users":{"42":[]},"order_rate_limit":{"enabled":true,"user_tiers":{"42":"gold"}}});
    let global = view(&all, Owner::Admin);
    assert!(global.get("users").is_none());
    assert!(global["order_rate_limit"].get("user_tiers").is_none());
    let account = view(&all, Owner::Account);
    assert_eq!(account, json!({"users":{"42":[]},"user_tiers":{"42":"gold"}}));
    assert!(merge(all,json!({"order_rate_limit":{"user_tiers":{}}}),Owner::Admin,9).is_err());
}

fn view(all: &Value, owner: Owner) -> Value {
    let mut result = json!({});
    match owner {
        Owner::Account => {
            for key in ["users","keys"] {
                if let Some(v)=all.get(key){result[key]=v.clone();}
            }
            if let Some(tiers)=all["order_rate_limit"].get("user_tiers"){result["user_tiers"]=tiers.clone();}
        }
        Owner::Admin => {
            for key in ["deny","connections","trusted_proxies","order_rate_limit","cancel_rate_limit","cancel_all_rate_limit"] {
                if let Some(v)=all.get(key){
                    let mut value=v.clone();
                    if let Some(fields)=value.as_object_mut(){fields.remove("user_tiers");}
                    result[key]=value;
                }
            }
        }
    }
    result
}

pub async fn snapshot(db:&PgPool,owner:Owner)->Result<Value>{
    let (version,body,sent)=sqlx::query_as::<_,(i64,String,bool)>("SELECT version,body,sent FROM admission_policies ORDER BY version DESC LIMIT 1")
        .fetch_optional(db).await?.unwrap_or((0,"{}".into(),false));
    Ok(json!({"version":version,"body":view(&serde_json::from_str(&body)?,owner),"sent":sent}))
}

// Both owners append to the same stream. The lock covers only management writes.
pub async fn change(conn:&mut sqlx::PgConnection,owner:Owner,base:i64,input:Value,operation:&str)->Result<Option<i64>>{
    sqlx::query("LOCK TABLE admission_policies IN EXCLUSIVE MODE").execute(&mut *conn).await?;
    let (version,previous)=sqlx::query_as::<_,(i64,String)>("SELECT version,body FROM admission_policies ORDER BY version DESC LIMIT 1")
        .fetch_optional(&mut *conn).await?.unwrap_or((0,"{}".into()));
    if version!=base {return Ok(None)}
    let Ok(body)=merge(serde_json::from_str(&previous)?,input,owner,version+1) else{return Ok(None)};
    sqlx::query("INSERT INTO admission_policies(version,body,operation_id) VALUES($1,$2,$3)")
        .bind(version+1).bind(body).bind(operation).execute(conn).await?;
    Ok(Some(version+1))
}
