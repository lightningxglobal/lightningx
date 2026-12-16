use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Rules {
    window_days: i32,
    asset: String,
    thresholds: Vec<Threshold>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Threshold {
    tier: u8,
    min_notional: i64,
    min_assets: i64,
}
impl Rules {
    pub(super) fn parse(raw: &str) -> Option<Self> {
        let rules: Self = serde_json::from_str(raw).ok()?;
        let mut prev = 0;
        if !(1..=366).contains(&rules.window_days)
            || rules.thresholds.is_empty()
            || rules.asset.is_empty()
            || rules.asset.len() > 20
        {
            return None;
        }
        for r in &rules.thresholds {
            if r.tier <= prev
                || r.tier > 15
                || r.min_notional < 0
                || r.min_assets < 0
                || (r.min_notional == 0 && r.min_assets == 0)
            {
                return None;
            }
            prev = r.tier;
        }
        Some(rules)
    }
    pub(super) fn rank(&self, volume: i128, balance: i64) -> u8 {
        self.thresholds
            .iter()
            .rev()
            .find(|t| {
                (t.min_notional > 0 && volume >= i128::from(t.min_notional))
                    || (t.min_assets > 0 && balance >= t.min_assets)
            })
            .map_or(0, |t| t.tier)
    }
}

async fn owner(tx: &mut Tx, id: i64) -> Result<i64> {
    sqlx::query_scalar("SELECT coalesce(owner_id,id) FROM users WHERE id=$1")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Failure::NotFound)
}

pub(super) async fn get_tier(
    State(s): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<Value>> {
    let rules = match std::env::var("ACCOUNT_TIER_RULES") {
        Ok(raw) => Rules::parse(&raw).ok_or(Failure::Busy)?,
        Err(std::env::VarError::NotPresent) => Rules {
            window_days: 30,
            asset: "USDT".into(),
            thresholds: vec![],
        },
        Err(_) => return Err(Failure::Busy),
    };
    let mut tx = s.db.begin().await?;
    let uid = owner(&mut tx, id).await?;
    sqlx::query("SET LOCAL statement_timeout='5s'")
        .execute(&mut *tx)
        .await?;
    let (volume,balance,pin,reason,as_of):(String,i64,Option<i16>,Option<String>,chrono::DateTime<chrono::Utc>)=sqlx::query_as(
 "SELECT (SELECT trunc(coalesce(sum(price_atoms::numeric*quantity_atoms),0)/100000000)::text FROM fills
 WHERE user_id IN (SELECT id FROM users WHERE id=$1 OR owner_id=$1)
 AND created_at>=date_trunc('day',now(),'UTC')-($2::int-1)*interval '24 hours' AND created_at<=now()),
 coalesce((SELECT balance_atoms FROM accounts WHERE user_id=$1 AND asset=$3),0),
 p.tier,p.reason,now() FROM users u LEFT JOIN account_tier_pin p ON u.id=p.user_id WHERE u.id=$1")
 .bind(uid).bind(rules.window_days).bind(&rules.asset).fetch_one(&mut *tx).await.map_err(|_|Failure::Busy)?;
    tx.commit().await?;
    let computed = if rules.thresholds.is_empty() {
        None
    } else {
        Some(i16::from(
            rules.rank(volume.parse().map_err(|_| Failure::Busy)?, balance),
        ))
    };
    Ok(Json(
        json!({"owner_id":uid.to_string(),"window_days":rules.window_days,"asset":rules.asset,"balance_atoms":balance.to_string(),
 "notional_atoms":volume,"configured":computed.is_some(),"computed_tier":computed,"pinned":pin.is_some(),"reason":reason,
 "effective_tier":pin.or(computed),"as_of":as_of,"fee_source":"instrument"}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pin {
    tier: i16,
    reason: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Unpin {
    reason: String,
}
pub(super) async fn pin(
    State(s): State<AppState>,
    Extension(actor): Extension<Operator>,
    Path(id): Path<i64>,
    h: HeaderMap,
    JsonBody(r): JsonBody<Pin>,
) -> Result<Json<Value>> {
    if !(0..=15).contains(&r.tier) {
        return Err(Failure::Input);
    }
    change(s, actor, id, h, r.reason, Some(r.tier)).await
}
pub(super) async fn unpin(
    State(s): State<AppState>,
    Extension(actor): Extension<Operator>,
    Path(id): Path<i64>,
    h: HeaderMap,
    JsonBody(r): JsonBody<Unpin>,
) -> Result<Json<Value>> {
    change(s, actor, id, h, r.reason, None).await
}
async fn change(
    s: AppState,
    actor: Operator,
    id: i64,
    h: HeaderMap,
    reason: String,
    tier: Option<i16>,
) -> Result<Json<Value>> {
    let mut tx = s.db.begin().await?;
    let uid = owner(&mut tx, id).await?;
    let (op, old) =
        Operation::begin(&mut tx, actor, &h, "tier", uid, reason, json!([id, tier])).await?;
    if let Some(result) = old {
        return Ok(result);
    }
    sqlx::query("SELECT id FROM users WHERE id=$1 FOR UPDATE")
        .bind(uid).fetch_one(&mut *tx).await?;
    if let Some(n) = tier {
        sqlx::query("INSERT INTO account_tier_pin(user_id,tier,reason,operator_id) VALUES($1,$2,$3,$4)
 ON CONFLICT(user_id) DO UPDATE SET tier=excluded.tier,reason=excluded.reason,operator_id=excluded.operator_id,updated_at=now()")
 .bind(uid).bind(n).bind(&op.reason).bind(actor.0).execute(&mut *tx).await?;
    } else {
        sqlx::query("DELETE FROM account_tier_pin WHERE user_id=$1")
            .bind(uid)
            .execute(&mut *tx)
            .await?;
    }
    op.commit(
        tx,
        uid,
        json!({"owner_id":uid.to_string(),"tier":tier,"pinned":tier.is_some()}),
    )
    .await
}
