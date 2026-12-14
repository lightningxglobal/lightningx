//! Integration tests for desk::reconcile account invariant checks and the
//! durability-enforcing pool. (The legacy float/atoms drift check was
//! removed together with the float8 account columns — migration 018.) Requires a local PG (skips gracefully if
//! absent, same pattern as account_repository_atoms).

use lightning_domain::money::AmountAtoms;
use lightning_infra::db;
use lightning_storage::pg::account_repository::AccountRepository;
use lightning_storage::pg::reconcile::{check_account_invariants, hanging_frozen_for_users};
use sqlx::{PgPool, Row};
use uuid::Uuid;

fn pg_url() -> String {
    std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string())
}

async fn try_pg() -> Option<PgPool> {
    let pg = db::create_pool_sized(&pg_url(), 2).await.ok()?;
    db::run_migrations(&pg).await.ok()?;
    Some(pg)
}

async fn make_user(pg: &PgPool) -> Option<i64> {
    let email = format!("reconcile_{}@lightning.test", Uuid::new_v4());
    let row = sqlx::query("INSERT INTO users (email, password_hash) VALUES ($1, $2) RETURNING id")
        .bind(email)
        .bind("$argon2id$v=19$test$abcdefghijklmnopqrstuvwxyz0123456789")
        .fetch_one(pg)
        .await
        .ok()?;
    row.try_get("id").ok()
}

async fn seed_account_atoms(
    pg: &PgPool,
    user_id: i64,
    asset: &str,
    balance_atoms: i64,
    frozen_atoms: i64,
) {
    sqlx::query(
        "INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (user_id, asset) DO UPDATE SET
            balance_atoms = EXCLUDED.balance_atoms,
            frozen_atoms = EXCLUDED.frozen_atoms",
    )
    .bind(user_id)
    .bind(asset)
    .bind(balance_atoms)
    .bind(frozen_atoms)
    .execute(pg)
    .await
    .expect("seed account");
}

async fn seed_open_order(pg: &PgPool, user_id: i64) -> i64 {
    let id = (Uuid::new_v4().as_u128() % i64::MAX as u128) as i64;
    sqlx::query(
        "INSERT INTO orders (id, user_id, instrument_id, side, order_type, time_in_force, source,
                             price_atoms, quantity_atoms, status)
         VALUES ($1, $2, instrument_id_of('BTC_USDT'), 1, 1, 1, 1, 10000000000, 100000000, 3)",
    )
    .bind(id)
    .bind(user_id)
    .execute(pg)
    .await
    .expect("seed order");
    id
}

async fn cleanup(pg: &PgPool, user_ids: &[i64]) {
    for table in ["withdrawals", "fund_audit"] {
        let _ = sqlx::query(&format!(
            "DELETE FROM {table} WHERE user_id = ANY($1::bigint[])"
        ))
        .bind(user_ids)
        .execute(pg)
        .await;
    }
    let _ = sqlx::query("DELETE FROM orders WHERE user_id = ANY($1::bigint[])")
        .bind(user_ids)
        .execute(pg)
        .await;
    let _ = sqlx::query("DELETE FROM accounts WHERE user_id = ANY($1::bigint[])")
        .bind(user_ids)
        .execute(pg)
        .await;
    let _ = sqlx::query("DELETE FROM users WHERE id = ANY($1::bigint[])")
        .bind(user_ids)
        .execute(pg)
        .await;
}

#[tokio::test]
async fn pool_enforces_synchronous_commit_on() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let (value,): (String,) = sqlx::query_as("SHOW synchronous_commit")
        .fetch_one(&pg)
        .await
        .expect("show synchronous_commit");
    assert_eq!(value, "on");
}

/// Check 1: the wallet's frozen amount must equal the user's in-flight
/// withdrawals (amount + fee). Open orders do not count: orders reserve
/// margin in the trading account, never in the wallet.
#[tokio::test]
async fn wallet_frozen_must_match_in_flight_withdrawals() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let mut users = Vec::new();
    for _ in 0..3 {
        let Some(user) = make_user(&pg).await else {
            eprintln!("skip: cannot make user");
            cleanup(&pg, &users).await;
            return;
        };
        users.push(user);
    }
    let [withdrawing, leaker, trader] = [users[0], users[1], users[2]];

    // withdrawing: frozen by a pending withdrawal, no orders → clean.
    seed_account_atoms(&pg, withdrawing, "USDT", 1_000_000_000, 0).await;
    AccountRepository::new(&pg)
        .request_withdrawal(
            withdrawing,
            "USDT",
            "test",
            "addr",
            400_000_000,
            100_000_000,
        )
        .await
        .expect("request withdrawal");
    // leaker: frozen funds, no withdrawal → must be flagged.
    seed_account_atoms(&pg, leaker, "USDT", 1_000_000_000, 500_000_000).await;
    // trader: frozen funds and an open order, no withdrawal → flagged too.
    seed_account_atoms(&pg, trader, "USDT", 1_000_000_000, 500_000_000).await;
    seed_open_order(&pg, trader).await;

    let report = check_account_invariants(&pg)
        .await
        .expect("reconcile sweep");
    assert!(
        report.hanging_frozen_total >= 2,
        "the sweep counts the violations"
    );

    // The sweep's row list is capped; check these users directly.
    let flagged = hanging_frozen_for_users(&pg, &users)
        .await
        .expect("check 1 per user");
    let flagged_users: Vec<(i64, &str, i64)> = flagged
        .iter()
        .map(|r| (r.user_id, r.asset.as_str(), r.frozen_atoms))
        .collect();
    assert_eq!(
        flagged_users,
        vec![(leaker, "USDT", 500_000_000), (trader, "USDT", 500_000_000)],
        "only frozen funds without a withdrawal are reported, open order or not; \
         a pending withdrawal explains its freeze"
    );

    cleanup(&pg, &users).await;
    println!("account_reconcile wallet check: done");
}
