//! `run_migrations` against PostgreSQL: a fresh database and the shared
//! test database (already migrated) end with the same schema, and running
//! it again changes nothing.
//!
//! Requires PG at DATABASE_URL (defaults to
//! postgres://user:password@localhost:5432/mydb). Skips when PG is
//! unreachable.

use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

fn base_url() -> String {
    std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string())
}

/// Not a test: tools/test-parallel.sh runs it to migrate the template
/// database that every test executable's database is copied from.
#[tokio::test]
#[ignore]
async fn migrate_database_url_only() {
    let pg = PgPoolOptions::new()
        .max_connections(1)
        .connect(&base_url())
        .await
        .expect("connect");
    lightning_infra::db::run_migrations(&pg)
        .await
        .expect("migrate");
    pg.close().await;
}

/// (table, column, type, nullable, default) for every column of the
/// public schema, sorted.
async fn schema(pg: &PgPool) -> Vec<(String, String, String, String, Option<String>)> {
    sqlx::query_as(
        "SELECT table_name::text, column_name::text, data_type::text, is_nullable::text,
                column_default::text
           FROM information_schema.columns
          WHERE table_schema = 'public'
          ORDER BY 1, 2",
    )
    .fetch_all(pg)
    .await
    .expect("read schema")
}

async fn migration_names(pg: &PgPool) -> Vec<String> {
    sqlx::query_scalar("SELECT version FROM _schema_migrations ORDER BY version")
        .fetch_all(pg)
        .await
        .expect("read migrations")
}

/// Drops the scratch database however the test ends (FORCE closes the
/// test's own connection if an assertion panicked with it open).
struct DropDatabase(String);

impl Drop for DropDatabase {
    fn drop(&mut self) {
        let name = self.0.clone();
        // Own thread and runtime: drop may run inside the test's runtime.
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                if let Ok(admin) = PgPoolOptions::new()
                    .max_connections(1)
                    .connect(&base_url())
                    .await
                {
                    let _ = sqlx::query(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
                        .execute(&admin)
                        .await;
                }
            });
        })
        .join();
    }
}

#[tokio::test]
async fn fresh_and_migrated_databases_end_with_the_same_schema() {
    let Ok(admin) = PgPoolOptions::new()
        .max_connections(1)
        .connect(&base_url())
        .await
    else {
        eprintln!("skip: no PG");
        return;
    };
    // The shared database: migrated before, as a deployment at 038 is.
    lightning_infra::db::run_migrations(&admin)
        .await
        .expect("migrate shared db");

    let name = format!("migrations_test_{}", std::process::id());
    sqlx::query(&format!("DROP DATABASE IF EXISTS {name}"))
        .execute(&admin)
        .await
        .unwrap();
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await
        .unwrap();
    let _drop_database = DropDatabase(name.clone());
    let fresh_url = match base_url().rsplit_once('/') {
        Some((server, _)) => format!("{server}/{name}"),
        None => panic!("DATABASE_URL has no database name"),
    };
    let fresh = PgPoolOptions::new()
        .max_connections(1)
        .connect(&fresh_url)
        .await
        .unwrap();

    lightning_infra::db::run_migrations(&fresh)
        .await
        .expect("migrate empty db");
    // The single pooled connection ran every migration: no session
    // setting a migration made may outlive it.
    let lock_timeout: String = sqlx::query_scalar("SHOW lock_timeout")
        .fetch_one(&fresh)
        .await
        .unwrap();
    assert_eq!(lock_timeout, "0", "a migration left lock_timeout set");
    let first = schema(&fresh).await;
    lightning_infra::db::run_migrations(&fresh)
        .await
        .expect("migrate again");
    assert_eq!(schema(&fresh).await, first, "second run changed the schema");

    assert_eq!(
        schema(&admin).await,
        first,
        "migrated and fresh schemas differ"
    );
    assert_eq!(migration_names(&admin).await, migration_names(&fresh).await);

    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../migrations");
    let mut files: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| {
            let path = e.unwrap().path();
            (path.extension()? == "sql").then(|| path.file_stem()?.to_str().map(String::from))?
        })
        .collect();
    files.sort();
    assert_eq!(
        migration_names(&fresh).await,
        files,
        "every file applied, nothing else"
    );
    fresh.close().await;
}

/// A scratch database `migrations_test_<pid>_<tag>` with every migration
/// applied; dropped when the guard drops.
async fn fresh_migrated_db(tag: &str) -> Option<(PgPool, DropDatabase)> {
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(&base_url())
        .await
        .ok()?;
    let name = format!("migrations_test_{}_{tag}", std::process::id());
    sqlx::query(&format!("DROP DATABASE IF EXISTS {name}"))
        .execute(&admin)
        .await
        .unwrap();
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await
        .unwrap();
    let guard = DropDatabase(name.clone());
    let url = match base_url().rsplit_once('/') {
        Some((server, _)) => format!("{server}/{name}"),
        None => panic!("DATABASE_URL has no database name"),
    };
    let pg = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .unwrap();
    lightning_infra::db::run_migrations(&pg)
        .await
        .expect("migrate empty db");
    Some((pg, guard))
}

async fn insert_user(pg: &PgPool) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO users (email, password_hash) VALUES ('m040@lightning.test', 'x') RETURNING id",
    )
    .fetch_one(pg)
    .await
    .unwrap()
}

/// A limit GTC buy from the REST API with the given status and reason.
async fn insert_order(pg: &PgPool, id: i64, user: i64, status: i16, reason: Option<i16>) {
    sqlx::query(
        "INSERT INTO orders (id, user_id, instrument_id, side, order_type, time_in_force, source,
                             price_atoms, quantity_atoms, status, reason)
         VALUES ($1, $2, instrument_id_of('BTC_USDT'), 1, 1, 1, 1, 5000000000000, 1000000, $3, $4)",
    )
    .bind(id)
    .bind(user)
    .bind(status)
    .bind(reason)
    .execute(pg)
    .await
    .unwrap();
}

/// 040 recreates `orders`: on a database that still has order rows it
/// fails with a message naming the wipe and drops nothing.
#[tokio::test]
async fn migration_040_refuses_existing_orders() {
    let Some((pg, _drop)) = fresh_migrated_db("refuse040").await else {
        eprintln!("skip: no PG");
        return;
    };
    let user = insert_user(&pg).await;
    insert_order(&pg, 1, user, 2, None).await;
    sqlx::query("DELETE FROM _schema_migrations WHERE version = '040_orders_codes'")
        .execute(&pg)
        .await
        .unwrap();

    let error = lightning_infra::db::run_migrations(&pg)
        .await
        .expect_err("040 must refuse")
        .to_string();
    assert!(error.contains("wipe"), "{error}");

    let kept: Vec<(i64, i16)> = sqlx::query_as("SELECT id, status FROM orders")
        .fetch_all(&pg)
        .await
        .unwrap();
    assert_eq!(kept, vec![(1, 2)]);
    let lock_timeout: String = sqlx::query_scalar("SHOW lock_timeout")
        .fetch_one(&pg)
        .await
        .unwrap();
    assert_eq!(
        lock_timeout, "0",
        "the refused migration left lock_timeout set"
    );
    pg.close().await;
}

/// 041 drops `trigger_orders`: a fresh database has none; on a database
/// that still has trigger rows it fails naming the wipe and drops nothing.
#[tokio::test]
async fn migration_041_drops_trigger_orders_and_refuses_existing_rows() {
    let Some((pg, _drop)) = fresh_migrated_db("refuse041").await else {
        eprintln!("skip: no PG");
        return;
    };
    let table: Option<String> = sqlx::query_scalar("SELECT to_regclass('trigger_orders')::text")
        .fetch_one(&pg)
        .await
        .unwrap();
    assert_eq!(table, None, "041 dropped trigger_orders");

    // A database that was not wiped: 026's table with a row, 041 not applied.
    let user = insert_user(&pg).await;
    sqlx::raw_sql(include_str!("../../../migrations/026_trigger_orders.sql"))
        .execute(&pg)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO trigger_orders (id, user_id, symbol, side, order_type, trigger_price_ticks,
                                     trigger_when, qty_lots)
         VALUES (1, $1, 'BTC_USDT', 'buy', 'market', 100, 'rising', 1)",
    )
    .bind(user)
    .execute(&pg)
    .await
    .unwrap();
    sqlx::query("DELETE FROM _schema_migrations WHERE version = '041_drop_trigger_orders'")
        .execute(&pg)
        .await
        .unwrap();

    let error = lightning_infra::db::run_migrations(&pg)
        .await
        .expect_err("041 must refuse")
        .to_string();
    assert!(error.contains("wipe"), "{error}");
    let kept: Vec<i64> = sqlx::query_scalar("SELECT id FROM trigger_orders")
        .fetch_all(&pg)
        .await
        .unwrap();
    assert_eq!(kept, vec![1]);
    let lock_timeout: String = sqlx::query_scalar("SHOW lock_timeout")
        .fetch_one(&pg)
        .await
        .unwrap();
    assert_eq!(
        lock_timeout, "0",
        "the refused migration left lock_timeout set"
    );

    // Emptied (the wipe), it runs and drops the table.
    sqlx::query("DELETE FROM trigger_orders")
        .execute(&pg)
        .await
        .unwrap();
    lightning_infra::db::run_migrations(&pg)
        .await
        .expect("041 on an empty table");
    let table: Option<String> = sqlx::query_scalar("SELECT to_regclass('trigger_orders')::text")
        .fetch_one(&pg)
        .await
        .unwrap();
    assert_eq!(table, None);
    pg.close().await;
}

async fn insert_trade(pg: &PgPool, trade_id: i64, taker_side: i16) {
    sqlx::query(
        "INSERT INTO trades (instrument_id, trade_id, buy_order_id, sell_order_id, taker_side,
                             price_atoms, quantity_atoms)
         VALUES (instrument_id_of('BTC_USDT'), $1, 11, 12, $2, 5000000000000, 1000000)",
    )
    .bind(trade_id)
    .bind(taker_side)
    .execute(pg)
    .await
    .unwrap();
}

/// 042 recreates `trades`: on a database that still has trade rows it
/// fails with a message naming the wipe and drops nothing.
#[tokio::test]
async fn migration_042_refuses_existing_trades() {
    let Some((pg, _drop)) = fresh_migrated_db("refuse042").await else {
        eprintln!("skip: no PG");
        return;
    };
    insert_trade(&pg, 7, 1).await;
    sqlx::query("DELETE FROM _schema_migrations WHERE version = '042_trade_ids_fills'")
        .execute(&pg)
        .await
        .unwrap();

    let error = lightning_infra::db::run_migrations(&pg)
        .await
        .expect_err("042 must refuse")
        .to_string();
    assert!(error.contains("wipe the database before 042"), "{error}");

    let kept: Vec<(String, i64)> = sqlx::query_as("SELECT symbol, trade_id FROM trades_readable")
        .fetch_all(&pg)
        .await
        .unwrap();
    assert_eq!(kept, vec![("BTC_USDT".to_string(), 7)]);
    let fills: Option<String> = sqlx::query_scalar("SELECT to_regclass('fills')::text")
        .fetch_one(&pg)
        .await
        .unwrap();
    assert_eq!(
        fills.as_deref(),
        Some("fills"),
        "the refused migration dropped nothing"
    );
    let applied: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM _schema_migrations WHERE version = '042_trade_ids_fills'",
    )
    .fetch_one(&pg)
    .await
    .unwrap();
    assert_eq!(applied, 0, "a refused migration is not recorded");
    let lock_timeout: String = sqlx::query_scalar("SHOW lock_timeout")
        .fetch_one(&pg)
        .await
        .unwrap();
    assert_eq!(
        lock_timeout, "0",
        "the refused migration left lock_timeout set"
    );
    pg.close().await;
}

/// `fills_readable` and `trades_readable` name every side and liquidity
/// code exactly as `lightning_model` does, and a `fills` row reads into
/// `DbFill`.
#[tokio::test]
async fn fills_readable_names() {
    use lightning_model::{Liquidity, Side};
    let Some((pg, _drop)) = fresh_migrated_db("fills_readable").await else {
        eprintln!("skip: no PG");
        return;
    };
    let sides: Vec<Side> = (1..=u8::MAX).filter_map(Side::from_code).collect();
    let liquidities: Vec<Liquidity> = (1..=u8::MAX).filter_map(Liquidity::from_code).collect();
    assert_eq!((sides.len(), liquidities.len()), (2, 2));
    let mut trade_id = 0i64;
    for side in &sides {
        for liquidity in &liquidities {
            trade_id += 1;
            sqlx::query(
                "INSERT INTO fills (instrument_id, trade_id, liquidity, order_id, user_id, side,
                                    price_atoms, quantity_atoms, fee_atoms, realized_pnl_atoms, created_at)
                 VALUES (instrument_id_of('BTC_USDT'), $1, $2, 11, 7, $3, 5000000000000, 1000000, -5, 0, NOW())",
            )
            .bind(trade_id)
            .bind(i16::from(liquidity.code()))
            .bind(i16::from(side.code()))
            .execute(&pg)
            .await
            .unwrap();
            let names: (String, String) = sqlx::query_as(
                "SELECT side_name, liquidity_name FROM fills_readable WHERE trade_id = $1",
            )
            .bind(trade_id)
            .fetch_one(&pg)
            .await
            .unwrap();
            assert_eq!(
                names,
                (side.name().to_string(), liquidity.name().to_string())
            );
        }
        insert_trade(&pg, 100 + i64::from(side.code()), i16::from(side.code())).await;
        let name: String =
            sqlx::query_scalar("SELECT taker_side_name FROM trades_readable WHERE trade_id = $1")
                .bind(100 + i64::from(side.code()))
                .fetch_one(&pg)
                .await
                .unwrap();
        assert_eq!(name, side.name());
    }
    let rows: Vec<lightning_domain::user::models::DbFill> =
        sqlx::query_as("SELECT * FROM fills_readable ORDER BY trade_id")
            .fetch_all(&pg)
            .await
            .unwrap();
    assert_eq!(rows.len(), 4);
    let first = &rows[0];
    let got = (
        first.trade_id,
        first.liquidity,
        first.side,
        first.fee_atoms,
        first.trading_account_no,
    );
    assert_eq!(got, (1, 1, 1, -5, 0));
    // The same (symbol, trade_id, liquidity) cannot be stored twice.
    let duplicate = sqlx::query(
        "INSERT INTO fills (instrument_id, trade_id, liquidity, order_id, user_id, side,
                            price_atoms, quantity_atoms, fee_atoms, realized_pnl_atoms, created_at)
         VALUES (instrument_id_of('BTC_USDT'), 1, 1, 99, 7, 1, 5000000000000, 1000000, 0, 0, NOW())",
    )
    .execute(&pg)
    .await;
    assert!(
        duplicate.is_err(),
        "primary key (symbol, trade_id, liquidity)"
    );
    pg.close().await;
}

/// `orders_readable` names every status and reason exactly as
/// `lightning_model` does.
#[tokio::test]
async fn readable_view_names_match_model() {
    use lightning_model::{OrderReason, OrderSource, OrderStatus, OrderType, Side, TimeInForce};
    let Some((pg, _drop)) = fresh_migrated_db("readable").await else {
        eprintln!("skip: no PG");
        return;
    };
    let user = insert_user(&pg).await;
    let statuses: Vec<OrderStatus> = (1..=u8::MAX).filter_map(OrderStatus::from_code).collect();
    let reasons: Vec<OrderReason> = (1..=u8::MAX).filter_map(OrderReason::from_code).collect();
    assert_eq!((statuses.len(), reasons.len()), (7, 32));
    let mut id = 0;
    for status in &statuses {
        id += 1;
        insert_order(&pg, id, user, i16::from(status.code()), None).await;
        let name: String =
            sqlx::query_scalar("SELECT status_name FROM orders_readable WHERE id = $1")
                .bind(id)
                .fetch_one(&pg)
                .await
                .unwrap();
        assert_eq!(name, status.name(), "status {}", status.code());
    }
    for reason in &reasons {
        id += 1;
        insert_order(
            &pg,
            id,
            user,
            i16::from(reason.status().code()),
            Some(i16::from(reason.code())),
        )
        .await;
        let name: String =
            sqlx::query_scalar("SELECT reason_name FROM orders_readable WHERE id = $1")
                .bind(id)
                .fetch_one(&pg)
                .await
                .unwrap();
        assert_eq!(name, reason.name(), "reason {}", reason.code());
    }
    // The other names of the fixed row: buy, limit, gtc, api_rest.
    let names: (String, String, String, String, Option<String>) = sqlx::query_as(
        "SELECT side_name, order_type_name, time_in_force_name, source_name, trigger_direction_name
           FROM orders_readable WHERE id = 1",
    )
    .fetch_one(&pg)
    .await
    .unwrap();
    assert_eq!(
        names,
        (
            Side::Buy.name().into(),
            OrderType::Limit.name().into(),
            TimeInForce::GTC.name().into(),
            OrderSource::ApiRest.name().into(),
            None
        )
    );
    // Every other code of the small enums, through the view as well.
    for (column, codes) in [
        (
            "side",
            (1..=u8::MAX)
                .filter_map(Side::from_code)
                .map(|v| (v.code(), v.name()))
                .collect::<Vec<_>>(),
        ),
        (
            "order_type",
            (1..=u8::MAX)
                .filter_map(OrderType::from_code)
                .map(|v| (v.code(), v.name()))
                .collect(),
        ),
        (
            "time_in_force",
            (1..=u8::MAX)
                .filter_map(TimeInForce::from_code)
                .map(|v| (v.code(), v.name()))
                .collect(),
        ),
        (
            "source",
            (1..=u8::MAX)
                .filter_map(OrderSource::from_code)
                .map(|v| (v.code(), v.name()))
                .collect(),
        ),
        (
            "trigger_direction",
            (1..=u8::MAX)
                .filter_map(lightning_model::TriggerDirection::from_code)
                .map(|v| (v.code(), v.name()))
                .collect(),
        ),
    ] {
        for (code, expected) in codes {
            sqlx::query(&format!("UPDATE orders SET {column} = $1 WHERE id = 1"))
                .bind(i16::from(code))
                .execute(&pg)
                .await
                .unwrap();
            let name: String = sqlx::query_scalar(&format!(
                "SELECT {column}_name FROM orders_readable WHERE id = 1"
            ))
            .fetch_one(&pg)
            .await
            .unwrap();
            assert_eq!(name, expected, "{column} {code}");
        }
    }
    pg.close().await;
}

/// Several processes start against one empty database at once (pg-writer,
/// OMS, account service; two tests in one binary): each runs
/// `run_migrations`, all succeed, and every migration is applied once.
#[tokio::test]
async fn concurrent_starters_migrate_an_empty_database() {
    let Ok(admin) = PgPoolOptions::new()
        .max_connections(1)
        .connect(&base_url())
        .await
    else {
        eprintln!("skip: no PG");
        return;
    };
    for round in 0..5 {
        let name = format!("migrations_race_{}_{round}", std::process::id());
        sqlx::query(&format!("DROP DATABASE IF EXISTS {name}"))
            .execute(&admin)
            .await
            .unwrap();
        sqlx::query(&format!("CREATE DATABASE {name}"))
            .execute(&admin)
            .await
            .unwrap();
        let _drop_database = DropDatabase(name.clone());
        let url = match base_url().rsplit_once('/') {
            Some((server, _)) => format!("{server}/{name}"),
            None => panic!("DATABASE_URL has no database name"),
        };
        let mut starters = Vec::new();
        for _ in 0..4 {
            starters.push(
                PgPoolOptions::new()
                    .max_connections(1)
                    .connect(&url)
                    .await
                    .unwrap(),
            );
        }
        use lightning_infra::db::run_migrations;
        let results = tokio::join!(
            run_migrations(&starters[0]),
            run_migrations(&starters[1]),
            run_migrations(&starters[2]),
            run_migrations(&starters[3]),
        );
        for (i, result) in [results.0, results.1, results.2, results.3]
            .iter()
            .enumerate()
        {
            assert!(result.is_ok(), "round {round}, starter {i}: {result:?}");
        }
        let names = migration_names(&starters[0]).await;
        let mut unique = names.clone();
        unique.dedup();
        assert_eq!(names, unique);
        assert_eq!(
            names.len(),
            migration_names(&admin).await.len(),
            "round {round}: every migration applied"
        );
        for pool in starters {
            pool.close().await;
        }
    }
}

/// A starter cancelled while waiting for the migration lock closes its
/// connection rather than returning it to the pool; a starter that released
/// the lock returns its connection, holding nothing.
#[tokio::test]
async fn a_cancelled_starter_does_not_return_its_connection_to_the_pool() {
    use sqlx::Connection;
    let Some((pg, _drop_database)) = fresh_migrated_db("cancel").await else {
        eprintln!("skip: no PG");
        return;
    };
    let mut holder = sqlx::PgConnection::connect_with(&pg.connect_options())
        .await
        .unwrap();
    let key: i64 = 0x6c69_6768_746e_6d67;
    let held: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(key)
        .fetch_one(&mut holder)
        .await
        .unwrap();
    assert!(held);

    let waited = tokio::time::timeout(
        std::time::Duration::from_millis(300),
        lightning_infra::db::run_migrations(&pg),
    )
    .await;
    assert!(waited.is_err(), "the starter waits while the lock is held");
    assert_eq!(
        pg.size(),
        0,
        "the cancelled starter's connection was closed"
    );

    sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(key)
        .execute(&mut holder)
        .await
        .unwrap();
    lightning_infra::db::run_migrations(&pg)
        .await
        .expect("migrate once the lock is free");
    assert_eq!(pg.size(), 1, "the connection went back to the pool");
    let still_held: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_locks
          WHERE locktype = 'advisory' AND objsubid = 1
            AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
            AND ((classid::bigint << 32) | objid::bigint) = $1",
    )
    .bind(key)
    .fetch_one(&mut holder)
    .await
    .unwrap();
    assert_eq!(still_held, 0, "nobody holds the migration lock");
    holder.close().await.unwrap();
    pg.close().await;
}
