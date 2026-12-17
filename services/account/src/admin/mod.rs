//! Trusted administration only. Caller identity comes from the configured credential.
use super::*;
use axum::{
    Extension,
    extract::{Path, Query, Request},
    middleware::{self, Next},
};
use serde_json::Value;
mod admission;
mod delivery;
mod ledger;
pub mod maintenance;
mod tiers;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/admission/account",get(admission::read))
        .route("/admission/account/changes",post(admission::write))
        .route("/operations/:id", get(receipt))
        .route("/maintenance",get(maintenance::status).post(maintenance::set))
        .route("/users/:id/mail", get(delivery::list))
        .route("/mail/:id/retry", post(delivery::retry))
        .route("/retention/run",post(retention::run))
        .route("/users/:id/status", get(status))
        .route("/users/:id/accounts", get(accounts))
        .route("/users/:id/kyc", post(kyc))
        .route("/users/:id/freeze", post(freeze))
        .route("/accounts/:id", get(account))
        .route("/accounts/:id/tier", get(tiers::get_tier))
        .route("/accounts/:id/tier/pin", post(tiers::pin))
        .route("/accounts/:id/tier/unpin", post(tiers::unpin))
        .route("/system-accounts", get(system_list).post(provision))
        .route("/insurance-ledger", get(ledger::insurance))
        .route("/commission-balances", get(ledger::commission))
        .route("/fund-requests", get(ledger::requests))
        .route_layer(middleware::from_fn(authenticate))
}

#[derive(Clone, Copy)]
struct Operator(i64);

async fn authenticate(mut req: Request, next: Next) -> Response {
    let token = std::env::var("ACCOUNT_ADMIN_TOKEN").unwrap_or_default();
    let actor = std::env::var("ACCOUNT_ADMIN_ACTOR")
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or_default();
    let h = req.headers();
    if token.len() < 32
        || actor <= 0
        || h.get_all("authorization").iter().count() != 1
        || h.get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            != Some(token.as_str())
        || [
            "x-api-key",
            "x-api-signature",
            "x-access-key",
            "x-access-sign",
        ]
        .iter()
        .any(|k| h.contains_key(*k))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    req.extensions_mut().insert(Operator(actor));
    next.run(req).await
}

async fn receipt(
    State(s): State<AppState>,
    Extension(Operator(actor)): Extension<Operator>,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    sqlx::query_scalar("SELECT result FROM account_admin_changes WHERE operator_id=$1 AND operation_id=$2")
        .bind(actor).bind(id).fetch_optional(&*s.db).await?.map(Json).ok_or(Failure::NotFound)
}

async fn status(State(s): State<AppState>, Path(id): Path<i64>) -> Result<Json<Value>> {
    sqlx::query_scalar("SELECT jsonb_build_object('user_id',id::text,'admin_frozen',admin_frozen,'self_frozen',self_frozen,
 'frozen',admin_frozen OR self_frozen,'kyc_level',kyc_level,'kyc_status',kyc_status,
 'email_verified',email_verified_at IS NOT NULL) FROM users WHERE id=$1 AND owner_id IS NULL")
 .bind(id).fetch_optional(&*s.db).await?.map(Json).ok_or(Failure::NotFound)
}

async fn accounts(State(s): State<AppState>, Path(id): Path<i64>) -> Result<Json<Value>> {
    let mut tx = s.db.begin().await?;
    let rows = directory::accounts(&mut tx, id).await?;
    tx.commit().await?;
    if rows.first().is_none_or(|r| r["is_main"] != true) {
        return Err(Failure::NotFound);
    }
    Ok(Json(json!({"accounts":rows})))
}

async fn account(State(s): State<AppState>, Path(id): Path<i64>) -> Result<Json<Value>> {
    let mut row:Value=sqlx::query_scalar("SELECT jsonb_build_object('account_id',u.id::text,'owner_id',coalesce(u.owner_id,u.id)::text,
 'kind',CASE WHEN owner_id IS NULL THEN 'main' ELSE 'subaccount' END,'label',trading_label,
 'source','risk_accounts','equity_atoms',r.equity_atoms::text,'as_of',r.updated_at,
 'wallet',(SELECT jsonb_agg(jsonb_build_object('asset',asset,'balance_atoms',balance_atoms::text,'frozen_atoms',frozen_atoms::text,'as_of',updated_at) ORDER BY asset)
 FROM accounts WHERE user_id=coalesce(u.owner_id,u.id)))
 FROM users u LEFT JOIN risk_accounts r ON u.id=r.user_id WHERE u.id=$1
 UNION ALL SELECT jsonb_build_object('account_id',id::text,'owner_id',NULL,'kind',kind,'label',label,'purpose',purpose,
 'risk_group',risk_group,'source','system_identities','as_of',created_at) FROM system_identities WHERE id=$1")
 .bind(id).fetch_optional(&*s.db).await?.ok_or(Failure::NotFound)?;
    row["oms_shard"] = json!(lightning_domain::counter_shard::owner_shard_for_user_id(id));
    Ok(Json(row))
}

struct Operation {
    actor: i64,
    id: String,
    action: &'static str,
    reason: String,
    fp: Vec<u8>,
}
impl Operation {
    async fn begin(
        tx: &mut Tx,
        actor: Operator,
        h: &HeaderMap,
        action: &'static str,
        target: i64,
        reason: String,
        params: Value,
    ) -> Result<(Self, Option<Json<Value>>)> {
        let id = settings::operation(h)?.to_owned();
        if reason.trim().is_empty() || reason.len() > 512 || reason.chars().any(char::is_control) {
            return Err(Failure::Input);
        }
        let fp = user_service::operation_fingerprint(
            json!([action, target, reason, params])
                .to_string()
                .as_bytes(),
        );
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,37))")
            .bind(format!("account-admin:{}:{id}", actor.0))
            .execute(&mut **tx)
            .await?;
        let old:Option<(Vec<u8>,Value)>=sqlx::query_as("SELECT fingerprint,result FROM account_admin_changes WHERE operator_id=$1 AND operation_id=$2")
 .bind(actor.0).bind(&id).fetch_optional(&mut **tx).await?;
        let replay = match old {
            Some((saved, result)) if saved == fp => Some(Json(result)),
            Some(_) => return Err(Failure::Conflict),
            None => None,
        };
        Ok((
            Self {
                actor: actor.0,
                id,
                action,
                reason,
                fp,
            },
            replay,
        ))
    }
    async fn commit(self, mut tx: Tx, target: i64, result: Value) -> Result<Json<Value>> {
        sqlx::query("INSERT INTO account_admin_changes(operator_id,operation_id,action,target_id,reason,fingerprint,result) VALUES($1,$2,$3,$4,$5,$6,$7)")
 .bind(self.actor).bind(self.id).bind(self.action).bind(target).bind(self.reason).bind(self.fp).bind(&result).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(Json(result))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Kyc {
    level: i16,
    reason: String,
}
async fn kyc(
    State(s): State<AppState>,
    Extension(actor): Extension<Operator>,
    Path(id): Path<i64>,
    h: HeaderMap,
    JsonBody(r): JsonBody<Kyc>,
) -> Result<Json<Value>> {
    if !(0..=9).contains(&r.level) {
        return Err(Failure::Input);
    }
    let mut tx = s.db.begin().await?;
    let (op, replay) =
        Operation::begin(&mut tx, actor, &h, "kyc", id, r.reason, json!(r.level)).await?;
    if let Some(old) = replay {
        return Ok(old);
    }
    if sqlx::query("UPDATE users SET kyc_level=$2,kyc_status=CASE WHEN $2>0 THEN 'APPROVED' ELSE 'REJECTED' END,updated_at=now() WHERE id=$1 AND owner_id IS NULL")
 .bind(id).bind(r.level).execute(&mut *tx).await?.rows_affected()!=1{return Err(Failure::NotFound)}
    op.commit(
        tx,
        id,
        json!({"user_id":id.to_string(),"kyc_level":r.level}),
    )
    .await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Freeze {
    frozen: bool,
    reason: String,
}
async fn freeze(
    State(s): State<AppState>,
    Extension(actor): Extension<Operator>,
    Path(id): Path<i64>,
    h: HeaderMap,
    JsonBody(r): JsonBody<Freeze>,
) -> Result<Json<Value>> {
    let mut tx = s.db.begin().await?;
    let (op, replay) =
        Operation::begin(&mut tx, actor, &h, "freeze", id, r.reason, json!(r.frozen)).await?;
    if let Some(old) = replay {
        return Ok(old);
    }
    let frozen:bool=sqlx::query_scalar("UPDATE users SET admin_frozen=$2,updated_at=now() WHERE id=$1 AND owner_id IS NULL RETURNING admin_frozen OR self_frozen")
 .bind(id).bind(r.frozen).fetch_optional(&mut *tx).await?.ok_or(Failure::NotFound)?;
    if r.frozen {
        sessions::invalidate(&mut tx, id, true).await?
    }
    op.commit(
        tx,
        id,
        json!({"user_id":id.to_string(),"frozen":frozen,"admin_frozen":r.frozen}),
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct System {
    kind: String,
    purpose: String,
    risk_group: i32,
    label: String,
    reason: String,
}
async fn provision(
    State(s): State<AppState>,
    Extension(actor): Extension<Operator>,
    h: HeaderMap,
    JsonBody(r): JsonBody<System>,
) -> Result<Json<Value>> {
    let purpose = r.purpose.trim();
    let label = r.label.trim();
    if !matches!(r.kind.as_str(), "insurance_fund" | "system" | "internal")
        || r.risk_group <= 0
        || purpose.is_empty()
        || purpose.len() > 32
        || label.is_empty()
        || label.len() > 64
        || !keys::valid_label(label)
        || !keys::valid_label(purpose)
    {
        return Err(Failure::Input);
    }
    let mut tx = s.db.begin().await?;
    let (op, replay) = Operation::begin(
        &mut tx,
        actor,
        &h,
        "provision",
        0,
        r.reason,
        json!([r.kind, purpose, r.risk_group, label]),
    )
    .await?;
    if let Some(old) = replay {
        return Ok(old);
    }
    let id:i64=sqlx::query_scalar("INSERT INTO system_identities(kind,purpose,risk_group,label,opened_by) VALUES($1,$2,$3,$4,$5) RETURNING id")
 .bind(&r.kind).bind(purpose).bind(r.risk_group).bind(label).bind(actor.0).fetch_one(&mut *tx).await?;
    op.commit(tx,id,json!({"account_id":id.to_string(),"kind":r.kind,"purpose":purpose,"risk_group":r.risk_group,"label":label})).await
}
async fn system_list(State(s): State<AppState>) -> Result<Json<Value>> {
    let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('account_id',id::text,'kind',kind,'purpose',purpose,'risk_group',risk_group,'label',label,'opened_by',opened_by::text,'created_at',created_at) FROM system_identities ORDER BY id").fetch_all(&*s.db).await?;
    Ok(Json(json!({"accounts":rows})))
}

#[test]
fn tier_policy_matches_highest_enabled_threshold() {
    let raw = r#"{"window_days":30,"asset":"USDT","thresholds":[{"tier":2,"min_notional":30,"min_assets":0},{"tier":4,"min_notional":0,"min_assets":50}]}"#;
    let r = tiers::Rules::parse(raw).unwrap();
    assert_eq!(r.rank(0, 0), 0);
    assert_eq!(r.rank(30, 0), 2);
    assert_eq!(r.rank(30, 50), 4);
    for invalid in [
        raw.replace(":30,", ":367,"),
        raw.replace(":4,", ":2,"),
        raw.replace(":50}", ":0}"),
        raw.replace(":4,", ":16,"),
    ] {
        assert!(tiers::Rules::parse(&invalid).is_none())
    }
}
