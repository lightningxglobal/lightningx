//! Requires PostgreSQL CREATE DATABASE. Run with DATABASE_URL and --ignored.
use lightning_catalog::{Empty, Lookup, Version, catalog_service_client::CatalogServiceClient};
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
    let mut server = Server(
        Command::new(env!("CARGO_BIN_EXE_lightning-data"))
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
    let id = initial.instruments[0].instrument_id;
    let request = Lookup {
        instrument_id: id,
        ..Default::default()
    };
    let http = reqwest::Client::builder().no_proxy().build()?;
    let base = format!("http://{mgmt}/api/pri/admin/instruments/{id}");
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
    Ok(())
}
