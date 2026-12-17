//! Operator controls go to the account owner, independently of login sessions.
use super::*;
use crate::gateway_link::user_state_lock;
use lightning_domain::risk::RiskEngine;
use lightning_domain::symbol_rules::SymbolRules;
use std::time::Duration;
use lightning_transport::wire::instruments::id_of;

mod ioc;
type Reply = Result<Json<Value>, StatusCode>;

fn unavailable(_: sqlx::Error) -> StatusCode {
    StatusCode::SERVICE_UNAVAILABLE
}

fn authorize(s: &AppState, h: &HeaderMap, user: i64) -> Result<(), StatusCode> {
    if !admin_authorized(h) { return Err(StatusCode::FORBIDDEN); }
    if user <= 0 { return Err(StatusCode::BAD_REQUEST); }
    ensure_user_owned_by_this_desk(user, s.desk_id).map_err(|e| e.0)
}

fn install(engine: &RiskEngine, user: i64, close_only: bool, cap: Option<i16>) {
    engine.ensure_account(user);
    let mut account = engine.accounts.get_mut(&user).unwrap();
    account.close_only = close_only;
    account.max_leverage = cap.map(|v| v as u8);
}

/// The owner lock is already held. Never replay a possibly submitted IOC.
pub(crate) async fn restore(db: &PgPool, engine: &RiskEngine, locks: &[crate::gateway_link::UserLock], owner: (u16,u16)) -> sqlx::Result<()> {
    let owns = |user: i64| user > 0 && user % i64::from(owner.1) == i64::from(owner.0);
    let policies = sqlx::query_as::<_, (i64,bool,Option<i16>)>(
        "SELECT user_id,close_only,max_leverage FROM oms_account_controls WHERE close_only OR max_leverage IS NOT NULL"
    ).fetch_all(db).await?;
    for (user, close, cap) in policies {
        if owns(user) { install(engine, user, close, cap); }
    }
    let users = sqlx::query_as::<_, (i64,String)>(
        "SELECT user_id,request_id FROM oms_admin_actions WHERE status IN ('draining','submitting','unknown')"
    ).fetch_all(db).await?;
    for (user, id) in users.into_iter().filter(|(u,_)| owns(*u)) {
        user_state_lock(locks, user).control.lock().await.insert(user, id);
        engine.ensure_account(user);
        engine.set_liquidation_blocked(user, true);
        sqlx::query("UPDATE oms_admin_actions SET status='unknown',updated_at=now()
            WHERE user_id=$1 AND status IN ('draining','submitting')")
            .bind(user).execute(db).await?;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Control {
    user_id: i64,
    policy: Option<Policy>,
    request_id: Option<String>,
    #[serde(default)]
    reconciled: bool,
}

#[derive(Deserialize,serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    close_only: bool,
    block_outflow: bool,
    max_leverage: Option<u8>,
}

pub(super) async fn account_control(State(s): State<AppState>, h: HeaderMap, JsonBody(req): JsonBody<Control>) -> Reply {
    authorize(&s, &h, req.user_id)?;
    // Finish a committed change even if the caller disconnects.
    tokio::spawn(change(s, req)).await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
}

async fn change(s: AppState, req: Control) -> Reply {
    let user = req.user_id;
    let lock = user_state_lock(&s.transfers.locks, user);
    let mut active = lock.control.lock().await;
    let db = s.db.as_ref();
    if let Some(id) = req.request_id {
        if req.policy.is_some() { return Err(StatusCode::BAD_REQUEST); }
        if req.reconciled {
            // A timed-out worker may still be watching for the terminal update.
            {
                let _guard = lock.state.lock().unwrap_or_else(|p| p.into_inner());
                if !drained(&s, user, false) { return Err(StatusCode::CONFLICT); }
            }
            if active.get(&user) != Some(&id) { return Err(StatusCode::CONFLICT); }
            let n = sqlx::query("UPDATE oms_admin_actions SET status='reconciled',updated_at=now()
                WHERE user_id=$1 AND request_id=$2 AND status='unknown'")
                .bind(user).bind(&id).execute(db).await.map_err(unavailable)?;
            if n.rows_affected() != 1 { return Err(StatusCode::CONFLICT); }
            active.remove(&user);
            s.risk_engine.set_liquidation_blocked(user, false);
        }
        return status(db, user, &id).await;
    }
    if req.reconciled { return Err(StatusCode::BAD_REQUEST); }
    if let Some(policy) = req.policy {
        if policy.max_leverage == Some(0) { return Err(StatusCode::BAD_REQUEST); }
        let mut tx = db.begin().await.map_err(unavailable)?;
        if sqlx::query("SELECT id FROM users WHERE id=$1 FOR NO KEY UPDATE").bind(user)
            .fetch_optional(&mut *tx).await.map_err(unavailable)?.is_none() {
            return Err(StatusCode::NOT_FOUND);
        }
        let cap = policy.max_leverage.map(i16::from);
        sqlx::query("INSERT INTO oms_account_controls(user_id,close_only,block_outflow,max_leverage)
            VALUES ($1,$2,$3,$4) ON CONFLICT (user_id) DO UPDATE SET close_only=$2,
            block_outflow=$3,max_leverage=$4,updated_at=now()")
            .bind(user).bind(policy.close_only).bind(policy.block_outflow).bind(cap)
            .execute(&mut *tx).await.map_err(unavailable)?;
        sqlx::query("INSERT INTO audit_log(action,detail) VALUES ('oms_account_control',$1)")
            .bind(json!({"user_id":user,"policy":policy})).execute(&mut *tx).await.map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        let _guard = lock.state.lock().unwrap_or_else(|p| p.into_inner());
        install(&s.risk_engine, user, policy.close_only, cap);
        drop(_guard);
    }
    sqlx::query_scalar("SELECT jsonb_build_object('user_id',u.id,'close_only',coalesce(c.close_only,false),
        'block_outflow',coalesce(c.block_outflow,false),'max_leverage',c.max_leverage)
        FROM users u LEFT JOIN oms_account_controls c ON c.user_id=u.id WHERE u.id=$1")
        .bind(user).fetch_optional(db).await.map_err(unavailable)?.map(Json).ok_or(StatusCode::NOT_FOUND)
}

async fn status(db: &PgPool, user: i64, id: &str) -> Reply {
    sqlx::query_scalar("SELECT to_jsonb(a)||jsonb_build_object('order_id',order_id::text)
        FROM oms_admin_actions a WHERE user_id=$1 AND request_id=$2")
        .bind(user).bind(id).fetch_optional(db).await.map_err(unavailable)?
        .map(Json).ok_or(StatusCode::NOT_FOUND)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Action {
    user_id: i64,
    request_id: String,
    symbol: Option<String>,
    margin_mode: Option<lightning_model::MarginKind>,
}

pub(super) async fn cancel_all(State(s): State<AppState>, h: HeaderMap, JsonBody(req): JsonBody<Action>) -> Reply {
    authorize(&s, &h, req.user_id)?;
    if req.symbol.is_some() || req.margin_mode.is_some() { return Err(StatusCode::BAD_REQUEST); }
    start(s, req).await
}

pub(super) async fn force_close(State(s): State<AppState>, h: HeaderMap, JsonBody(req): JsonBody<Action>) -> Reply {
    authorize(&s, &h, req.user_id)?;
    let symbol = req.symbol.as_deref().ok_or(StatusCode::BAD_REQUEST)?;
    if req.margin_mode.is_none() || symbol.len() > 16 || SymbolRules::try_for_symbol(symbol).is_none()
        || !s.valid_symbols.contains(symbol) || id_of(&pack_str16(symbol)) == 0 {
        return Err(StatusCode::BAD_REQUEST);
    }
    start(s, req).await
}

async fn start(s: AppState, req: Action) -> Reply {
    if req.request_id.trim().is_empty() || req.request_id.len() > 128 { return Err(StatusCode::BAD_REQUEST); }
    tokio::spawn(async move {
        let user = req.user_id;
        let id = req.request_id.clone();
        let lock = user_state_lock(&s.transfers.locks, user);
        let mut active = lock.control.lock().await;
        let db = s.db.as_ref();
        match status(db, user, &id).await {
            Ok(row) if row.0["symbol"] == json!(req.symbol) && row.0["margin_mode"] == json!(req.margin_mode) => return Ok(row),
            Ok(_) => return Err(StatusCode::CONFLICT),
            Err(StatusCode::NOT_FOUND) => (),
            Err(e) => return Err(e),
        }
        let n = sqlx::query("INSERT INTO oms_admin_actions(user_id,request_id,symbol,status,margin_mode)
            SELECT id,$2,$3,'draining',$4 FROM users WHERE id=$1 ON CONFLICT DO NOTHING")
            .bind(user).bind(&id).bind(&req.symbol).bind(req.margin_mode.map(|m| m.as_str())).execute(db).await.map_err(unavailable)?;
        if n.rows_affected() != 1 { return Err(StatusCode::CONFLICT); }
        let acquired = {
            let _guard = lock.state.lock().unwrap_or_else(|p| p.into_inner());
            s.risk_engine.ensure_account(user);
            let mut a = s.risk_engine.accounts.get_mut(&user).unwrap();
            if a.can_place_order() {
                a.liquidation_blocked = true;
                true
            } else { false }
        };
        if acquired {
            active.insert(user, id.clone());
            tokio::spawn(run(s.clone(), req));
        } else {
            finish(db, &req, "busy", None).await.map_err(unavailable)?;
        }
        status(db, user, &id).await
    }).await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
}

fn drained(s: &AppState, user: i64, cancel: bool) -> bool {
    crate::runtime::liquidation_orders_drained(user, &s.risk_engine, &s.pending_meta,
        &s.live_orders, &s.aeron_cmd_tx, s.response_stream_id, cancel)
}

async fn finish(db: &PgPool, a: &Action, result: &str, left: Option<i64>) -> sqlx::Result<()> {
    sqlx::query("UPDATE oms_admin_actions SET status=$3,remaining_lots=$4,updated_at=now()
        WHERE user_id=$1 AND request_id=$2 AND status <> 'reconciled'").bind(a.user_id).bind(&a.request_id)
        .bind(result).bind(left).execute(db).await?;
    Ok(())
}

async fn run(s: AppState, a: Action) {
    let user = a.user_id;
    let result = execute(&s, &a).await.unwrap_or(("failed", None));
    {
        let lock = user_state_lock(&s.transfers.locks, user);
        let mut active = lock.control.lock().await;
        if active.get(&user) != Some(&a.request_id) { return; }
        active.remove(&user);
        s.risk_engine.set_liquidation_blocked(user, false);
    }
    while finish(&s.db, &a, result.0, result.1).await.is_err() {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn execute(s: &AppState, a: &Action) -> sqlx::Result<(&'static str, Option<i64>)> {
    let user = a.user_id;
    let ids = sqlx::query_scalar::<_,i64>("SELECT id FROM orders_active WHERE user_id=$1 AND status=7")
        .bind(user).fetch_all(s.db.as_ref()).await?;
    for id in ids {
        let result = cancel_trigger_order(s, user, id).await;
        if result.status().is_server_error() { return Ok(("cancel_failed", None)); }
    }
    let start = tokio::time::Instant::now();
    loop {
        {
            let lock = user_state_lock(&s.transfers.locks, user);
            let _guard = lock.state.lock().unwrap_or_else(|p| p.into_inner());
            if drained(s, user, true) { break; }
        }
        if start.elapsed() >= Duration::from_secs(10) { return Ok(("cancel_timeout", None)); }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    match &a.symbol {
        None => Ok(("completed", None)),
        Some(symbol) => ioc::close(s, a, symbol, a.margin_mode.ok_or_else(||
            sqlx::Error::Protocol("missing force-close margin_mode".into()))?).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn controls_wait_for_zero_margin_live_orders_and_never_cancel_another_user() {
        let s = test_state(7);
        for user in [7, 8] {
            install(&s.risk_engine, user, true, Some(3));
            let symbol = pack_str16("BTC_USDT");
            lightning_transport::wire::instruments::ensure(&symbol);
            crate::runtime::remember_runtime_order(false, lightning_model::MarginKind::Cross, &s.live_orders, user as u64, user, 0.0, 1.0,
                Side::Buy, symbol, 0, TimeInForce::GTC, None);
        }
        assert!(!drained(&s, 7, true));
        let Some(AeronCmd::LiquidationCancel(batch)) = s.aeron_cmd_tx.pop() else { panic!() };
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].order_id, 7);
        s.live_orders.remove(&7);
        assert!(drained(&s, 7, false));
        assert!(!drained(&s, 8, false));
        install(&s.risk_engine, 7, false, None);
        assert_eq!(s.risk_engine.accounts.get(&7).unwrap().max_leverage, None);
        assert!(s.risk_engine.accounts.get(&8).unwrap().close_only);
    }

    #[tokio::test]
    #[ignore = "requires isolated PostgreSQL"]
    async fn admin_close_retry_keeps_original_mode() {
        use lightning_model::MarginKind;
        let pg = lightning_infra::db::create_pool_sized(&std::env::var("DATABASE_URL").unwrap(), 4).await.unwrap();
        lightning_infra::db::run_migrations(&pg).await.unwrap();
        let user: i64 = sqlx::query_scalar("INSERT INTO users (email,password_hash)
            VALUES (gen_random_uuid()::text || '@close.test','x') RETURNING id")
            .fetch_one(&pg).await.unwrap();
        let state = AppState { db: Arc::new(pg.clone()), ..test_state(user) };
        let action = |mode| Action { user_id: user, request_id: "retry".into(),
            symbol: Some("BTC_USDT".into()), margin_mode: Some(mode) };
        let first = start(state.clone(), action(MarginKind::Isolated)).await.unwrap();
        let retry = start(state.clone(), action(MarginKind::Isolated)).await.unwrap();
        let conflict = start(state.clone(), action(MarginKind::Cross)).await;
        let result = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let row = status(&pg, user, "retry").await.unwrap();
                if row.0["status"] != "draining" { break row; }
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        sqlx::query("DELETE FROM users WHERE id=$1").bind(user).execute(&pg).await.unwrap();
        assert_eq!(first.0["margin_mode"], "isolated");
        assert_eq!(retry.0["margin_mode"], "isolated");
        assert_eq!(conflict.unwrap_err(), StatusCode::CONFLICT);
        assert_eq!(result.0["status"], "flat");
    }

    #[tokio::test]
    async fn controls_decode_the_requested_leg() {
        let action = json!({"user_id":7,"request_id":"close","symbol":"BTC_USDT","margin_mode":"isolated"});
        assert!(serde_json::from_value::<Action>(action).is_ok());
    }

    #[tokio::test]
    async fn controls_ioc_has_no_margin_and_no_insurance_takeover() {
        let mut s = test_state(7);
        let q = Arc::new(crate::runtime::PriorityOrders::new(1));
        s.liq_cmd_tx = Some(q.clone());
        assert!(ioc::submit(&s, 7, "BTC_USDT", lightning_model::MarginKind::Isolated, Side::Sell, 3, 11, 9500).await);
        let frame = q.pop().unwrap();
        assert_eq!({frame.quantity_lots}, 3);
        assert_eq!(frame.reduce_only, 1);
        assert_eq!(frame.time_in_force, lightning_transport::tif_to_wire(TimeInForce::IOC));
        let meta = s.pending_meta.get(&11).unwrap();
        assert_eq!(meta.terms.flags.margin_mode(), Some(lightning_model::MarginKind::Isolated));
        assert_eq!(meta.liq_price_ticks, 0);
        assert_eq!(meta.terms.source, lightning_model::OrderSource::Admin);
    }
}
