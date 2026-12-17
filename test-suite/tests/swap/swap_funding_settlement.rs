//! S3.3/S3.4 — funding settlement through pg-writer's single-transaction
//! frame path:
//!   * every account delta matches funding::compute_settlement exactly;
//!   * Σ(deltas) + fund residue == 0 (the conservation law, no tolerance);
//!   * history row and schedule advance land in the SAME transaction;
//!   * replaying the frame is fully deduplicated (exactly-once);
//!   * a negative rate mirrors the direction (shorts pay longs).

use lightning_domain::risk::funding::compute_settlement;
use lightning_domain::risk::{PositionSide, RiskEngine};
use lightning_infra::db;
use lightning_oms::risk::risk_persist::hydrate_from_pg;
use lightning_storage::pg::pg_store::{PgWriteBatch, load_checkpoints};
use lightning_transport::wire::persist_event::{FundingSettledPayload, PersistFrame, pack_str};
use sqlx::PgPool;
use uuid::Uuid;

const PUBLISHER: u16 = 63_003;
const SYM: &str = "FUND_TST";
const SCALE: i64 = 1_000_000;
const MARK: i64 = 5_000_001; // odd mark → per-position truncation differs
const RATE: i64 = 100_000; // +0.01%: longs pay shorts
/// A symbol no build lists, held by a user outside the settlement.
const UNLISTED: &str = "ZZZ_FUND";

async fn try_pg() -> Option<PgPool> {
    let url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
    let pg = db::create_pool_sized(&url, 2).await.ok()?;
    db::run_migrations(&pg).await.ok()?;
    register_symbol(&pg, SYM).await;
    register_symbol(&pg, UNLISTED).await;
    Some(pg)
}

/// The symbol's `symbols` row exists and the process id table equals the database's,
/// so frames built with `instruments::ensure` carry ids the foreign keys accept.
async fn register_symbol(pg: &PgPool, symbol: &str) {
    lightning_infra::db::register_instrument(pg, symbol).await.expect("register symbol");
    lightning_transport::wire::instruments::install_rows(
        lightning_infra::db::load_instrument_rows(pg).await.expect("instrument rows"),
    )
    .expect("install instruments");
}

async fn make_user(pg: &PgPool) -> i64 {
    sqlx::query_scalar("INSERT INTO users (email, password_hash) VALUES ($1, $2) RETURNING id")
        .bind(format!("fund_{}@lightning.test", Uuid::new_v4()))
        .bind("$argon2id$v=19$test$abcdefghijklmnopqrstuvwxyz0123456789")
        .fetch_one(pg)
        .await
        .expect("make user")
}

async fn seed(pg: &PgPool, user: i64, side: &str, qty: i64) {
    seed_in(pg, user, SYM, side, qty).await;
}

async fn seed_in(pg: &PgPool, user: i64, symbol: &str, side: &str, qty: i64) {
    // Positions name the instrument by id: an unlisted test symbol still needs a `symbols` row.
    register_symbol(pg, symbol).await;
    sqlx::query(
        "INSERT INTO positions
           (user_id, instrument_id, side, qty_lots, entry_price_ticks, leverage,
            used_margin_atoms, cost_atoms)
         VALUES ($1, instrument_id_of($2), $3, $4, 5000000, 10, 1000, 10000)",
    )
    .bind(user)
    .bind(symbol)
    .bind(side)
    .bind(qty)
    .execute(pg)
    .await
    .expect("seed position");
    sqlx::query(
        "INSERT INTO risk_accounts
           (user_id, equity_atoms, used_margin_atoms, order_margin_atoms, cash_atoms, version)
         VALUES ($1, 1000000000000, 1000, 0, 1000000000000, 3)",
    )
    .bind(user)
    .execute(pg)
    .await
    .expect("seed account");
}

async fn equity(pg: &PgPool, user: i64) -> i64 {
    sqlx::query_scalar("SELECT equity_atoms FROM risk_accounts WHERE user_id = $1")
        .bind(user)
        .fetch_one(pg)
        .await
        .expect("equity")
}

async fn fund(pg: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT balance_atoms FROM insurance_fund WHERE id = 1")
        .fetch_one(pg)
        .await
        .expect("fund")
}

async fn cleanup(pg: &PgPool, users: &[i64]) {
    let _ = sqlx::query("DELETE FROM positions WHERE instrument_id IN (instrument_id_of($1), instrument_id_of($2))")
        .bind(SYM)
        .bind(UNLISTED)
        .execute(pg)
        .await;
    let _ = sqlx::query("DELETE FROM funding_decisions WHERE instrument_id = instrument_id_of($1)")
        .bind(SYM)
        .execute(pg)
        .await;
    let _ = sqlx::query("DELETE FROM funding_history WHERE instrument_id = instrument_id_of($1)")
        .bind(SYM)
        .execute(pg)
        .await;
    let _ = sqlx::query("DELETE FROM funding_state WHERE instrument_id = instrument_id_of($1)")
        .bind(SYM)
        .execute(pg)
        .await;
    let _ = sqlx::query("DELETE FROM persist_checkpoints WHERE publisher_id = $1")
        .bind(PUBLISHER as i32)
        .execute(pg)
        .await;
    let _ = sqlx::query("UPDATE insurance_fund SET balance_atoms = 0 WHERE id = 1")
        .execute(pg)
        .await;
    if !users.is_empty() {
        for sql in [
            "DELETE FROM risk_accounts WHERE user_id = ANY($1::bigint[])",
            "DELETE FROM users WHERE id = ANY($1::bigint[])",
        ] {
            let _ = sqlx::query(sql).bind(users).execute(pg).await;
        }
    }
}

/// Deletes the unlisted-symbol position rows (FUND_TST and ZZZ_FUND) on
/// drop, also when an assertion panics: left behind, they make every
/// later OMS hydrate on this database refuse to boot.
struct UnlistedRowsGuard;

impl Drop for UnlistedRowsGuard {
    fn drop(&mut self) {
        let url = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
        // Own thread and runtime: drop may run inside the test's runtime.
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                if let Ok(pg) = sqlx::postgres::PgPoolOptions::new()
                    .max_connections(1)
                    .connect(&url)
                    .await
                {
                    let _ = sqlx::query("DELETE FROM positions WHERE instrument_id IN (instrument_id_of($1), instrument_id_of($2))")
                        .bind(SYM)
                        .bind(UNLISTED)
                        .execute(&pg)
                        .await;
                }
            });
        })
        .join();
    }
}

fn frame(seq: u64, rate_e9: i64, settled_at_ms: i64) -> PersistFrame {
    let mut f = PersistFrame::funding_settled(FundingSettledPayload {
        instrument_id: lightning_transport::wire::instruments::ensure(&pack_str(SYM)),
        rate_e9,
        mark_price_ticks: MARK,
        notional_scale: SCALE,
        settled_at_ms,
        next_settlement_at_ms: settled_at_ms + 28_800_000,
    });
    f.publisher_id = PUBLISHER;
    f.seq = seq;
    f
}

#[tokio::test]
async fn settlement_is_atomic_exact_and_replay_safe() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    // Clears leftovers of an earlier run (cleanup deletes both symbols'
    // positions) and, through the guard, this run's rows however it ends.
    cleanup(&pg, &[]).await;
    let _unlisted_rows = UnlistedRowsGuard;
    // Uneven partition of equal OI so truncation residue is non-trivial.
    let (l1, l2, s1, s2) = (
        make_user(&pg).await,
        make_user(&pg).await,
        make_user(&pg).await,
        make_user(&pg).await,
    );
    seed(&pg, l1, "long", 33_333).await;
    seed(&pg, l2, "long", 66_667).await;
    seed(&pg, s1, "short", 99_999).await;
    seed(&pg, s2, "short", 1).await;
    // An orphan position must not generate a payment or change history totals.
    let orphan = make_user(&pg).await;
    seed(&pg, orphan, "long", 100).await;
    sqlx::query("DELETE FROM risk_accounts WHERE user_id=$1")
        .bind(orphan)
        .execute(&pg)
        .await
        .unwrap();
    // A position in a symbol the build does not list: settlement of SYM
    // must leave it alone and settle the others.
    let stray = make_user(&pg).await;
    seed_in(&pg, stray, UNLISTED, "long", 5).await;
    let stray_before = equity(&pg, stray).await;
    let users = [l1, l2, s1, s2];
    let before: Vec<i64> = {
        let mut v = Vec::new();
        for &u in &users {
            v.push(equity(&pg, u).await);
        }
        v
    };

    // ── Apply via the frame path ────────────────────────────────────────
    sqlx::query(
        "INSERT INTO funding_decisions
           (instrument_id, settled_at_ms, next_settlement_at_ms, rate_e9, mark_price_ticks,
            index_price_atoms, premium_avg_e9, interest_rate_e9, interval_secs, sample_count)
         VALUES (instrument_id_of($1), 1700000000000, 1700028800000, $2, $3,
                 5000000000000, 123, 100000, 28800, 480)",
    )
    .bind(SYM)
    .bind(RATE)
    .bind(MARK)
    .execute(&pg)
    .await
    .unwrap();
    let mut conflict = PgWriteBatch::new();
    assert!(conflict.push(&frame(1, -RATE, 1_700_000_000_000)));
    assert!(conflict.flush(&pg).await.is_err());
    assert_eq!(equity(&pg, l1).await, before[0]);

    let mut batch = PgWriteBatch::new();
    assert!(batch.push(&frame(1, RATE, 1_700_000_000_000)));
    batch.flush(&pg).await.expect("settlement flush");

    // Re-delivery without a checkpoint floor exercises the history guard.
    let mut redelivery = PgWriteBatch::new();
    assert!(redelivery.push(&frame(1, RATE, 1_700_000_000_000)));
    redelivery.flush(&pg).await.unwrap();
    let meta: (i64, i64, i64, i32, i32) = sqlx::query_as(
        "SELECT index_price_atoms, premium_avg_e9, interest_rate_e9, interval_secs, sample_count
         FROM funding_history_readable WHERE symbol=$1",
    )
    .bind(SYM)
    .fetch_one(&pg)
    .await
    .unwrap();
    assert_eq!(meta, (5_000_000_000_000, 123, 100_000, 28_800, 480));

    // Expected deltas straight from the shared function.
    let expected = compute_settlement(
        vec![
            (l1, lightning_model::MarginKind::Cross, PositionSide::Long, 33_333),
            (l2, lightning_model::MarginKind::Cross, PositionSide::Long, 66_667),
            (s1, lightning_model::MarginKind::Cross, PositionSide::Short, 99_999),
            (s2, lightning_model::MarginKind::Cross, PositionSide::Short, 1),
        ]
        .into_iter(),
        MARK,
        SCALE,
        RATE,
    );

    let mut sum_deltas: i64 = 0;
    for (i, &u) in users.iter().enumerate() {
        let got = equity(&pg, u).await - before[i];
        let want = expected
            .deltas
            .iter()
            .find(|d| d.user_id == u)
            .map(|d| d.equity_delta_atoms)
            .unwrap_or(0);
        assert_eq!(
            got, want,
            "user {u} delta must match the shared math exactly"
        );
        let receipts: Vec<i64> = sqlx::query_scalar(
            "SELECT amount_atoms FROM funding_payments WHERE user_id=$1",
        )
        .bind(u)
        .fetch_all(&pg)
        .await
        .unwrap();
        assert_eq!(receipts, [got]);
        sum_deltas += got;
    }
    let orphan_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM funding_payments WHERE user_id=$1",
    )
    .bind(orphan)
    .fetch_one(&pg)
    .await
    .unwrap();
    assert_eq!(orphan_count, 0);
    let fund_now = fund(&pg).await;
    assert_eq!(
        sum_deltas + fund_now,
        0,
        "Σ(account deltas) + fund residue must be EXACTLY zero"
    );
    assert_eq!(
        fund_now, expected.residue_atoms,
        "residue lands in the fund"
    );
    // Longs paid, shorts received (positive rate).
    assert!(equity(&pg, l1).await < before[0] && equity(&pg, s1).await > before[2]);

    // History + schedule advanced in the same transaction.
    let (hist_count, paid, recv, residue): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT COUNT(*)::bigint, COALESCE(SUM(long_paid_atoms),0)::bigint,
                COALESCE(SUM(short_received_atoms),0)::bigint,
                COALESCE(SUM(fund_residue_atoms),0)::bigint
           FROM funding_history_readable WHERE symbol = $1",
    )
    .bind(SYM)
    .fetch_one(&pg)
    .await
    .expect("history");
    assert_eq!(hist_count, 1);
    assert_eq!(paid, expected.long_paid_atoms);
    assert_eq!(recv, expected.short_received_atoms);
    assert_eq!(residue, expected.residue_atoms);
    let next_ms: i64 = sqlx::query_scalar(
        "SELECT (EXTRACT(EPOCH FROM next_settlement_at) * 1000)::bigint
           FROM funding_state_readable WHERE symbol = $1",
    )
    .bind(SYM)
    .fetch_one(&pg)
    .await
    .expect("state");
    assert_eq!(next_ms, 1_700_000_000_000 + 28_800_000, "schedule advanced");

    // ── Replay: same seq must be fully deduplicated ─────────────────────
    let mut replay = PgWriteBatch::new();
    replay.set_applied_floors(load_checkpoints(&pg).await.expect("floors"));
    assert!(
        !replay.push(&frame(1, RATE, 1_700_000_000_000)),
        "dup rejected"
    );
    let fund_after_replay = fund(&pg).await;
    assert_eq!(fund_after_replay, fund_now, "replay must not settle twice");

    // ── Negative rate mirrors direction ─────────────────────────────────
    let l1_before = equity(&pg, l1).await;
    let s1_before = equity(&pg, s1).await;
    let mut batch2 = PgWriteBatch::new();
    batch2.set_applied_floors(load_checkpoints(&pg).await.expect("floors"));
    assert!(batch2.push(&frame(2, -RATE, 1_700_000_100_000)));
    batch2.flush(&pg).await.expect("negative-rate flush");
    assert!(
        equity(&pg, l1).await > l1_before && equity(&pg, s1).await < s1_before,
        "negative rate: shorts pay longs"
    );

    // ── Restart: the settled funding must survive a hydrate ─────────────
    // The two settlements above mirror each other exactly, so settle once
    // more: equity must now differ from the seed for the check to bite.
    let mut batch3 = PgWriteBatch::new();
    batch3.set_applied_floors(load_checkpoints(&pg).await.expect("floors"));
    assert!(batch3.push(&frame(3, RATE, 1_700_000_200_000)));
    batch3.flush(&pg).await.expect("third flush");
    assert_ne!(
        equity(&pg, l1).await,
        before[0],
        "funding moved the long's equity"
    );
    // Each settlement moved cash with equity and left the version alone
    // (funding is a relative delta, not ordered against snapshots).
    for &u in &users {
        let (eq, cash, version): (i64, Option<i64>, i64) = sqlx::query_as(
            "SELECT equity_atoms, cash_atoms, version FROM risk_accounts WHERE user_id = $1",
        )
        .bind(u)
        .fetch_one(&pg)
        .await
        .expect("risk row");
        assert_eq!(cash, Some(eq), "user {u}: cash moves with funding");
        assert_eq!(version, 3, "user {u}: funding does not touch the version");
    }
    // The unlisted symbol's row was never touched.
    assert_eq!(
        equity(&pg, stray).await,
        stray_before,
        "unlisted position settled nothing"
    );
    let stray_qty: i64 = sqlx::query_scalar("SELECT qty_lots FROM positions WHERE user_id = $1")
        .bind(stray)
        .fetch_one(&pg)
        .await
        .expect("stray position");
    assert_eq!(stray_qty, 5);
    // Two legs per account. Opposite sides net to zero, same sides pay twice.
    let previous = [equity(&pg, l1).await, equity(&pg, l2).await];
    sqlx::query(
        "INSERT INTO positions (user_id,instrument_id,margin_mode,side,qty_lots,
                                entry_price_ticks,leverage,used_margin_atoms,cost_atoms)
         SELECT user_id,instrument_id,2,CASE WHEN user_id=$1 THEN 'short' ELSE 'long' END,
                qty_lots,entry_price_ticks,leverage,used_margin_atoms,cost_atoms
           FROM positions WHERE user_id IN ($1,$2) AND margin_mode=1",
    ).bind(l1).bind(l2).execute(&pg).await.unwrap();
    let boundary = 1_700_028_800_000;
    for seq in [4, 5] {
        let mut batch = PgWriteBatch::new();
        batch.set_applied_floors(load_checkpoints(&pg).await.unwrap());
        assert!(!batch.push(&frame(seq - 1, RATE, boundary)));
        assert!(batch.push(&frame(seq, RATE, boundary)));
        batch.flush(&pg).await.unwrap();
    }
    for (i, uid) in [l1, l2].into_iter().enumerate() {
        let legs: Vec<(i16,i64)> = sqlx::query_as(
            "SELECT margin_mode,amount_atoms FROM funding_payments
             WHERE user_id=$1 AND settled_at=to_timestamp($2::double precision/1000) ORDER BY margin_mode",
        ).bind(uid).bind(boundary).fetch_all(&pg).await.unwrap();
        let payment = [33_333_i64, 66_667][i] * MARK / 10_000;
        let isolated = if i == 0 { payment } else { -payment };
        assert_eq!(legs, [(1, -payment), (2, isolated)]);
        let cash: i64 = sqlx::query_scalar("SELECT cash_atoms FROM risk_accounts WHERE user_id=$1")
            .bind(uid).fetch_one(&pg).await.unwrap();
        assert_eq!(cash, previous[i] - payment + isolated);
        assert_eq!(equity(&pg, uid).await, cash);
    }
    // A boot that finds an open position it cannot price refuses, naming
    // it, instead of panicking or dropping the position.
    let error = hydrate_from_pg(&RiskEngine::new(), &pg)
        .await
        .expect_err("unlisted position")
        .to_string();
    assert!(error.contains(UNLISTED) || error.contains(SYM), "{error}");
    // Neither FUND_TST nor ZZZ_FUND has SymbolRules; the accounts are what
    // this restart check is about.
    let _ = sqlx::query("DELETE FROM positions WHERE instrument_id IN (instrument_id_of($1), instrument_id_of($2))")
        .bind(SYM)
        .bind(UNLISTED)
        .execute(&pg)
        .await;
    let engine = RiskEngine::new();
    hydrate_from_pg(&engine, &pg).await.expect("hydrate");
    for &u in &users {
        let pg_equity = equity(&pg, u).await;
        let acct = engine.accounts.get(&u).expect("hydrated account");
        assert_eq!(
            acct.equity, pg_equity,
            "user {u}: funding survives the restart"
        );
        assert_eq!(
            acct.available_margin
                .load(std::sync::atomic::Ordering::Relaxed),
            pg_equity - 1000,
            "user {u}: available = cash - used - order"
        );
    }

    cleanup(&pg, &[l1, l2, s1, s2, stray, orphan]).await;
    println!("DONE settlement_is_atomic_exact_and_replay_safe");
}
