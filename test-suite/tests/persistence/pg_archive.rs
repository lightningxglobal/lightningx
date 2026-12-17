//! The archive job moves rows older than the retention from the recent
//! tables to the archive tables, in batches, without losing or duplicating
//! any row (P-026). Requires PG at DATABASE_URL; skips when unreachable.

use lightning_storage::pg::archive::archive_once;
use sqlx::PgPool;

async fn try_pg() -> Option<PgPool> {
    let url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
    let pg = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .ok()?;
    lightning_infra::db::run_migrations(&pg).await.ok()?;
    lightning_infra::db::register_instrument(&pg, "BTC_USDT").await.ok()?;
    Some(pg)
}

const USER: i64 = 990_470_001;
const BASE_ID: i64 = 990_470_100;

async fn count(pg: &PgPool, sql: &str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(pg).await.expect("count")
}

async fn clean(pg: &PgPool) {
    for sql in [
        "DELETE FROM orders WHERE user_id = 990470001",
        "DELETE FROM trades WHERE trade_id BETWEEN 990470200 AND 990470299",
        "DELETE FROM fills WHERE user_id = 990470001",
        "DELETE FROM matching_events WHERE response_stream_id = 990470",
        "DELETE FROM users WHERE id = 990470001",
    ] {
        sqlx::query(sql).execute(pg).await.expect("clean");
    }
}

/// Five old rows and one fresh row in every recent table.
async fn seed(pg: &PgPool) {
    clean(pg).await;
    sqlx::query("INSERT INTO users (id, email, password_hash) VALUES ($1, 'arch@archive.test', 'x')")
        .bind(USER)
        .execute(pg)
        .await
        .expect("user");
    for i in 0..6i64 {
        // Rows 0..5 are 30 days old and one month apart is not needed: two
        // months exercise partition creation. Row 5 is fresh.
        let days = match i {
            0..=2 => 30,
            3..=4 => 70,
            _ => 0,
        };
        sqlx::query(
            "INSERT INTO orders_recent (id, user_id, instrument_id, side, order_type,
                    time_in_force, source, quantity_atoms, filled_atoms, status, created_at,
                    updated_at, closed_at)
             VALUES ($1, $2, instrument_id_of('BTC_USDT'), 1, 1, 1, 1, 10, 10, 4,
                     now() - make_interval(days => $3), now() - make_interval(days => $3),
                     now() - make_interval(days => $3))",
        )
        .bind(BASE_ID + i)
        .bind(USER)
        .bind(days)
        .execute(pg)
        .await
        .expect("order");
        sqlx::query(
            "INSERT INTO trades_recent (trade_id, buy_order_id, sell_order_id, taker_side,
                    price_atoms, quantity_atoms, created_at, instrument_id)
             VALUES ($1, 1, 2, 1, 100, 10, now() - make_interval(days => $2),
                     instrument_id_of('BTC_USDT'))",
        )
        .bind(990_470_200 + i)
        .bind(days)
        .execute(pg)
        .await
        .expect("trade");
        sqlx::query(
            "INSERT INTO fills_recent (trade_id, liquidity, order_id, user_id, side, price_atoms,
                    quantity_atoms, fee_atoms, realized_pnl_atoms, created_at, instrument_id, margin_mode)
             VALUES ($1, 1, $2, $3, 1, 100, 10, 0, 0, now() - make_interval(days => $4),
                     instrument_id_of('BTC_USDT'), $5)",
        )
        .bind(990_470_200 + i)
        .bind(BASE_ID + i)
        .bind(USER)
        .bind(days)
        .bind([None, Some(1i16), Some(2), Some(2), Some(1), Some(2)][i as usize])
        .execute(pg)
        .await
        .expect("fill");
        sqlx::query(
            "INSERT INTO matching_events_recent (sequence, response_stream_id, event_kind, order_id,
                    ts_ns, created_at, instrument_id)
             VALUES ($1, 990470, 1, $2, 1, now() - make_interval(days => $3),
                     instrument_id_of('BTC_USDT'))",
        )
        .bind(i)
        .bind(BASE_ID + i)
        .bind(days)
        .execute(pg)
        .await
        .expect("event");
    }
}

/// One sequence (the tests of a binary run in parallel on one database and
/// share the seed ids). The database may hold other suites' old rows, so only
/// this test's own rows are asserted.
#[tokio::test]
async fn old_rows_move_to_the_archive_in_batches_and_replays_change_nothing() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };

    // A retention longer than every seeded row moves none of them.
    seed(&pg).await;
    archive_once(&pg, 90 * 86_400, 100).await.expect("archive");
    assert_eq!(
        count(&pg, "SELECT count(*) FROM orders_recent WHERE user_id = 990470001").await,
        6
    );

    // Batch of 2 forces several rounds for the 5 old rows of each table.
    let stats = archive_once(&pg, 7 * 86_400, 2).await.expect("archive");
    let modes: Vec<Option<i16>> = sqlx::query_scalar(
        "SELECT margin_mode FROM fills_readable WHERE user_id=$1 ORDER BY trade_id")
        .bind(USER).fetch_all(&pg).await.unwrap();
    assert_eq!(modes, [None, Some(1), Some(2), Some(2), Some(1), Some(2)]);
    assert!(
        stats.orders >= 5 && stats.trades >= 5 && stats.fills >= 5 && stats.events >= 5,
        "{stats:?}"
    );
    let check = |pg: &PgPool| {
        let pg = pg.clone();
        async move {
            for (recent, archive, key) in [
                ("orders_recent", "orders_archive", "user_id = 990470001"),
                ("trades_recent", "trades_archive", "trade_id BETWEEN 990470200 AND 990470299"),
                ("fills_recent", "fills_archive", "user_id = 990470001"),
                ("matching_events_recent", "matching_events_archive", "response_stream_id = 990470"),
            ] {
                assert_eq!(count(&pg, &format!("SELECT count(*) FROM {recent} WHERE {key}")).await, 1, "{recent}");
                assert_eq!(count(&pg, &format!("SELECT count(*) FROM {archive} WHERE {key}")).await, 5, "{archive}");
            }
            // The old names still see every row exactly once.
            assert_eq!(count(&pg, "SELECT count(*) FROM orders WHERE user_id = 990470001").await, 6);
            assert_eq!(
                count(&pg, "SELECT count(*) FROM trades WHERE trade_id BETWEEN 990470200 AND 990470299").await,
                6
            );
        }
    };
    check(&pg).await;

    // Running it again leaves this test's rows exactly as they were.
    archive_once(&pg, 7 * 86_400, 2).await.expect("second run");
    check(&pg).await;

    clean(&pg).await;
}
