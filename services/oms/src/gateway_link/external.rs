//! The legacy OMS scheduler and the external consumer are mutually exclusive.
use super::{AppState, FundingSettledPayload, UserLock, settle};
use anyhow::{Context, Result, ensure};
use lightning_domain::symbol_rules::SymbolRules;
use lightning_transport::wire::instruments;
use risk_feed::settlements::{Decision, Subscription};
use std::collections::HashMap;
use std::sync::Arc;

fn payload(decision: Decision, now: i64, symbol: &str) -> Result<FundingSettledPayload> {
    // Never charge today's holders for an outstanding decision from a prior
    // settlement minute. Such a boundary needs reconciliation.
    ensure!(
        (0..60_000).contains(&now.saturating_sub(decision.settled_at_ms)),
        "outside the settlement minute for {symbol} at {}",
        decision.settled_at_ms
    );
    ensure!(
        decision.mark_price_ticks > 0 && decision.next_settlement_at_ms > decision.settled_at_ms,
        "invalid funding decision"
    );
    let rules = SymbolRules::try_for_symbol(symbol).context("missing settlement scale")?;
    Ok(FundingSettledPayload {
        instrument_id: decision.instrument_id.try_into()?,
        rate_e9: decision.rate_e9,
        mark_price_ticks: decision.mark_price_ticks,
        notional_scale: rules.notional_scale,
        settled_at_ms: decision.settled_at_ms,
        next_settlement_at_ms: decision.next_settlement_at_ms,
    })
}

pub(super) async fn external_funding(
    state: AppState,
    stream: Subscription,
    locks: Arc<[UserLock]>,
    mark_partition: bool,
) -> Result<()> {
    // Only history restored at startup can suppress delivery. An active
    // peer may already have written history for this shard's current round.
    let mut applied: HashMap<i32, i64> = sqlx::query_as::<_, (i32, i64)>(
        "SELECT instrument_id, (extract(epoch FROM max(settled_at))*1000)::bigint
         FROM funding_history GROUP BY instrument_id",
    )
    .fetch_all(&*state.db)
    .await?
    .into_iter()
    .collect();
    loop {
        let decision = match stream.receive().await {
            Ok(value) => value,
            Err(error) => {
                tracing::error!(%error, "funding subscription error");
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                continue;
            }
        };
        let id = decision.instrument_id;
        if applied
            .get(&id)
            .is_none_or(|last| *last < decision.settled_at_ms)
        {
            let symbol =
                instruments::symbol_of(id.try_into()?).context("unknown funding instrument")?;
            let name = lightning_transport::wire::persist_event::unpack_str(&symbol);
            let now = chrono::Utc::now().timestamp_millis();
            let frame = payload(decision, now, name)?;
            settle(&state, &locks, frame, symbol, mark_partition).await;
            applied.insert(id, decision.settled_at_ms);
        }
        if let Err(error) = stream.commit() {
            tracing::warn!(%error, "funding offset not acknowledged");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn external_decision_uses_the_oms_scale_and_rejects_late_replay() {
        let d = Decision {
            instrument_id: 1,
            settled_at_ms: 60000,
            next_settlement_at_ms: 3660000,
            rate_e9: -12345,
            mark_price_ticks: 4500000,
        };
        let f = payload(d, 60001, "BTC_USDT").unwrap();
        let (rate, mark, scale) = (f.rate_e9, f.mark_price_ticks, f.notional_scale);
        assert_eq!((rate, mark, scale), (-12345, 4500000, 1000000));
        assert!(payload(d, 120000, "BTC_USDT").is_err());
        assert!(payload(d, 59999, "BTC_USDT").is_err());
        assert!(payload(d, 60001, "unknown").is_err());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a migrated disposable DATABASE_URL and an empty Redpanda topic in FUNDING_CONFIG"]
async fn funding_outbox_reaches_two_shards_once() -> Result<()> {
    use risk_feed::settlements::{Config, publisher};
    use std::time::Duration;
    let db = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&std::env::var("DATABASE_URL")?)
        .await?;
    // Shadow the outbox for this session. The publisher never sees other decisions.
    sqlx::raw_sql(
        "CREATE TEMP TABLE funding_decisions (LIKE public.funding_decisions INCLUDING ALL);
        CREATE TEMP TABLE funding_history (LIKE public.funding_history);",
    )
    .execute(&db)
    .await?;
    let id = instruments::ensure(&lightning_transport::wire::persist_event::pack_str(
        "BTC_USDT",
    ));
    let now = chrono::Utc::now().timestamp_millis();
    let config = Config::load()?.context("set FUNDING_CONFIG")?;
    let mut shards = vec![];
    for shard in [0, 1] {
        let uid = 100 + i64::from(shard);
        let mut state = crate::entry::rest::test_state(uid);
        state.db = Arc::new(db.clone());
        let engine = &state.risk_engine;
        engine.initialize_account(uid, 1_000_000_000_000);
        engine
            .check_and_reserve_margin(uid, 50_000_000_000)
            .unwrap();
        let side = if shard == 0 {
            lightning_model::Side::Buy
        } else {
            lightning_model::Side::Sell
        };
        engine.on_fill(
            uid,
            id,
            side,
            5_000_000,
            100_000,
            50_000_000_000,
            1_000_000,
            10,
            50,
            0,
        );
        let before = engine.stored_account_view(uid).unwrap().equity;
        let worker = tokio::spawn(external_funding(
            state.clone(),
            config.subscribe(shard)?,
            super::new_user_locks(),
            true,
        ));
        shards.push((state, uid, before, worker));
    }
    sqlx::query("INSERT INTO funding_decisions
        (instrument_id,settled_at_ms,next_settlement_at_ms,rate_e9,mark_price_ticks,index_price_atoms,premium_avg_e9,interest_rate_e9,interval_secs,sample_count)
        VALUES ($1,$2,$2::bigint+3600000,100000,5000000,5000000000000,0,100000,3600,60)")
        .bind(i32::from(id)).bind(now).execute(&db).await?;
    let sender = tokio::spawn(publisher(config, db.clone())?);
    tokio::time::timeout(Duration::from_secs(15), async {
        while shards.iter().any(|(s, _, _, _)| {
            s.funding_view
                .get("BTC_USDT")
                .is_none_or(|entry| entry.0 != now + 3600000)
        }) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    // Resend the first boundary, then send a zero rate as a progress marker.
    sqlx::raw_sql("UPDATE funding_decisions SET published_at=NULL;
        INSERT INTO funding_decisions SELECT instrument_id,settled_at_ms+1,next_settlement_at_ms+1,0,
        mark_price_ticks,index_price_atoms,premium_avg_e9,interest_rate_e9,interval_secs,sample_count,NULL FROM funding_decisions;")
        .execute(&db).await?;
    let expected =
        lightning_domain::risk::funding::compute_payment(100_000, 5_000_000, 1_000_000, 100_000);
    for (state, uid, before, worker) in shards {
        tokio::time::timeout(Duration::from_secs(5), async {
            while state
                .funding_view
                .get("BTC_USDT")
                .is_none_or(|entry| entry.0 != now + 3600001)
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        let delta = state.risk_engine.stored_account_view(uid).unwrap().equity - before;
        assert_eq!(delta, if uid == 100 { -expected } else { expected });
        worker.abort();
    }
    sender.abort();
    Ok(())
}
