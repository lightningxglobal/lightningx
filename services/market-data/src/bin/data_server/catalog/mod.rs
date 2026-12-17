mod receipt;
use axum::Extension;
use receipt::Operation;
mod outbox;
use lightning_catalog::{CatalogEventType as Kind, catalog_event::Payload};
pub(super) use outbox::{Config, publish};
mod grpc;
mod store;
#[cfg(test)]
mod tests;
use lightning_catalog::validate;

use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{post, put},
};
use lightning_catalog::{Asset, Funding, Instrument, RiskTier, Rules};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgPool, types::Json as DbJson};
use std::sync::Arc;

type Result<T> = std::result::Result<T, Error>;
#[derive(Debug)]
enum Error {
    Missing,
    Conflict(&'static str),
    Invalid(String),
    Database(sqlx::Error),
}

impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        if e.as_database_error()
            .is_some_and(|e| e.is_unique_violation())
        {
            Self::Conflict("duplicate code")
        } else {
            Self::Database(e)
        }
    }
}
impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        Self::Invalid(e.to_string())
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Error::Missing => (StatusCode::NOT_FOUND, "not found".into()),
            Error::Conflict(msg) => (StatusCode::CONFLICT, msg.into()),
            Error::Invalid(msg) => (StatusCode::UNPROCESSABLE_ENTITY, msg),
            Error::Database(e) => {
                tracing::error!(%e,"catalog storage failure");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "catalog storage failure".into(),
                )
            }
        };
        (status, Json(json!({"error":message}))).into_response()
    }
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

async fn authorize(State(expected): State<Arc<str>>, req: Request, next: Next) -> Response {
    if req
        .headers()
        .get(header::AUTHORIZATION)
        .is_some_and(|v| v.as_bytes() == expected.as_bytes())
    {
        next.run(req).await
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}

pub(super) fn router(db: PgPool, token: String) -> Router {
    let expected: Arc<str> = format!("Bearer {token}").into();
    Router::new()
        .route("/assets", post(create_asset))
        .route("/assets/:id", put(update_asset))
        .route("/instruments", post(create))
        .route("/instruments/:id", put(update))
        .route("/instruments/:id/:action", post(action).put(section))
        .route("/operations/:id", axum::routing::get(receipt::read))
        .layer(middleware::from_fn(receipt::attach))
        .layer(middleware::from_fn_with_state(expected, authorize))
        .with_state(db)
}

pub(super) async fn init(db: &PgPool) -> anyhow::Result<()> {
    store::bootstrap(db)
        .await
        .map_err(|e| anyhow::anyhow!("catalog initialization failed: {e:?}"))
}
pub(super) use grpc::serve;

async fn create_asset(
    State(db): State<PgPool>,
    Extension(operation): Extension<Operation>,
    Json(mut a): Json<Asset>,
) -> Result<Json<Value>> {
    validate::asset(&a)?;
    if a.asset_id != 0 || !a.created_at.is_empty() {
        return Err(Error::Conflict("asset identity is assigned by the server"));
    }
    let mut tx = db.begin().await?;
    if let Some(replay) = operation.replay(&mut tx).await? {
        return Ok(replay);
    }
    let v = store::next(&mut tx).await?;
    let assets = store::assets(&mut tx, v).await?;
    if assets.iter().any(|other| other.code == a.code) {
        return Err(Error::Conflict("duplicate asset"));
    }
    a.asset_id = assets.last().map_or(1, |last| last.asset_id + 1);
    if a.asset_id > 65535 {
        return Err(Error::Conflict("asset ID exhausted"));
    }
    a.created_at = now();
    store::save_asset(&mut tx, v, &a).await?;
    outbox::append(&mut tx, v, Kind::AssetCreated, Payload::Asset(a.clone())).await?;
    operation.commit(tx, json!({"version":v,"asset":a})).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssetEdit {
    name: String,
    display_scale: u32,
    active: bool,
}

async fn update_asset(
    State(db): State<PgPool>,
    Extension(operation): Extension<Operation>,
    Path(id): Path<u16>,
    Json(edit): Json<AssetEdit>,
) -> Result<Json<Value>> {
    let mut tx = db.begin().await?;
    if let Some(replay) = operation.replay(&mut tx).await? {
        return Ok(replay);
    }
    let v = store::next(&mut tx).await?;
    let mut a = store::assets(&mut tx, v)
        .await?
        .into_iter()
        .find(|a| a.asset_id == id as u32)
        .ok_or(Error::Missing)?;
    if !edit.active && sqlx::query_scalar::<_,bool>(
        "SELECT EXISTS (SELECT 1 FROM (SELECT DISTINCT ON (instrument_id) definition AS d FROM instruments
         ORDER BY instrument_id,version DESC) latest WHERE d->>'lifecycle'='LISTED'
         AND $1 IN (d->>'underlying_asset_id',d->>'quote_asset_id'))")
        .bind(id.to_string()).fetch_one(&mut *tx).await? {
        return Err(Error::Conflict("asset is used by a listed instrument"));
    }
    a.name = edit.name;
    a.display_scale = edit.display_scale;
    a.active = edit.active;
    validate::asset(&a)?;
    store::save_asset(&mut tx, v, &a).await?;
    outbox::append(
        &mut tx,
        v,
        if a.active {
            Kind::AssetUpdated
        } else {
            Kind::AssetDisabled
        },
        Payload::Asset(a.clone()),
    )
    .await?;
    operation.commit(tx, json!({"version":v,"asset":a})).await
}

async fn create(
    State(db): State<PgPool>,
    Extension(operation): Extension<Operation>,
    Json(mut i): Json<Instrument>,
) -> Result<Json<Value>> {
    if i.instrument_id != 0
        || i.current_revision != 0
        || !i.lifecycle.is_empty()
        || !i.trading_mode.is_empty()
        || !i.created_at.is_empty()
        || !i.effective_at.is_empty()
        || i.listing_time.is_some()
        || i.delisting_time.is_some()
    {
        return Err(Error::Conflict(
            "identity, revision and lifecycle are assigned by the server",
        ));
    }
    let mut tx = db.begin().await?;
    if let Some(replay) = operation.replay(&mut tx).await? {
        return Ok(replay);
    }
    let v = store::next(&mut tx).await?;
    let assets = store::assets(&mut tx, v).await?;
    validate::definition(&i, &assets)?;
    if i.rules.is_some() || !i.risk_tiers.is_empty() || i.funding.is_some() {
        validate::rules(&i)?;
    }
    let base = &assets
        .iter()
        .find(|a| a.asset_id == i.underlying_asset_id)
        .ok_or(Error::Missing)?
        .code;
    i.instrument_id=sqlx::query_scalar::<_,i32>(
        "INSERT INTO symbols(symbol,base_asset,quote_asset,active) VALUES ($1,$2,'USDT',false) RETURNING instrument_id")
        .bind(&i.symbol).bind(base).fetch_one(&mut *tx).await? as u32;
    i.lifecycle = "PRELISTED".into();
    i.trading_mode = "HALTED".into();
    i.created_at = now();
    persist(tx, operation, v, i, Kind::InstrumentCreated).await
}

async fn persist(
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    operation: Operation,
    v: i64,
    mut i: Instrument,
    kind: Kind,
) -> Result<Json<Value>> {
    i.current_revision = i
        .current_revision
        .checked_add(1)
        .ok_or(Error::Conflict("revision exhausted"))?;
    i.effective_at = now();
    store::save(&mut tx, v, &i).await?;
    outbox::append(&mut tx, v, kind, Payload::Instrument(i.clone())).await?;
    operation
        .commit(tx, json!({"version":v,"instrument":i}))
        .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    display_name: String,
    matcher_instance_id: Option<u32>,
}

enum Change {
    Edit(Edit),
    Rules(Rules),
    Tiers(Vec<RiskTier>),
    Funding(Funding),
    Action(String),
}

async fn update(
    State(db): State<PgPool>,
    Extension(operation): Extension<Operation>,
    Path(id): Path<u16>,
    Json(edit): Json<Edit>,
) -> Result<Json<Value>> {
    change(db, operation, id, Change::Edit(edit)).await
}

async fn action(
    State(db): State<PgPool>,
    Extension(operation): Extension<Operation>,
    Path((id, op)): Path<(u16, String)>,
) -> Result<Json<Value>> {
    change(db, operation, id, Change::Action(op)).await
}

async fn section(
    State(db): State<PgPool>,
    Extension(operation): Extension<Operation>,
    Path((id, op)): Path<(u16, String)>,
    Json(body): Json<Value>,
) -> Result<Json<Value>> {
    let invalid = |e: serde_json::Error| Error::Invalid(e.to_string());
    let edit = match op.as_str() {
        "rules" => Change::Rules(serde_json::from_value(body).map_err(invalid)?),
        "risk-tiers" => Change::Tiers(serde_json::from_value(body).map_err(invalid)?),
        "funding" => Change::Funding(serde_json::from_value(body).map_err(invalid)?),
        _ => return Err(Error::Missing),
    };
    change(db, operation, id, edit).await
}

async fn change(db: PgPool, operation: Operation, id: u16, edit: Change) -> Result<Json<Value>> {
    let mut tx = db.begin().await?;
    if let Some(replay) = operation.replay(&mut tx).await? {
        return Ok(replay);
    }
    let v = store::next(&mut tx).await?;
    let DbJson(mut i) = sqlx::query_scalar::<_, DbJson<Instrument>>(
        "SELECT definition FROM instruments WHERE instrument_id=$1 ORDER BY version DESC LIMIT 1",
    )
    .bind(id as i32)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Missing)?;
    if i.lifecycle == "DELISTED" {
        return Err(Error::Conflict("delisted instrument"));
    }
    let kind = match &edit {
        Change::Edit(_) => Kind::InstrumentUpdated,
        Change::Rules(_) => Kind::RulesUpdated,
        Change::Tiers(_) => Kind::RiskTiersUpdated,
        Change::Funding(_) => Kind::FundingUpdated,
        Change::Action(op) => match op.as_str() {
            "list" => Kind::InstrumentListed,
            "halt" => Kind::InstrumentHalted,
            "resume" => Kind::InstrumentResumed,
            "close-only" => Kind::InstrumentCloseOnly,
            "delist" => Kind::InstrumentDelisted,
            _ => return Err(Error::Missing),
        },
    };
    match edit {
        Change::Edit(e) => {
            i.display_name = e.display_name;
            if let Some(route) = e.matcher_instance_id {
                if i.lifecycle == "LISTED" && i.matcher_instance_id.is_some_and(|old| old != route)
                {
                    return Err(Error::Conflict("listed route is immutable"));
                }
                i.matcher_instance_id = Some(route);
            }
        }
        Change::Rules(r) => {
            if i.lifecycle == "LISTED"
                && i.rules.as_ref().is_some_and(|old| {
                    old.tick_size != r.tick_size
                        || old.limit_qty_step != r.limit_qty_step
                        || old.market_qty_step != r.market_qty_step
                })
            {
                return Err(Error::Conflict("listed grid is immutable"));
            }
            i.rules = Some(r);
        }
        Change::Tiers(t) => i.risk_tiers = t,
        Change::Funding(f) => i.funding = Some(f),
        Change::Action(op) => {
            transition(&mut i, &op)?;
            sqlx::query("UPDATE symbols SET active=$2 WHERE instrument_id=$1")
                .bind(id as i32)
                .bind(i.lifecycle == "LISTED")
                .execute(&mut *tx)
                .await?;
        }
    }
    validate::definition(&i, &store::assets(&mut tx, v).await?)?;
    if i.rules.is_some()
        || i.lifecycle == "LISTED"
        || !i.risk_tiers.is_empty()
        || i.funding.is_some()
    {
        validate::rules(&i)?;
    }
    persist(tx, operation, v, i, kind).await
}

fn transition(i: &mut Instrument, op: &str) -> Result<()> {
    match (i.lifecycle.as_str(), i.trading_mode.as_str(), op) {
        ("PRELISTED", _, "list") if i.rules.is_some() && i.matcher_instance_id.is_some() => {
            i.lifecycle = "LISTED".into();
            i.trading_mode = "OPEN".into();
            i.listing_time = Some(now());
        }
        ("LISTED", "OPEN" | "CLOSE_ONLY", "halt") => i.trading_mode = "HALTED".into(),
        ("LISTED", "HALTED" | "CLOSE_ONLY", "resume") => i.trading_mode = "OPEN".into(),
        ("LISTED", "OPEN" | "HALTED", "close-only") => i.trading_mode = "CLOSE_ONLY".into(),
        ("LISTED", "HALTED", "delist") => {
            i.lifecycle = "DELISTED".into();
            i.delisting_time = Some(now());
        }
        (_, _, "list" | "halt" | "resume" | "close-only" | "delist") => {
            return Err(Error::Conflict("invalid transition or missing rules/route"));
        }
        _ => return Err(Error::Missing),
    }
    Ok(())
}
