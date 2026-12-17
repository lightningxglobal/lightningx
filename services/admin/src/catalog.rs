use axum::http::Method;
pub fn permission(method: &Method, path: &str) -> Option<&'static str> {
    let parts: Vec<_> = path.split('/').collect();
    let valid = |id: &str| {
        id.parse::<u16>()
            .is_ok_and(|n| n != 0 && n.to_string() == id)
    };
    Some(match (method, parts.as_slice()) {
        (&Method::POST, ["assets"]) => "instrument.asset.register",
        (&Method::PUT, ["assets", id]) if valid(id) => "instrument.asset.register",
        (&Method::POST, ["instruments"]) => "instrument.register",
        (
            &Method::PUT,
            ["instruments", id] | ["instruments", id, "rules" | "risk-tiers" | "funding"],
        ) if valid(id) => "instrument.update",
        (&Method::POST, ["instruments", id, op]) if valid(id) => match *op {
            "list" => "instrument.list",
            "halt" => "trading.halt",
            "resume" => "trading.resume",
            "close-only" => "trading.close_only",
            "delist" => "instrument.delist",
            _ => return None,
        },
        _ => return None,
    })
}

use super::*;
use lightning_catalog::Catalog;

fn assets(c: &Catalog) -> Vec<Value> {
    c.assets.iter().map(|a|json!({"id":a.asset_id.to_string(),"code":a.code,"amount_scale":a.scale.to_string()})).collect()
}
pub fn view(c: &Catalog, writable: bool) -> Value {
    let codes: std::collections::HashMap<_, _> =
        c.assets.iter().map(|a| (a.asset_id, &a.code)).collect();
    let items:Vec<_>=c.instruments.iter().map(|i|{
        let r=i.rules.as_ref();
        let state=match i.lifecycle.as_str(){"PRELISTED"=>"registered","LISTED"=>"listed","DELISTED"=>"delisted",_=>"unknown"};
        json!({"symbol":i.symbol,"product":i.product_type,"trading_mode":i.trading_mode,
            "status":state,"matcher_instance":i.matcher_instance_id,"base":codes.get(&i.underlying_asset_id),
            "quote":codes.get(&i.quote_asset_id),"tick":r.map(|v|&v.tick_size),"step":r.map(|v|&v.limit_qty_step),
            "revision":i.current_revision.to_string(),"price_scale":i.price_scale,"qty_scale":i.qty_scale,
            "min_price":r.map(|v|&v.min_price),"max_price":r.and_then(|v|v.max_price.as_ref()),
            "limit_tifs":r.and_then(|v|v.allowed_limit_tifs),"market_tifs":r.and_then(|v|v.allowed_market_tifs)})
    }).collect();
    json!({"status":"ok","release_id":c.version.to_string(),"source":"lightning-data","items":items,"catalog":c,"writable":writable})
}

pub async fn read(
    State(app): State<App>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> Result<Json<Value>> {
    let actor = auth::session(&app, &headers, false).await?;
    actor.require("state.read")?;
    let Some(addr) = &app.catalog_grpc else {
        return Ok(Json(
            json!({"status":"not_configured","source":"lightning-data"}),
        ));
    };
    let c = lightning_catalog::download(format!("http://{addr}"), 0).await?;
    if uri.path().ends_with("/assets") {
        Ok(Json(json!({"status":"ok","items":assets(&c)})))
    } else {
        let mut result = view(&c, app.catalog.is_some());
        let operations=sqlx::query_scalar::<_,Value>("SELECT jsonb_build_object('id',operation_id,'at',created_at,'target',target,'state',state)
            FROM admin_operations WHERE operator=$1 AND (target LIKE 'instruments%' OR target LIKE 'assets%')
            ORDER BY (state IN ('pending','unknown')) DESC, created_at DESC LIMIT 50")
            .bind(actor.name).fetch_all(&app.db).await?;
        result["catalog"]["operations"] = Value::Array(operations);
        Ok(Json(result))
    }
}
