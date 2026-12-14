//! Integration test for `pg_store::backfill_from_redis` — seed Redis with
//! orders that don't exist in PG, run backfill, verify rows now in PG.
//!
//! Requires PG at DATABASE_URL and Redis at REDIS_URL. Skips when either
//! is unreachable.

use lightning_storage::pg::pg_store::backfill_from_redis;
use lightning_storage::redis_store::{KEY_ACTIVE_ORDERS, apply_frame, key_order, key_user_orders};
use lightning_transport::wire::persist_event::{OrderUpsertV2Payload, PersistFrame, pack_str};
use redis::AsyncCommands;
use sqlx::{PgPool, Row};
use uuid::Uuid;

async fn try_pg() -> Option<PgPool> {
    let url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .ok()
}

async fn try_redis() -> Option<redis::aio::MultiplexedConnection> {
    let url = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/0".to_string());
    let client = redis::Client::open(url).ok()?;
    let mut conn = client.get_multiplexed_async_connection().await.ok()?;
    let _: String = redis::cmd("PING").query_async(&mut conn).await.ok()?;
    Some(conn)
}

async fn make_user(pg: &PgPool) -> Option<i64> {
    let email = format!("backfill_{}@lightning.test", Uuid::new_v4());
    let row = sqlx::query("INSERT INTO users (email, password_hash) VALUES ($1, $2) RETURNING id")
        .bind(email)
        .bind("$argon2id$v=19$test$abcdefghijklmnopqrstuvwxyz0123456789")
        .fetch_one(pg)
        .await
        .ok()?;
    let id: i64 = row.try_get("id").ok()?;
    Some(id)
}

async fn purge(conn: &mut redis::aio::MultiplexedConnection, user_id: i64, ids: &[i64]) {
    let mut pipe = redis::pipe();
    for id in ids {
        pipe.del(key_order(*id)).ignore();
        pipe.srem(KEY_ACTIVE_ORDERS, id).ignore();
    }
    pipe.del(key_user_orders(user_id)).ignore();
    let _: () = pipe.query_async(conn).await.unwrap_or(());
}

#[serial_test::serial]
#[tokio::test]
async fn backfill_inserts_missing_rows_from_redis() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let Some(mut conn) = try_redis().await else {
        eprintln!("skip: no Redis");
        return;
    };
    let Some(user_id) = make_user(&pg).await else {
        eprintln!("skip: cannot make user");
        return;
    };

    let id_present: i64 = 970_002_000_001;
    let id_missing: i64 = 970_002_000_002;
    purge(&mut conn, user_id, &[id_present, id_missing]).await;

    // Seed both in Redis.
    for id in [id_present, id_missing] {
        let mut client_order_id = [0u8; 32];
        client_order_id[..4].copy_from_slice(b"bf-1");
        let f = PersistFrame::order_upsert_v2(OrderUpsertV2Payload {
            id,
            user_id,
            instrument_id: lightning_transport::wire::instruments::ensure(&pack_str("BTC_USDT")),
            trading_account_no: 0,
            side: 1,          // buy
            order_type: 1,    // limit
            time_in_force: 4, // post_only
            flags: 1,         // reduce_only
            source: 2,        // api_ws
            status: 3,        // partially_filled
            reason: 0,
            client_order_id_len: if id == id_missing { 4 } else { 0 },
            price_atoms: 7_100_000_000_000,
            quantity_atoms: 5_000_000,
            filled_atoms: 1_000_000,
            parent_order_id: 0,
            client_order_id: if id == id_missing {
                client_order_id
            } else {
                [0; 32]
            },
            created_at_ms: 1_700_000_000_000,
        });
        apply_frame(&mut conn, &f).await.unwrap();
    }

    // Only `id_present` exists in PG.
    sqlx::query(
        "INSERT INTO orders (id, user_id, instrument_id, side, order_type, time_in_force, source,
                             price_atoms, quantity_atoms, status)
         VALUES ($1, $2, instrument_id_of('BTC_USDT'), 1, 1, 1, 2, 7100000000000, 5000000, 2)",
    )
    .bind(id_present)
    .bind(user_id)
    .execute(&pg)
    .await
    .expect("seed present in PG");

    // Sanity.
    let pre_in_pg: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM orders WHERE id = ANY($1::bigint[])")
            .bind(&[id_present, id_missing])
            .fetch_one(&pg)
            .await
            .unwrap();
    assert_eq!(pre_in_pg, 1, "PG should start with only id_present");

    let stats = backfill_from_redis(&pg, &mut conn).await.unwrap();
    assert!(stats.redis_orders_scanned >= 2);
    assert!(
        stats.missing_in_pg >= 1,
        "should detect id_missing as missing: stats={stats:?}"
    );
    assert!(stats.backfilled >= 1, "should backfill at least id_missing");

    let post_in_pg: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM orders WHERE id = ANY($1::bigint[])")
            .bind(&[id_present, id_missing])
            .fetch_one(&pg)
            .await
            .unwrap();
    assert_eq!(post_in_pg, 2, "PG should have both after backfill");

    // Confirm backfilled row carries the correct decoded fields.
    let row: (String, i16, i16, i16, i16, i16, Option<i64>, i64, i64, i16, Option<i16>) = sqlx::query_as(
        "SELECT symbol, side, order_type, time_in_force, flags, source, price_atoms, quantity_atoms,
                filled_atoms, status, reason
           FROM orders_readable WHERE id=$1",
    )
    .bind(id_missing)
    .fetch_one(&pg)
    .await
    .unwrap();
    assert_eq!(
        row,
        (
            "BTC_USDT".to_string(),
            1,
            1,
            4,
            1,
            2,
            Some(7_100_000_000_000),
            5_000_000,
            1_000_000,
            3,
            None
        )
    );
    let coid: (Option<String>, Option<i64>, i64) = sqlx::query_as(
        "SELECT client_order_id, parent_order_id, (extract(epoch from created_at) * 1000)::bigint
           FROM orders WHERE id=$1",
    )
    .bind(id_missing)
    .fetch_one(&pg)
    .await
    .unwrap();
    assert_eq!(coid, (Some("bf-1".to_string()), None, 1_700_000_000_000));

    // Cleanup.
    sqlx::query("DELETE FROM orders WHERE id = ANY($1::bigint[])")
        .bind(&[id_present, id_missing])
        .execute(&pg)
        .await
        .ok();
    sqlx::query("DELETE FROM users WHERE id=$1")
        .bind(user_id)
        .execute(&pg)
        .await
        .ok();
    purge(&mut conn, user_id, &[id_present, id_missing]).await;
}

#[serial_test::serial]
#[tokio::test]
async fn backfill_is_idempotent_when_pg_already_has_everything() {
    let Some(pg) = try_pg().await else {
        return;
    };
    let Some(mut conn) = try_redis().await else {
        return;
    };

    // Run twice — second should report 0 backfilled.
    let _first = backfill_from_redis(&pg, &mut conn).await.unwrap();
    let second = backfill_from_redis(&pg, &mut conn).await.unwrap();
    assert_eq!(
        second.backfilled, 0,
        "second run should backfill 0 (state already converged): stats={second:?}"
    );
}
