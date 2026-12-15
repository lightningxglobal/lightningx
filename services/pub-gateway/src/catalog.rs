use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::get,
};
use lightning_catalog::Catalog;
use serde_json::{Value, json};
use std::sync::Arc;

struct Public {
    version: u64,
    assets: Vec<Value>,
    instruments: Vec<Value>,
}

impl Public {
    fn new(c: Catalog) -> Self {
        let assets=c.assets.iter().filter(|a|a.active).map(|a|json!({
            "asset_id":a.asset_id,"code":a.code,"name":a.name,"scale":a.scale,"display_scale":a.display_scale
        })).collect();
        let instruments=c.instruments.iter().filter(|i|i.lifecycle=="LISTED").map(|i|{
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
        }
    }
}

type Snapshot = Option<Arc<Public>>;
async fn assets(State(snapshot): State<Snapshot>) -> Result<Json<Value>, StatusCode> {
    let c = snapshot.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Json(json!({"version":c.version,"assets":c.assets})))
}
async fn instruments(State(snapshot): State<Snapshot>) -> Result<Json<Value>, StatusCode> {
    let c = snapshot.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Json(
        json!({"version":c.version,"instruments":c.instruments}),
    ))
}
async fn instrument(
    State(snapshot): State<Snapshot>,
    Path(symbol): Path<String>,
) -> Result<Json<Value>, StatusCode> {
    let c = snapshot.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let i = c
        .instruments
        .iter()
        .find(|i| i["symbol"] == symbol)
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(json!({"version":c.version,"instrument":i})))
}

pub async fn router() -> anyhow::Result<Router> {
    let version = std::env::var("DATA_CATALOG_VERSION")
        .ok()
        .map(|v| v.parse::<u64>())
        .transpose()?
        .unwrap_or(0);
    let state = match std::env::var("DATA_CATALOG_GRPC_URL") {
        Ok(url) => {
            let c = lightning_catalog::download(url, version).await?;
            tracing::info!(version = c.version, "public catalog loaded");
            Some(Arc::new(Public::new(c)))
        }
        Err(std::env::VarError::NotPresent) if version == 0 => None,
        Err(err) => return Err(err.into()),
    };
    let public = Router::new()
        .route("/assets", get(assets))
        .route("/instruments", get(instruments))
        .route("/instruments/:symbol", get(instrument))
        .with_state(state);
    Ok(Router::new().nest("/api/pub/v1", public))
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
        let public = Public::new(Catalog {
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
}
