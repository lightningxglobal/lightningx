//! Requires PostgreSQL CREATE DATABASE. Run with DATABASE_URL and --ignored.
use lightning_catalog::{
    CatalogClient, CatalogConfig, CatalogEvent, Empty, Lookup, Snapshot, Version, WorkerGroup,
    catalog_service_client::CatalogServiceClient,
};
use serde_json::{Value, json};
use std::{
    net::TcpListener,
    process::{Child, Command},
    time::Duration,
};

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL database privileges"]
async fn catalog_api() -> anyhow::Result<()> {
    let url = std::env::var("DATABASE_URL")?;
    let admin = sqlx::PgPool::connect(&url).await?;
    let name = format!("catalog_test_{}", std::process::id());
    let mut target = reqwest::Url::parse(&url)?;
    target.set_path(&name);
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await?;
    let result = tokio::spawn(exercise(target)).await;
    sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .execute(&admin)
        .await?;
    result?
}

async fn exercise(url: reqwest::Url) -> anyhow::Result<()> {
    let sockets = [
        TcpListener::bind("127.0.0.1:0")?,
        TcpListener::bind("127.0.0.1:0")?,
        TcpListener::bind("127.0.0.1:0")?,
    ];
    let [data, mgmt, grpc] = sockets.map(|l| l.local_addr().unwrap().to_string());
    let mut command = Command::new(env!("CARGO_BIN_EXE_lightning-data"));
    command.env_remove("CATALOG_CONFIG");
    let pool = sqlx::PgPool::connect(url.as_str()).await?;
    // Hold the publisher off until the missing-event and tail repairs are observed.
    let mut lock = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('lightning:catalog-publisher',0))")
        .execute(&mut *lock)
        .await?;
    let config = std::env::var_os("CATALOG_TEST_CONFIG");
    if let Some(path) = &config {
        command.env("CATALOG_CONFIG", path);
    }
    let mut server = Server(
        command
            .env_remove("DATABASE_URL_FILE")
            .env("DATABASE_URL", url.as_str())
            .env("DATA_ADDR", data)
            .env("DATA_MGMT_ADDR", &mgmt)
            .env("DATA_MGMT_TOKEN", "catalog-test")
            .env("DATA_CATALOG_GRPC_ADDR", &grpc)
            .spawn()?,
    );
    let endpoint = format!("http://{grpc}");
    let mut client = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let Ok(c) = CatalogServiceClient::connect(endpoint.clone()).await {
                return Ok::<_, anyhow::Error>(c);
            }
            anyhow::ensure!(server.0.try_wait()?.is_none(), "data service exited");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await??;
    let v = client.get_catalog_version(Empty {}).await?.into_inner();
    assert_eq!(v.version, 1);
    let initial = client.get_catalog(v).await?.into_inner();
    assert_eq!(initial.instruments.len(), 3);
    assert_eq!(
        client.get_assets(v).await?.into_inner().assets,
        initial.assets
    );
    assert_eq!(
        client.get_instruments(v).await?.into_inner().instruments,
        initial.instruments
    );
    let live = if let Some(path) = config {
        let mut file: Value = serde_json::from_slice(&std::fs::read(path)?)?;
        file["catalog"]["grpc_endpoints"] = json!(["http://127.0.0.1:0", endpoint]);
        file["catalog"]["version_check_interval_ms"] = json!(60000);
        let mut cfg: CatalogConfig = serde_json::from_value(file["catalog"].take())?;
        let start = || {
            CatalogClient::start_with(cfg.clone(), 0, |initial| {
                assert_eq!(initial.listed_instruments().count(), 3);
                WorkerGroup::new(initial, 1, 1, |s, _| Ok(s.version()))
            })
        };
        let (a, mut workers) = tokio::time::timeout(Duration::from_secs(10), start()).await??;
        let b = tokio::time::timeout(Duration::from_secs(10), start()).await??;
        cfg.version_check_interval_ms = 100;
        let tail = tokio::time::timeout(Duration::from_secs(10), CatalogClient::start(cfg.clone()))
            .await??;
        Some((cfg, a, workers.remove(0), b, tail))
    } else {
        None
    };
    let id = initial.instruments[0].instrument_id;
    let request = Lookup {
        instrument_id: id,
        ..Default::default()
    };
    let http = reqwest::Client::builder().no_proxy().build()?;
    let base = format!("http://{mgmt}/api/pri/v1/admin/instruments/{id}");
    assert_eq!(
        http.post(format!("{base}/halt")).send().await?.status(),
        401
    );
    let write = |op: &str| {
        http.post(format!("{base}/{op}"))
            .bearer_auth("catalog-test")
    };
    let body = write("halt")
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(body["version"], 2);
    assert_eq!(write("halt").send().await?.status(), 409);
    assert_eq!(
        client
            .get_instrument(request.clone())
            .await?
            .into_inner()
            .trading_mode,
        "HALTED"
    );
    assert_eq!(client.get_catalog(v).await?.into_inner(), initial);
    assert_eq!(
        client
            .get_catalog_version(Empty {})
            .await?
            .into_inner()
            .version,
        2
    );
    assert_eq!(
        client
            .get_catalog(Version { version: 3 })
            .await
            .unwrap_err()
            .code(),
        tonic::Code::NotFound
    );
    assert_eq!(
        client
            .get_instrument(Lookup {
                symbol: initial.instruments[0].symbol.clone(),
                version: 1,
                ..Default::default()
            })
            .await?
            .into_inner(),
        initial.instruments[0]
    );
    assert_eq!(
        http.put(&base)
            .bearer_auth("catalog-test")
            .json(&json!({"display_name":"Updated"}))
            .send()
            .await?
            .status(),
        200
    );
    assert_eq!(
        client
            .get_instrument(request)
            .await?
            .into_inner()
            .display_name,
        "Updated"
    );
    let page = client
        .get_catalog_events(lightning_catalog::EventRange {
            after_version: 1,
            through_version: 3,
        })
        .await?
        .into_inner();
    assert_eq!(
        page.events.iter().map(|e| e.version).collect::<Vec<_>>(),
        [2, 3]
    );
    assert_eq!(
        page.events[0].event_type(),
        lightning_catalog::CatalogEventType::InstrumentHalted
    );
    assert_eq!(
        page.events[1].event_type(),
        lightning_catalog::CatalogEventType::InstrumentUpdated
    );
    if let Some((cfg, a, mut first, (b, mut others), tail)) = live {
        use prost::Message;
        use rdkafka::{
            ClientConfig,
            producer::{FutureProducer, FutureRecord},
        };
        wait(|| tail.version() == 3).await?;
        assert_eq!(a.version(), 1);
        assert_eq!(b.version(), 1);
        let pending = || {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM catalog_events WHERE published_at IS NULL",
            )
            .fetch_one(&pool)
        };
        assert_eq!(pending().await?, 2);
        let producer: FutureProducer = ClientConfig::new()
            .set("bootstrap.servers", cfg.redpanda.brokers.join(","))
            .create()?;
        // Only v3 arrives, twice. Both replicas must fetch v2 before v3.
        let bytes = page.events[1].encode_to_vec();
        for _ in 0..2 {
            producer
                .send(
                    FutureRecord::<(), [u8]>::to(&cfg.redpanda.topic)
                        .partition(0)
                        .payload(&bytes),
                    Duration::ZERO,
                )
                .await
                .map_err(|(e, _)| e)?;
        }
        wait(|| a.status().downloaded_version == 3 && b.status().downloaded_version == 3).await?;
        assert_eq!(a.status().applied_version, 1);
        assert_eq!(a.status().delivered_version, 2);
        assert_eq!(
            a.snapshot().instrument(id as u16).unwrap().trading_mode,
            "HALTED"
        );
        assert!(first.poll_at(2));
        wait(|| first.poll_at(3)).await?;
        assert_eq!(b.version(), 2);
        for v in 2..=3 {
            wait(|| others[0].poll_at(v)).await?;
        }
        lock.commit().await?;
        write("resume").send().await?.error_for_status()?;
        wait(|| first.poll_at(4)).await?;
        wait(|| others[0].poll_at(4)).await?;
        wait(|| a.status().applied_version == 4 && b.status().applied_version == 4).await?;
        let latest = client
            .get_catalog(Version { version: 4 })
            .await?
            .into_inner();
        assert_eq!(a.snapshot().catalog(), &latest);
        assert_eq!(b.snapshot().catalog(), &latest);
        tokio::time::timeout(Duration::from_secs(5), async {
            while pending().await? != 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Ok::<_, sqlx::Error>(())
        })
        .await??;
        let (recover, mut rx) = tokio::time::timeout(
            Duration::from_secs(10),
            CatalogClient::start_with(cfg, 1, |_| {
                let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
                Ok((
                    move |s: &Snapshot, _: &CatalogEvent| {
                        tx.send(s.version())?;
                        Ok(true)
                    },
                    rx,
                ))
            }),
        )
        .await??;
        wait(|| recover.version() == 4).await?;
        for v in 2..=4 {
            assert_eq!(rx.try_recv()?, v);
        }
        assert_eq!(recover.snapshot().catalog(), &latest);
        for c in [recover, a, b, tail] {
            c.shutdown().await;
        }
    }
    Ok(())
}

async fn wait(mut ready: impl FnMut() -> bool) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(8), async {
        while !ready() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok(())
}
