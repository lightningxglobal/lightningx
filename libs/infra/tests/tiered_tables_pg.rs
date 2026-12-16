//! Migration 060: orders/trades/fills/matching_events tiers (P-026).

use lightning_infra::db;
use sqlx::PgPool;

async fn pool() -> Option<PgPool> {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        eprintln!("skip: no DATABASE_URL");
        return None;
    };
    let pg = db::create_pool_sized(&url, 2).await.expect("pool");
    db::run_migrations(&pg).await.expect("migrations");
    Some(pg)
}

async fn partitions(pg: &PgPool, parent: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM pg_inherits WHERE inhparent = $1::regclass",
    )
    .bind(parent)
    .fetch_one(pg)
    .await
    .unwrap_or_else(|e| panic!("{parent}: {e}"))
}

#[tokio::test]
async fn tiers_have_the_designed_partition_counts() {
    let Some(pg) = pool().await else { return };
    for (table, want) in [
        ("orders_active", 16),
        ("orders_recent", 16),
        ("fills_recent", 16),
        ("trades_recent", 8),
        ("matching_events_recent", 8),
    ] {
        assert_eq!(partitions(&pg, table).await, want, "{table}");
    }
    // Archives are monthly: the current month exists, the job adds more.
    for table in ["orders_archive", "trades_archive", "fills_archive", "matching_events_archive"] {
        assert!(partitions(&pg, table).await >= 1, "{table}");
    }
}

#[tokio::test]
async fn only_exchange_order_ids_must_be_unique_for_a_user() {
    let Some(pg) = pool().await else { return };
    let mut tx = pg.begin().await.unwrap();
    sqlx::query("INSERT INTO symbols (symbol, base_asset, quote_asset) VALUES ('T060_USDT','X','USDT') ON CONFLICT DO NOTHING")
        .execute(&mut *tx).await.unwrap();
    let uid: i64 = sqlx::query_scalar(
        "INSERT INTO users (email, password_hash) VALUES ('t060@example.test', 'x') RETURNING id",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let ins = "INSERT INTO orders_active (id, user_id, side, order_type, time_in_force, source,
               quantity_atoms, status, client_order_id, instrument_id)
               VALUES ($1, $2, 1, 1, 1, 1, 10, 1, 'dup', instrument_id_of('T060_USDT'))";
    sqlx::query(ins).bind(900_000_001_i64).bind(uid).execute(&mut *tx).await.unwrap();
    sqlx::query(ins).bind(900_000_002_i64).bind(uid).execute(&mut *tx).await.unwrap();
    let err = sqlx::query(ins).bind(900_000_001_i64).bind(uid).execute(&mut *tx).await.unwrap_err();
    assert!(err.as_database_error().unwrap().is_unique_violation());
}

#[tokio::test]
async fn parked_updates_can_carry_a_user_id() {
    let Some(pg) = pool().await else { return };
    let has: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.columns
          WHERE table_name = 'order_parked_updates' AND column_name = 'user_id'",
    )
    .fetch_one(&pg)
    .await
    .unwrap();
    assert_eq!(has, 1);
}
