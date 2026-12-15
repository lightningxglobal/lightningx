use arc_swap::ArcSwap;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::get,
};
use lightning_catalog::{Catalog, CatalogClient, CatalogConfig};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::watch;

struct Public {
    version: u64,
    assets: Vec<Value>,
    instruments: Vec<Value>,
    symbols: Vec<String>,
}

impl Public {
    fn new(c: &Catalog) -> Self {
        let assets=c.assets.iter().filter(|a|a.active).map(|a|json!({
            "asset_id":a.asset_id,"code":a.code,"name":a.name,"scale":a.scale,"display_scale":a.display_scale
        })).collect();
        let listed = c.instruments.iter().filter(|i| i.lifecycle == "LISTED");
        let symbols = listed.clone().map(|i| i.symbol.clone()).collect();
        let instruments = listed.map(|i| {
            let rules=i.rules.as_ref().map(|r|json!({
                "default_leverage":r.default_leverage,"limit_price_band_bps":r.limit_price_band_bps,
                "tick_size":r.tick_size,"min_price":r.min_price,"max_price":r.max_price,
                "limit_qty_step":r.limit_qty_step,"limit_min_qty":r.limit_min_qty,"limit_max_qty":r.limit_max_qty,
                "market_qty_step":r.market_qty_step,"market_min_qty":r.market_min_qty,"market_max_qty":r.market_max_qty,
                "min_notional":r.min_notional,"max_notional":r.max_notional,
                "allowed_order_types":r.allowed_order_types,"allowed_limit_tifs":r.allowed_limit_tifs,
                "allowed_market_tifs":r.allowed_market_tifs,"max_leverage":r.max_leverage,
                "isolated_enabled":r.isolated_enabled,"cross_enabled":r.cross_enabled
            }));
            json!({
                "instrument_id":i.instrument_id,"symbol":i.symbol,"display_name":i.display_name,
                "product_type":i.product_type,"payoff_type":i.payoff_type,"lifecycle":i.lifecycle,
                "trading_mode":i.trading_mode,"current_revision":i.current_revision,
                "underlying_asset_id":i.underlying_asset_id,"quote_asset_id":i.quote_asset_id,
                "settlement_asset_id":i.settlement_asset_id,"margin_asset_id":i.margin_asset_id,
                "price_scale":i.price_scale,"qty_scale":i.qty_scale,"qty_unit":i.qty_unit,
                "multiplier":i.multiplier,"multiplier_asset_id":i.multiplier_asset_id,
                "listing_time":i.listing_time,"rules":rules
            })
        }).collect();
        Self {
            version: c.version,
            assets,
            instruments,
            symbols,
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    catalog: CatalogConfig,
    public_catalog_version: u64,
    risk_feed_grpc_url: Option<String>,
}

fn check_release(current: u64, requested: u64, latest: u64) -> anyhow::Result<()> {
    anyhow::ensure!(
        requested > 0 && requested >= current && requested <= latest,
        "invalid public version {requested}, published {current}, available {latest}"
    );
    Ok(())
}

struct Feed {
    client: CatalogClient,
    published: ArcSwap<Public>,
}

impl Feed {
    async fn release(
        client: &CatalogClient,
        config: &CatalogConfig,
        current: u64,
        version: u64,
    ) -> anyhow::Result<Public> {
        let latest = client.snapshot();
        check_release(current, version, latest.version())?;
        if latest.version() == version {
            return Ok(Public::new(latest.catalog()));
        }
        let historical = CatalogClient::download_version(config, version).await?;
        Ok(Public::new(historical.catalog()))
    }

    async fn follow(
        self: Arc<Self>,
        path: std::path::PathBuf,
        config: CatalogConfig,
        symbols: watch::Sender<Vec<String>>,
    ) {
        // A committed change need not be effective yet. Recheck the release
        // even when no further event arrives after a trading cutover.
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            let current = self.published.load().version;
            if self.client.version() == current {
                continue;
            }
            let update = async {
                let requested: Config = serde_json::from_slice(&tokio::fs::read(&path).await?)?;
                let version = requested.public_catalog_version;
                if version != current {
                    let next = Self::release(&self.client, &config, current, version).await?;
                    let listed = next.symbols.clone();
                    self.published.store(Arc::new(next));
                    symbols.send_if_modified(|old| {
                        if *old == listed {
                            return false;
                        }
                        *old = listed;
                        true
                    });
                    tracing::info!(version, "public catalog released");
                }
                Ok::<_, anyhow::Error>(())
            }
            .await;
            if let Err(error) = update {
                tracing::warn!(%error, current, "keeping previous public catalog");
            }
        }
    }
}

type StateFeed = Option<Arc<Feed>>;

fn read(feed: StateFeed) -> Result<Arc<Public>, StatusCode> {
    Ok(feed
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?
        .published
        .load_full())
}

async fn status(State(feed): State<StateFeed>) -> Result<Json<Value>, StatusCode> {
    let feed = feed.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Json(
        json!({"public_version": feed.published.load().version, "sdk": feed.client.status()}),
    ))
}
async fn assets(State(snapshot): State<StateFeed>) -> Result<Json<Value>, StatusCode> {
    let c = read(snapshot)?;
    Ok(Json(json!({"version":c.version,"assets":c.assets})))
}
async fn instruments(State(snapshot): State<StateFeed>) -> Result<Json<Value>, StatusCode> {
    let c = read(snapshot)?;
    Ok(Json(
        json!({"version":c.version,"instruments":c.instruments}),
    ))
}
async fn instrument(
    State(snapshot): State<StateFeed>,
    Path(symbol): Path<String>,
) -> Result<Json<Value>, StatusCode> {
    let c = read(snapshot)?;
    let i = c
        .instruments
        .iter()
        .find(|i| i["symbol"] == symbol)
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(json!({"version":c.version,"instrument":i})))
}

pub struct Routes {
    pub risk_feed_grpc_url: Option<String>,
    pub public: Router,
    pub internal: Router,
    pub symbols: Option<watch::Receiver<Vec<String>>>,
}

pub async fn router() -> anyhow::Result<Routes> {
    let (state, symbols, risk_feed_grpc_url) =
        if let Some(path) = std::env::var_os("CATALOG_CONFIG") {
            let config: Config = serde_json::from_slice(&tokio::fs::read(&path).await?)?;
            let version = config.public_catalog_version;
            anyhow::ensure!(version != 0, "public_catalog_version must be positive");
            let client = CatalogClient::start(config.catalog.clone()).await?;
            let initial = Feed::release(&client, &config.catalog, 0, version).await?;
            let (tx, rx) = watch::channel(initial.symbols.clone());
            let feed = Arc::new(Feed {
                client,
                published: ArcSwap::from_pointee(initial),
            });
            tokio::spawn(feed.clone().follow(path.into(), config.catalog, tx));
            tracing::info!(version, "public catalog loaded");
            (Some(feed), Some(rx), config.risk_feed_grpc_url)
        } else {
            tracing::warn!("CATALOG_CONFIG missing, public directory and history seeding disabled");
            (None, None, None)
        };
    let internal = Router::new()
        .route("/internal/v1/catalog/status", get(status))
        .with_state(state.clone());
    let public = Router::new()
        .route("/assets", get(assets))
        .route("/instruments", get(instruments))
        .route("/instruments/:symbol", get(instrument))
        .with_state(state);
    Ok(Routes {
        risk_feed_grpc_url,
        public: Router::new().nest("/api/pub/v1", public),
        internal,
        symbols,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_catalog::Instrument;

    #[test]
    fn only_listed_contracts_and_public_fields_are_exposed() {
        let item = Instrument {
            instrument_id: 1,
            symbol: "BTC_USDT".into(),
            lifecycle: "LISTED".into(),
            matcher_instance_id: Some(42),
            ..Default::default()
        };
        let draft = Instrument {
            lifecycle: "PRELISTED".into(),
            symbol: "HIDDEN".into(),
            ..item.clone()
        };
        let public = Public::new(&Catalog {
            version: 7,
            assets: vec![],
            instruments: vec![item, draft],
        });
        assert_eq!(public.instruments.len(), 1);
        let i = &public.instruments[0];
        assert_eq!(i["symbol"], "BTC_USDT");
        for key in ["matcher_instance_id", "risk_tiers", "settlement_rule_id"] {
            assert!(i.get(key).is_none());
        }
    }

    #[test]
    fn release_only_an_explicit_available_version() {
        assert!(check_release(0, 0, 5).is_err());
        assert!(check_release(3, 2, 5).is_err());
        assert!(check_release(3, 6, 5).is_err());
        assert!(check_release(3, 4, 5).is_ok());
        assert!(check_release(3, 5, 5).is_ok());
    }
}
