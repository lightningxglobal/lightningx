//! S1.4 round-trip — the property that makes positions durable:
//!
//!   engine A (fills happen) → margin_state_frames → PgWriteBatch.flush
//!     → PG → hydrate_from_pg → engine B
//!
//! must leave engine B field-equivalent to engine A (modulo mark price,
//! which re-converges on the first tick: hydrate pins it to entry and
//! zeroes uPnL by design). Also covers the index structures on_fill
//! normally maintains (symbol_position_index, symbol_oi_lots) and the
//! insurance fund, including a NEGATIVE fund balance.

use lightning_domain::risk::{PositionSide, RiskEngine, RiskStatus};
use lightning_infra::db;
use lightning_model::Side;
use lightning_oms::risk::risk_persist::{hydrate_from_pg, margin_state_frames, risk_account_frame};
use lightning_storage::pg::pg_store::PgWriteBatch;
use sqlx::PgPool;
use std::sync::atomic::Ordering;
use uuid::Uuid;

const PUBLISHER: u16 = 63_002;
// A real symbol: the hydrate refuses a position in an unlisted symbol, so
// a synthetic one cannot be hydrated here. The test deletes every BTC_USDT position row first, because the
// full-table hydrate would otherwise count other suites' leftovers in the
// open-interest assertion. Test binaries run one after another, so no
// other suite is writing these rows meanwhile.
const SYM: [u8; 16] = *b"BTC_USDT\0\0\0\0\0\0\0\0";

async fn try_pg() -> Option<PgPool> {
    let url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
    let pg = db::create_pool_sized(&url, 2).await.ok()?;
    db::run_migrations(&pg).await.ok()?;
    Some(pg)
}

async fn make_user(pg: &PgPool) -> i64 {
    sqlx::query_scalar("INSERT INTO users (email, password_hash) VALUES ($1, $2) RETURNING id")
        .bind(format!("pos_hyd_{}@lightning.test", Uuid::new_v4()))
        .bind("$argon2id$v=19$test$abcdefghijklmnopqrstuvwxyz0123456789")
        .fetch_one(pg)
        .await
        .expect("make user")
}

async fn cleanup(pg: &PgPool, users: &[i64]) {
    for sql in [
        "DELETE FROM positions WHERE user_id = ANY($1::bigint[])",
        "DELETE FROM risk_accounts WHERE user_id = ANY($1::bigint[])",
        "DELETE FROM users WHERE id = ANY($1::bigint[])",
    ] {
        let _ = sqlx::query(sql).bind(users).execute(pg).await;
    }
    let _ = sqlx::query("DELETE FROM persist_checkpoints WHERE publisher_id = $1")
        .bind(PUBLISHER as i32)
        .execute(pg)
        .await;
    let _ = sqlx::query("UPDATE insurance_fund SET balance_atoms = 0 WHERE id = 1")
        .execute(pg)
        .await;
}

#[tokio::test]
async fn crashed_engine_state_roundtrips_through_pg() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let long_user = make_user(&pg).await;
    let short_user = make_user(&pg).await;
    cleanup(&pg, &[]).await; // reset fund + stale checkpoints
    // Clear every row for our symbol, including other suites' leftovers.
    // HYD_TEST is the synthetic symbol this test used before; rows it left
    // behind make the hydrate refuse the unlisted symbol.
    let _ = sqlx::query("DELETE FROM positions WHERE instrument_id IN (SELECT instrument_id FROM symbols WHERE symbol IN ('BTC_USDT', 'HYD_TEST'))")
        .execute(&pg)
        .await;

    // ── Engine A: two users, opposite positions, fund debited ──────────
    // Realistic economics in ATOMS (S2; rules: scale 1e6, maint 50bps, 10x):
    // entry $50,000 = 5_000_000 ticks; 0.1 BTC = 100_000 lots →
    // notional 5_000 USDT, initial margin 500 USDT (5e10 atoms) at 10x.
    const A: i64 = 1_000_000; // atoms per cent, keeps the numbers readable
    let a = RiskEngine::new();
    a.initialize_account(long_user, 60_000 * A); // $600 — thin on purpose
    a.initialize_account(short_user, 200_000 * A);
    a.check_and_reserve_margin(long_user, 50_000 * A)
        .expect("reserve long");
    a.on_fill(
        long_user,
        lightning_transport::wire::instruments::ensure(&SYM),
        Side::Buy,
        5_000_000,
        100_000,
        50_000 * A,
        1_000_000,
        10,
        50,
        0,
    );
    a.check_and_reserve_margin(short_user, 75_000 * A)
        .expect("reserve short");
    a.on_fill(
        short_user,
        lightning_transport::wire::instruments::ensure(&SYM),
        Side::Sell,
        5_000_000,
        150_000,
        75_000 * A,
        1_000_000,
        10,
        50,
        0,
    );
    // Socialised-loss debt: fund can be negative through the round-trip.
    a.insurance_fund_atoms.store(-12_345, Ordering::Relaxed);

    // ── Crash boundary: frames → PG (what the desk publishes on fills) ─
    lightning_transport::wire::instruments::ensure(&SYM); // the writer only admits listed instruments
    let mut batch = PgWriteBatch::new();
    let mut seq = 0u64;
    // The OMS publishes the fund as the delta since the last frame (the
    // writer refuses absolute fund frames); the fund started at 0 here.
    let fund_delta = lightning_transport::wire::persist_event::PersistFrame::insurance_fund_delta(
        a.insurance_fund(),
    );
    for user in [long_user, short_user] {
        let frames = margin_state_frames(&a, user, &SYM)
            .into_iter()
            .filter(|frame| frame.as_insurance_fund_set().is_none());
        for mut frame in frames.chain((user == short_user).then_some(fund_delta)) {
            seq += 1;
            frame.publisher_id = PUBLISHER;
            frame.seq = seq;
            assert!(batch.push(&frame), "frame admitted");
        }
    }
    batch.flush(&pg).await.expect("flush");

    // ── Engine B: hydrate from PG only ──────────────────────────────────
    let b = RiskEngine::new();
    let stats = hydrate_from_pg(&b, &pg).await.expect("hydrate");
    assert!(stats.accounts >= 2, "both accounts restored");
    assert_eq!(stats.insurance_fund_atoms, -12_345, "fund debt survives");

    // Position equivalence (the essentials persisted, the rest recomputed
    // through the SAME calc path on_fill uses).
    for user in [long_user, short_user] {
        let pa = a.positions.get(&a.legacy_key(user, lightning_transport::wire::instruments::ensure(&SYM))).expect("A position");
        let pb = b.positions.get(&b.legacy_key(user, lightning_transport::wire::instruments::ensure(&SYM))).expect("B position");
        assert_eq!(pa.side, pb.side, "side");
        assert_eq!(pa.qty_lots, pb.qty_lots, "qty");
        assert_eq!(pa.entry_price_ticks, pb.entry_price_ticks, "entry");
        assert_eq!(pa.leverage, pb.leverage, "leverage");
        assert_eq!(pa.initial_margin, pb.initial_margin, "margin");
        assert_eq!(
            pa.cost_atoms, pb.cost_atoms,
            "cost basis (PnL-bearing, S2.4)"
        );
        assert_eq!(
            pa.maintenance_margin, pb.maintenance_margin,
            "maint recomputed equal"
        );
        assert_eq!(
            pa.liquidation_price_ticks, pb.liquidation_price_ticks,
            "liq price recomputed equal"
        );
        assert_eq!(
            pa.bankruptcy_price_ticks, pb.bankruptcy_price_ticks,
            "bankruptcy price recomputed equal"
        );
    }
    assert_eq!(
        b.positions.get(&b.legacy_key(long_user, lightning_transport::wire::instruments::ensure(&SYM))).unwrap().side,
        PositionSide::Long
    );
    assert_eq!(
        b.positions.get(&b.legacy_key(short_user, lightning_transport::wire::instruments::ensure(&SYM))).unwrap().side,
        PositionSide::Short
    );

    // Account equivalence: equity/used/order/status survive exactly.
    for user in [long_user, short_user] {
        let aa = a.accounts.get(&user).expect("A acct");
        let ab = b.accounts.get(&user).expect("B acct");
        assert_eq!(aa.equity, ab.equity, "equity");
        assert_eq!(aa.used_margin, ab.used_margin, "used margin");
        assert_eq!(
            aa.order_margin.load(Ordering::Relaxed),
            ab.order_margin.load(Ordering::Relaxed),
            "order margin"
        );
        assert_eq!(aa.status, ab.status, "status");
        assert_eq!(ab.status, RiskStatus::Normal);
        // available absorbs uPnL-at-snapshot (0 here: no mark move in A).
        assert_eq!(
            aa.available_margin.load(Ordering::Relaxed),
            ab.available_margin.load(Ordering::Relaxed),
            "available margin"
        );
    }

    // Index structures rebuilt: the risk tick and OI cap see the world.
    let idx = b.symbol_position_index.get(&lightning_transport::wire::instruments::ensure(&SYM)).expect("index");
    assert!(idx.contains(&(long_user, lightning_model::MarginKind::Cross)) && idx.contains(&(short_user, lightning_model::MarginKind::Cross)));
    assert_eq!(
        b.symbol_oi_lots.get(&lightning_transport::wire::instruments::ensure(&SYM)).unwrap().load(Ordering::Relaxed),
        100_000 + 150_000,
        "gross open interest restored"
    );

    // The hydrated engine is ALIVE: a mark-price move triggers its risk
    // tick exactly as a never-died engine. Dump to $44,240: the long's
    // uPnL = -576_000 ticks × 100_000 lots × 1e6 / 1e6 = -57_600·A atoms →
    // equity 2_400·A atoms, inside (0, maintenance=2_500·A] — the
    // LiquidationPending branch (deeper and it would be Bankruptcy,
    // which is a different, fund-absorbing path).
    b.update_mark_price(lightning_transport::wire::instruments::ensure(&SYM), 4_424_000, 1_000_000);
    let events = b.run_risk_tick();
    assert!(
        events.iter().any(|e| e.user_id == long_user),
        "hydrated long position must be liquidatable by the live tick"
    );

    cleanup(&pg, &[long_user, short_user]).await;
}

async fn risk_row(pg: &PgPool, user: i64) -> (i64, Option<i64>, i64) {
    sqlx::query_as("SELECT equity_atoms, cash_atoms, version FROM risk_accounts WHERE user_id = $1")
        .bind(user)
        .fetch_one(pg)
        .await
        .expect("risk account row")
}

/// A restart must resume the account version from PG: otherwise the new
/// engine's snapshots start at version 1 and pg-writer ignores them all.
#[tokio::test]
async fn hydrated_engine_snapshots_still_reach_pg() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let user = make_user(&pg).await;

    // Engine A persists a few snapshots: the row reaches version 3.
    let a = RiskEngine::new();
    a.initialize_account(user, 1_000);
    let mut batch = PgWriteBatch::new();
    for _ in 0..3 {
        assert!(batch.push(&risk_account_frame(&a, user).unwrap()));
    }
    batch.flush(&pg).await.expect("flush A");
    assert_eq!(risk_row(&pg, user).await, (1_000, Some(1_000), 3));

    // Restart: hydrate B, change it, persist one snapshot.
    let b = RiskEngine::new();
    hydrate_from_pg(&b, &pg).await.expect("hydrate");
    assert_eq!(
        b.accounts
            .get(&user)
            .unwrap()
            .version
            .load(Ordering::Relaxed),
        3
    );
    // The transfer stamps version 4, the frame below version 5.
    b.transfer_in(user, 500, |_| {}).unwrap();
    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&risk_account_frame(&b, user).unwrap()));
    batch.flush(&pg).await.expect("flush B");
    assert_eq!(
        risk_row(&pg, user).await,
        (1_500, Some(1_500), 5),
        "post-restart snapshot applied"
    );

    // Not cleanup(): it resets the insurance fund, which the round-trip
    // test in this binary may be asserting on concurrently.
    for sql in [
        "DELETE FROM risk_accounts WHERE user_id = $1",
        "DELETE FROM users WHERE id = $1",
    ] {
        let _ = sqlx::query(sql).bind(user).execute(&pg).await;
    }
    println!("DONE hydrated_engine_snapshots_still_reach_pg");
}

#[tokio::test]
async fn dual_margin_replay_hydrate_and_close_one_leg() {
    use lightning_model::MarginKind::{Cross, Isolated};
    use lightning_oms::risk::risk_persist::margin_state_frames_for;
    use lightning_transport::wire::persist_event::{PersistFrame, PositionDeletePayload};
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let uid = make_user(&pg).await;
    let instrument = lightning_transport::wire::instruments::ensure(&SYM);
    let cross = (uid, instrument, Cross);
    let iso = (uid, instrument, Isolated);
    let a = RiskEngine::new();
    a.initialize_account(uid, 200_000_000_000);
    let mut batch = PgWriteBatch::new();
    let mut seq = 0;
    let publisher = PUBLISHER + 1;
    let mut replay = Vec::new();
    for (key, side, qty) in [(cross, Side::Sell, 100_000), (iso, Side::Buy, 50_000)] {
        a.on_fill_for(key, side, 5_000_000, qty, qty * 500_000, 0, 1_000_000, 10, 50, 0);
        for mut f in margin_state_frames_for(&a, key).into_iter().take(2) {
            seq += 1;
            f.publisher_id = publisher;
            f.seq = seq;
            assert!(batch.push(&f));
            replay.push(f);
        }
    }
    batch.flush(&pg).await.unwrap();
    let b = RiskEngine::new();
    hydrate_from_pg(&b, &pg).await.unwrap();
    for key in [cross, iso] {
        let old = a.positions.get(&key).unwrap();
        let new = b.positions.get(&key).unwrap();
        assert_eq!((old.side, old.qty_lots, old.cost_atoms, old.initial_margin),
                   (new.side, new.qty_lots, new.cost_atoms, new.initial_margin));
    }
    let view = b.account_view(uid).unwrap();
    assert_eq!((view.equity, view.used_margin, view.available),
               (200_000_000_000, 75_000_000_000, 125_000_000_000));
    let before = b.symbol_open_interest_lots(instrument);
    b.on_fill_for(iso, Side::Sell, 5_000_000, 50_000, 0, 0, 1_000_000, 10, 50, 0);
    for mut f in margin_state_frames_for(&b, iso).into_iter().take(2) {
        seq += 1;
        f.publisher_id = publisher;
        f.seq = seq;
        assert!(batch.push(&f));
    }
    for f in replay.iter().rev() { assert!(!batch.push(f)); }
    batch.flush(&pg).await.unwrap();
    let mut invalid = PersistFrame::position_delete(PositionDeletePayload {
        user_id: uid, instrument_id: instrument, trading_account_no: 0, margin_mode: 0,
    });
    invalid.publisher_id = publisher;
    invalid.seq = seq + 1;
    assert!(batch.push(&invalid));
    assert!(batch.flush(&pg).await.is_err());
    let saved: i64 = sqlx::query_scalar("SELECT max(last_seq) FROM persist_checkpoints WHERE publisher_id=$1")
        .bind(i32::from(publisher)).fetch_one(&pg).await.unwrap();
    assert_eq!(saved, seq as i64);
    let c = RiskEngine::new();
    hydrate_from_pg(&c, &pg).await.unwrap();
    assert!(!c.positions.contains_key(&iso));
    assert_eq!(c.positions.get(&cross).unwrap().qty_lots, 100_000);
    assert_eq!(before - c.symbol_open_interest_lots(instrument), 50_000);
    assert_eq!(c.account_view(uid).unwrap().used_margin, 50_000_000_000);
    sqlx::query("DELETE FROM persist_checkpoints WHERE publisher_id=$1").bind(i32::from(publisher)).execute(&pg).await.unwrap();
    cleanup(&pg, &[uid]).await;
}

#[tokio::test]
async fn migrate_existing_position_modes() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let mut tx = pg.begin().await.unwrap();
    let schema = format!("margin_{}", Uuid::new_v4().simple());
    sqlx::raw_sql(&format!("CREATE SCHEMA {schema}; SET LOCAL search_path TO {schema},public;
        CREATE TABLE positions (LIKE public.positions INCLUDING DEFAULTS);
        ALTER TABLE positions DROP COLUMN margin_mode, ADD PRIMARY KEY (user_id, instrument_id);
        CREATE TABLE isolated_margin_markets (user_id bigint, instrument_id integer);
        INSERT INTO isolated_margin_markets VALUES (2,42), (1,43);
        INSERT INTO positions(user_id,instrument_id,side,qty_lots,entry_price_ticks,leverage,used_margin_atoms,cost_atoms)
            VALUES (1,42,'long',1,100,10,10,100),(2,42,'short',2,100,10,20,200);
        CREATE VIEW positions_readable AS SELECT p.*, s.symbol FROM positions p JOIN public.symbols s USING (instrument_id);"))
        .execute(&mut *tx).await.unwrap();
    sqlx::raw_sql(include_str!("../../../migrations/088_position_margin_mode.sql"))
        .execute(&mut *tx).await.unwrap();
    let rows: Vec<(i16,i64)> = sqlx::query_as("SELECT margin_mode,cost_atoms FROM positions ORDER BY user_id")
        .fetch_all(&mut *tx).await.unwrap();
    assert_eq!(rows, [(1,100),(2,200)]);
    tx.rollback().await.unwrap();
}
