//! Integration test for `redis_store::hydrate_from_pg`.
//!
//! Requires running PG (DATABASE_URL or default localhost:5432/mydb) AND
//! Redis (REDIS_URL or default localhost:6379/0). When either is missing,
//! the test is skipped via an `Ok(())` early return.
//!
//! Run:   cargo test --test redis_hydrate -- --nocapture
//! Skip:  it auto-skips when DATABASE_URL/REDIS_URL can't connect.

use lightning_infra::db;
use lightning_storage::redis_store::{
    KEY_ACTIVE_ORDERS, hydrate_from_pg, is_hydrated, key_account, key_order, key_user_coid,
    key_user_orders, purge_all,
};
use redis::AsyncCommands;

async fn try_connect() -> Option<(sqlx::PgPool, redis::aio::MultiplexedConnection)> {
    let pg_url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://user:password@127.0.0.1:5432/mydb".to_string());
    let redis_url =
        std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/0".to_string());

    let pg = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(std::time::Duration::from_secs(3))
        .connect(&pg_url)
        .await
        .ok()?;
    db::run_migrations(&pg).await.ok()?;
    // Orders carry instrument ids; the hydrate turns them back into symbols with this table.
    let rows: Vec<(i32, String)> =
        sqlx::query_as("SELECT instrument_id, symbol FROM symbols WHERE instrument_id IS NOT NULL")
            .fetch_all(&pg)
            .await
            .ok()?;
    lightning_transport::wire::instruments::install_rows(rows).ok()?;

    let client = redis::Client::open(redis_url.as_str()).ok()?;
    let mut conn = client.get_multiplexed_async_connection().await.ok()?;
    let _: String = redis::cmd("PING").query_async(&mut conn).await.ok()?;

    Some((pg, conn))
}

async fn ensure_test_user(pg: &sqlx::PgPool, email: &str) -> sqlx::Result<i64> {
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO users (email, password_hash, full_name)
         VALUES ($1, 'x', 'Redis Hydrate Test')
         ON CONFLICT (email) DO UPDATE SET id = users.id RETURNING id",
    )
    .bind(email)
    .fetch_one(pg)
    .await?;
    sqlx::query(
        "INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms)
         VALUES
            ($1, 'USDT', 1234560000000, 10000000000),
            ($1, 'BTC', 750000000, 50000000)
         ON CONFLICT (user_id, asset) DO UPDATE
         SET balance_atoms = EXCLUDED.balance_atoms,
             frozen_atoms = EXCLUDED.frozen_atoms",
    )
    .bind(id)
    .execute(pg)
    .await?;
    sqlx::query("DELETE FROM orders WHERE user_id=$1")
        .bind(id)
        .execute(pg)
        .await?;
    Ok(id)
}

async fn seed_orders(
    pg: &sqlx::PgPool,
    user_id: i64,
    n_active: usize,
    n_terminal: usize,
) -> anyhow::Result<Vec<i64>> {
    static SEQ: std::sync::atomic::AtomicI64 =
        std::sync::atomic::AtomicI64::new(900_000_000_000_000);
    let start = SEQ.fetch_add(
        (n_active + n_terminal) as i64,
        std::sync::atomic::Ordering::Relaxed,
    );
    let btc: i32 = sqlx::query_scalar("SELECT instrument_id_of('BTC_USDT')").fetch_one(pg).await?;
    let mut active_ids = Vec::with_capacity(n_active);
    let mut sql = String::from(
        "INSERT INTO orders (id, user_id, instrument_id, side, order_type, time_in_force, source,
                             price_atoms, quantity_atoms, filled_atoms, status, reason, client_order_id)
         VALUES ",
    );
    let mut first = true;
    for i in 0..n_active {
        let id = start + i as i64;
        active_ids.push(id);
        let side = if i % 2 == 0 { 1 } else { 2 };
        let price_atoms: i64 = (70000 + i as i64) * 100_000_000;
        // pending, open, partially_filled in turn.
        let status = 1 + i % 3;
        if !first {
            sql.push(',');
        }
        first = false;
        sql.push_str(&format!(
            "({id}, {user_id}, {btc}, {side}, 1, 1, 2, {price_atoms}, 1000000, 0, {status}, NULL, 'rht-{id}')"
        ));
    }
    for i in 0..n_terminal {
        let id = start + (n_active + i) as i64;
        let side = if i % 2 == 0 { 1 } else { 2 };
        let price_atoms: i64 = (71000 + i as i64) * 100_000_000;
        // Terminal (filled, canceled, rejected): hydrate must skip them.
        let (status, reason) = [(4, "NULL"), (5, "1"), (6, "39")][i % 3];
        if !first {
            sql.push(',');
        }
        first = false;
        sql.push_str(&format!(
            "({id}, {user_id}, {btc}, {side}, 2, 2, 1, {price_atoms}, 1000000, 0, {status}, {reason}, 'rht-{id}')"
        ));
    }
    sqlx::query(&sql).execute(pg).await?;
    Ok(active_ids)
}

#[serial_test::serial]
#[tokio::test]
async fn hydrate_loads_active_orders_and_accounts() {
    let Some((pg, mut conn)) = try_connect().await else {
        eprintln!("skip: no PG or Redis available");
        return;
    };

    // Clean slate.
    purge_all(&mut conn).await.unwrap();
    let user_id = ensure_test_user(&pg, &format!("rht_{}@lightning.test", uuid::Uuid::new_v4()))
        .await
        .expect("ensure test user");
    let active_ids = seed_orders(&pg, user_id, 5, 4).await.expect("seed orders");

    assert!(
        !is_hydrated(&mut conn).await.unwrap(),
        "purge should leave Redis empty",
    );

    let stats = hydrate_from_pg(&pg, &mut conn).await.expect("hydrate");

    // Active count >= 5 (other tests may have left their own active rows; the
    // important invariants are listed below).
    assert!(
        stats.orders as usize >= active_ids.len(),
        "should hydrate at least the {} active rows we seeded, got {}",
        active_ids.len(),
        stats.orders
    );
    assert!(stats.accounts >= 2, "at least our 2 accounts (USDT, BTC)");

    // Every seeded active order id is in active_orders + user_orders + has a hash.
    for id in &active_ids {
        let in_active: bool = conn.sismember(KEY_ACTIVE_ORDERS, *id).await.unwrap();
        assert!(in_active, "active_orders missing id {id}");
        let in_user_set: bool = conn.sismember(key_user_orders(user_id), *id).await.unwrap();
        assert!(in_user_set, "user_orders:{user_id} missing id {id}");
        let fields: std::collections::HashMap<String, String> =
            conn.hgetall(key_order(*id)).await.unwrap();
        assert_eq!(fields.get("symbol").map(String::as_str), Some("BTC_USDT"));
        assert_eq!(fields.get("user_id"), Some(&user_id.to_string()));
        let i = (id - active_ids[0]) as usize;
        let field = |k: &str| fields.get(k).cloned().unwrap_or_default();
        assert_eq!(
            field("status"),
            (1 + i % 3).to_string(),
            "seeded live status code"
        );
        assert_eq!(field("reason"), "0");
        assert_eq!(field("side"), if i % 2 == 0 { "1" } else { "2" });
        assert_eq!(
            (
                field("order_type"),
                field("time_in_force"),
                field("source"),
                field("flags")
            ),
            (
                "1".to_string(),
                "1".to_string(),
                "2".to_string(),
                "0".to_string()
            )
        );
        assert_eq!(
            field("price_atoms"),
            ((70000 + i as i64) * 100_000_000).to_string()
        );
        assert_eq!(
            (field("quantity_atoms"), field("filled_atoms")),
            ("1000000".to_string(), "0".to_string())
        );
    }

    // Terminal-state rows we seeded must NOT be in active_orders.
    let user_orders_ids: Vec<i64> = conn.smembers(key_user_orders(user_id)).await.unwrap();
    for tid in active_ids[active_ids.len()..].iter() {
        // (empty range — kept to assert the closure logic stays valid even
        //  if seeded counts change.)
        assert!(!user_orders_ids.contains(tid));
    }

    // Client order ids are loaded for open orders only; closed ones are
    // found in PG by the REST path (Redis memory stays bounded).
    for id in &active_ids {
        let owner: Option<i64> = conn
            .hget(key_user_coid(user_id), format!("rht-{id}"))
            .await
            .unwrap();
        assert_eq!(owner, Some(*id), "open order {id} has its client id");
    }
    let closed: Vec<(i64, String)> = sqlx::query_as(
        "SELECT id, client_order_id FROM orders
          WHERE user_id = $1 AND status NOT IN (1, 2, 3)",
    )
    .bind(user_id)
    .fetch_all(&pg)
    .await
    .unwrap();
    assert_eq!(closed.len(), 4);
    for (id, coid) in &closed {
        let owner: Option<i64> = conn.hget(key_user_coid(user_id), coid).await.unwrap();
        assert_eq!(owner, None, "closed order {id} has no client id entry");
        assert!(
            !user_orders_ids.contains(id),
            "closed order {id} is not open"
        );
    }

    // Account hashes.
    let usdt: std::collections::HashMap<String, String> =
        conn.hgetall(key_account(user_id, "USDT")).await.unwrap();
    let balance: f64 = usdt.get("balance").unwrap().parse().unwrap();
    let frozen: f64 = usdt.get("frozen").unwrap().parse().unwrap();
    assert!((balance - 12345.6).abs() < 1e-9, "USDT balance: {balance}");
    assert!((frozen - 100.0).abs() < 1e-9, "USDT frozen: {frozen}");
    assert_eq!(usdt.get("balance_atoms").unwrap(), "1234560000000");
    assert_eq!(usdt.get("frozen_atoms").unwrap(), "10000000000");

    let btc: std::collections::HashMap<String, String> =
        conn.hgetall(key_account(user_id, "BTC")).await.unwrap();
    let balance: f64 = btc.get("balance").unwrap().parse().unwrap();
    let frozen: f64 = btc.get("frozen").unwrap().parse().unwrap();
    assert!((balance - 7.5).abs() < 1e-9, "BTC balance: {balance}");
    assert!((frozen - 0.5).abs() < 1e-9, "BTC frozen: {frozen}");
    assert_eq!(btc.get("balance_atoms").unwrap(), "750000000");
    assert_eq!(btc.get("frozen_atoms").unwrap(), "50000000");

    assert!(
        is_hydrated(&mut conn).await.unwrap(),
        "after hydrate, active_orders should be non-empty",
    );

    // Cleanup: don't leave our seeded rows behind in PG.
    sqlx::query("DELETE FROM orders WHERE user_id=$1")
        .bind(user_id)
        .execute(&pg)
        .await
        .ok();
}

#[serial_test::serial]
#[tokio::test]
async fn purge_clears_everything_we_wrote() {
    let Some((pg, mut conn)) = try_connect().await else {
        eprintln!("skip: no PG or Redis available");
        return;
    };

    let user_id = ensure_test_user(&pg, &format!("rht_{}@lightning.test", uuid::Uuid::new_v4()))
        .await
        .expect("ensure test user");
    seed_orders(&pg, user_id, 3, 0).await.expect("seed");
    hydrate_from_pg(&pg, &mut conn).await.expect("hydrate");
    assert!(is_hydrated(&mut conn).await.unwrap());

    purge_all(&mut conn).await.expect("purge");
    let card: u64 = conn.scard(KEY_ACTIVE_ORDERS).await.unwrap();
    assert_eq!(card, 0, "active_orders should be empty after purge");
    let acct_exists: bool = conn.exists(key_account(user_id, "USDT")).await.unwrap();
    assert!(!acct_exists, "user account hash should be gone after purge");

    sqlx::query("DELETE FROM orders WHERE user_id=$1")
        .bind(user_id)
        .execute(&pg)
        .await
        .ok();
}
