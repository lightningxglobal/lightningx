//! Requires disposable PostgreSQL and a dedicated Redpanda topic. See README.md.
use external_data::proto::{
    Bbo, GetBbosRequest, GetBbosResponse,
    bbo_feed_server::{BboFeed, BboFeedServer},
};
use lightning_catalog::{Version, catalog_service_client::CatalogServiceClient};
use risk_feed::proto::{
    GetMarkPricesRequest, GetStatusRequest, mark_feed_client::MarkFeedClient,
    mark_status_client::MarkStatusClient,
};
use serde_json::{Value, json};
use std::{
    env,
    process::{Child, Command},
    time::Duration,
};
use tokio::{
    net::TcpListener,
    time::{sleep, timeout},
};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status};

struct Quotes;
#[tonic::async_trait]
impl BboFeed for Quotes {
    async fn get_bbos(
        &self,
        request: Request<GetBbosRequest>,
    ) -> Result<Response<GetBbosResponse>, Status> {
        let quotes = request
            .into_inner()
            .markets
            .into_iter()
            .map(|market| Bbo {
                market: Some(market),
                bid_price_atoms: 10_012_000_000,
                ask_price_atoms: 10_014_000_000,
                age_ms: Some(0),
                observed_at_unix_ms: external_data::unix_ms(),
                ..Default::default()
            })
            .collect();
        Ok(Response::new(GetBbosResponse { quotes }))
    }
}

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn connect(endpoint: &str) -> tonic::transport::Channel {
    let channel = tonic::transport::Endpoint::from_shared(endpoint.to_owned()).unwrap();
    loop {
        if let Ok(connection) = channel.connect().await {
            return connection;
        }
        sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
#[ignore = "requires disposable RISK_TEST_DATABASE_URL, CATALOG_TEST_CONFIG and LIGHTNING_DATA_BIN"]
async fn live_catalog() -> anyhow::Result<()> {
    timeout(Duration::from_secs(30), exercise()).await?
}

async fn exercise() -> anyhow::Result<()> {
    let sockets = (0..4)
        .map(|_| std::net::TcpListener::bind("127.0.0.1:0").unwrap())
        .collect::<Vec<_>>();
    let addr = sockets
        .iter()
        .map(|s| s.local_addr().unwrap().to_string())
        .collect::<Vec<_>>();
    let [data, admin, grpc, feed] = addr.as_slice() else {
        unreachable!()
    };
    let bbo = TcpListener::bind("127.0.0.1:0").await?;
    let bbo_url = format!("http://{}", bbo.local_addr()?);
    let input = tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(BboFeedServer::new(Quotes))
            .serve_with_incoming(TcpListenerStream::new(bbo)),
    );
    let mut cfg: Value = serde_json::from_slice(&std::fs::read(env::var("CATALOG_TEST_CONFIG")?)?)?;
    let url = format!("http://{grpc}");
    cfg["catalog"]["grpc_endpoints"] = json!([url]);
    cfg["catalog"]["version_check_interval_ms"] = json!(60000);
    cfg["external_data_grpc_url"] = json!(bbo_url);
    let mapping = |symbol| {
        json!({"symbol":symbol,"min_weight_bps":5000,"max_source_deviation_bps":500,
        "sources":[{"source":"external","base_asset":"BTC","quote_asset":"USDT","weight_bps":10000,"max_age_ms":1000,
        "market":{"exchange":"binance","symbol":"BTCUSDT","instrument_type":"spot"}}]})
    };
    cfg["marks"] = json!([mapping("BTC_USDT"), mapping("XBT-PERP")]);
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("risk.json");
    std::fs::write(&file, serde_json::to_vec(&cfg)?)?;
    let mut data_cmd = Command::new(env::var("LIGHTNING_DATA_BIN")?);
    data_cmd
        .env_remove("DATABASE_URL_FILE")
        .env("DATABASE_URL", env::var("RISK_TEST_DATABASE_URL")?)
        .env("DATA_MGMT_TOKEN", "test")
        .env("DATA_ADDR", data)
        .env("DATA_MGMT_ADDR", admin)
        .env("DATA_CATALOG_GRPC_ADDR", grpc)
        .env("CATALOG_CONFIG", &file);
    drop(sockets);
    let server = Process(data_cmd.spawn()?);
    let initial = loop {
        if let Ok(mut c) = CatalogServiceClient::connect(url.clone()).await {
            break c.get_catalog(Version { version: 0 }).await?.into_inner();
        }
        sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(initial.version, 1);
    let mut risk_cmd = Command::new(env!("CARGO_BIN_EXE_risk-feed"));
    risk_cmd
        .env_remove("RISK_FEED_TEST_MARKS_FILE")
        .env("RISK_FEED_CONFIG", &file)
        .env("RISK_FEED_GRPC_ADDR", feed);
    let risk = Process(risk_cmd.spawn()?);
    let endpoint = format!("http://{feed}");
    let mut diagnostic = MarkStatusClient::new(connect(&endpoint).await);
    let mut prices = MarkFeedClient::connect(endpoint.clone()).await?;
    let status = loop {
        let s = diagnostic
            .get_status(GetStatusRequest {})
            .await?
            .into_inner();
        if s.instruments
            .iter()
            .any(|i| i.symbol == "BTC_USDT" && i.ready)
        {
            break s;
        }
        sleep(Duration::from_millis(25)).await;
    };
    assert_eq!(
        status
            .instruments
            .iter()
            .filter(|i| i.reason == "MISSING_MAPPING")
            .count(),
        2
    );
    let mut draft = initial
        .instruments
        .into_iter()
        .find(|i| i.symbol == "BTC_USDT")
        .unwrap();
    draft.symbol = "XBT-PERP".into();
    draft.instrument_id = 0;
    draft.matcher_instance_id = Some(44);
    draft.current_revision = 0;
    draft.lifecycle.clear();
    draft.trading_mode.clear();
    draft.created_at.clear();
    draft.effective_at.clear();
    draft.listing_time = None;
    draft.price_scale = 2;
    let rules = draft.rules.as_mut().unwrap();
    rules.tick_size = "0.25".into();
    rules.min_price = "0.25".into();
    let http = reqwest::Client::builder().no_proxy().build()?;
    let base = format!("http://{admin}/api/pri/v1/admin/instruments");
    let created = http
        .post(&base)
        .bearer_auth("test")
        .json(&draft)
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let id = created["instrument"]["instrument_id"].as_u64().unwrap();
    let action = |op: &str| http.post(format!("{base}/{id}/{op}")).bearer_auth("test");
    for (version, op) in [(3, "list"), (4, "close-only"), (5, "halt")] {
        action(op).send().await?.error_for_status()?;
        loop {
            let s = diagnostic
                .get_status(GetStatusRequest {})
                .await?
                .into_inner();
            if s.catalog_version == version {
                assert!(
                    s.instruments
                        .iter()
                        .any(|i| u64::from(i.instrument_id) == id && i.ready)
                );
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
        let snap = prices
            .get_mark_prices(GetMarkPricesRequest::default())
            .await?
            .into_inner();
        assert!(
            snap.marks
                .iter()
                .any(|m| m.symbol == "XBT-PERP" && m.price_atoms == 10_025_000_000)
        );
        println!("Redpanda v{version} {op}: XBT-PERP 100.25");
    }
    // Restart at v5 without a publisher. Only gRPC can deliver the delisting.
    drop(risk);
    drop(server);
    let _server = Process(data_cmd.env_remove("CATALOG_CONFIG").spawn()?);
    cfg["catalog"]["version_check_interval_ms"] = json!(150);
    std::fs::write(&file, serde_json::to_vec(&cfg)?)?;
    let _risk = Process(risk_cmd.spawn()?);
    let mut prices = MarkFeedClient::new(connect(&endpoint).await);
    let before = loop {
        let snap = prices
            .get_mark_prices(GetMarkPricesRequest::default())
            .await?
            .into_inner();
        if snap.marks.len() == 2 {
            break snap;
        }
        sleep(Duration::from_millis(25)).await;
    };
    action("delist").send().await?.error_for_status()?;
    loop {
        let delta = prices
            .get_mark_prices(GetMarkPricesRequest {
                after_sequence: before.sequence,
                instance_epoch: before.instance_epoch,
            })
            .await?
            .into_inner();
        if delta
            .marks
            .iter()
            .any(|m| m.symbol == "XBT-PERP" && m.price_atoms == 0)
        {
            assert!(!delta.snapshot);
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    let remaining = prices
        .get_mark_prices(GetMarkPricesRequest::default())
        .await?
        .into_inner();
    assert_eq!(remaining.marks.len(), 1);
    assert_eq!(remaining.marks[0].symbol, "BTC_USDT");
    println!("gRPC v6 delist: zero delta, BTC_USDT unaffected");
    input.abort();
    Ok(())
}
