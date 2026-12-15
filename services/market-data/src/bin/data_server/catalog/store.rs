use super::{Error, Result};
use lightning_catalog::{Asset, Catalog, Instrument, Rules};
use lightning_domain::{money::AmountAtoms, symbol_rules::SymbolRules};
use sqlx::{PgConnection, PgPool, types::Json};

pub async fn head(db: &PgPool) -> Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT version FROM instrument_catalog_head")
            .fetch_one(db)
            .await?,
    )
}

pub async fn next(conn: &mut PgConnection) -> Result<i64> {
    Ok(
        sqlx::query_scalar(
            "UPDATE instrument_catalog_head SET version=version+1 RETURNING version",
        )
        .fetch_one(conn)
        .await?,
    )
}

pub async fn assets(conn: &mut PgConnection, version: i64) -> Result<Vec<Asset>> {
    Ok(sqlx::query_scalar::<_,Json<Asset>>("SELECT DISTINCT ON (asset_id) definition FROM assets WHERE version <= $1 ORDER BY asset_id,version DESC")
        .bind(version).fetch_all(conn).await?.into_iter().map(|row|row.0).collect())
}

pub async fn read(db: &PgPool, version: u64) -> Result<Catalog> {
    let latest = head(db).await?;
    if version > latest as u64 {
        return Err(Error::Missing);
    }
    let v = if version == 0 { latest } else { version as i64 };
    // A version names immutable rows. Concurrent writers only append newer versions.
    let mut conn = db.acquire().await?;
    let assets = assets(&mut conn, v).await?;
    let instruments = sqlx::query_scalar::<_,Json<Instrument>>("SELECT DISTINCT ON (instrument_id) definition FROM instruments WHERE version <= $1 ORDER BY instrument_id,version DESC")
        .bind(v).fetch_all(&mut *conn).await?.into_iter().map(|row|row.0).collect();
    Ok(Catalog {
        version: v as u64,
        assets,
        instruments,
    })
}

pub async fn save_asset(conn: &mut PgConnection, v: i64, a: &Asset) -> Result<()> {
    sqlx::query("INSERT INTO assets(asset_id,version,definition) VALUES ($1,$2,$3)")
        .bind(a.asset_id as i32)
        .bind(v)
        .bind(Json(a))
        .execute(conn)
        .await?;
    Ok(())
}

pub async fn save(conn: &mut PgConnection, v: i64, i: &Instrument) -> Result<()> {
    sqlx::query("INSERT INTO instruments(instrument_id,version,definition) VALUES ($1,$2,$3)")
        .bind(i.instrument_id as i32)
        .bind(v)
        .bind(Json(i))
        .execute(conn)
        .await?;
    Ok(())
}

// Import only the instruments whose actual grids are known. Synthetic
// and historical symbol IDs remain available through the legacy endpoint.
pub async fn bootstrap(db: &PgPool) -> Result<()> {
    let mut tx = db.begin().await?;
    let version: i64 = sqlx::query_scalar("SELECT version FROM instrument_catalog_head FOR UPDATE")
        .fetch_one(&mut *tx)
        .await?;
    if version != 0 {
        return Ok(());
    }
    let v = next(&mut tx).await?;
    let now = super::now();
    let rows = sqlx::query_as::<_,(i32,String,String,String,bool,bool,Option<i64>,Option<i64>)>(
        "SELECT instrument_id,symbol,base_asset,quote_asset,active,COALESCE(trading_halted,false),maker_fee_bps,taker_fee_bps
         FROM symbols LEFT JOIN exchange_config USING (instrument_id) WHERE instrument_id IS NOT NULL ORDER BY instrument_id")
        .fetch_all(&mut *tx).await?;
    let mut assets = Vec::<Asset>::new();
    for (id, symbol, base, quote, active, halted, maker, taker) in rows {
        let Some(s) = SymbolRules::try_for_symbol(&symbol) else {
            continue;
        };
        for code in [&base, &quote] {
            if !assets.iter().any(|a| &a.code == code) {
                let a = Asset {
                    asset_id: assets.len() as u32 + 1,
                    code: code.clone(),
                    name: code.clone(),
                    scale: 8,
                    display_scale: 8,
                    active: true,
                    created_at: now.clone(),
                };
                save_asset(&mut tx, v, &a).await?;
                assets.push(a);
            }
        }
        let asset_id = |code: &str| assets.iter().find(|a| a.code == code).unwrap().asset_id;
        let tick = AmountAtoms::from_atoms(s.price_tick_atoms).to_decimal_string();
        let step = AmountAtoms::from_atoms(s.quantity_step_atoms).to_decimal_string();
        let scale = |s: &str| s.split_once('.').map_or(0, |(_, frac)| frac.len() as u32);
        let (maker_default, taker_default) = SymbolRules::fee_bps(&symbol);
        let i = Instrument {
            instrument_id: id as u32,
            display_name: symbol.clone(),
            symbol,
            underlying_asset_id: asset_id(&base),
            quote_asset_id: asset_id(&quote),
            settlement_asset_id: asset_id(&quote),
            margin_asset_id: asset_id(&quote),
            multiplier_asset_id: asset_id(&base),
            multiplier: "1".into(),
            qty_unit: "BASE_ASSET".into(),
            product_type: "PERPETUAL".into(),
            payoff_type: "LINEAR".into(),
            price_scale: scale(&tick),
            qty_scale: scale(&step),
            lifecycle: if active { "LISTED" } else { "PRELISTED" }.into(),
            trading_mode: if active && !halted { "OPEN" } else { "HALTED" }.into(),
            current_revision: 1,
            created_at: now.clone(),
            effective_at: now.clone(),
            rules: Some(Rules {
                tick_size: tick.clone(),
                min_price: tick,
                limit_qty_step: step.clone(),
                limit_min_qty: step.clone(),
                market_qty_step: step.clone(),
                market_min_qty: step,
                min_notional: Some(s.min_notional.to_string()),
                default_leverage: Some(s.default_leverage as u32),
                maintenance_rate_bps: Some(s.maintenance_rate_bps as u32),
                margin_call_rate_bps: Some(s.margin_call_rate_bps as u32),
                limit_price_band_bps: Some(s.price_band_bps),
                maker_fee_bps: Some(maker.unwrap_or(maker_default).to_string()),
                taker_fee_bps: Some(taker.unwrap_or(taker_default).to_string()),
                isolated_enabled: true,
                cross_enabled: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        super::validate::definition(&i, &assets)?;
        super::validate::rules(&i)?;
        save(&mut tx, v, &i).await?;
    }
    tx.commit().await?;
    Ok(())
}
