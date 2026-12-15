//! Migration 061 moves existing rows into the tiers and the old names keep
//! working as views (P-026).

use sqlx::{PgPool, postgres::PgPoolOptions};

async fn scratch_db() -> Option<(PgPool, PgPool, String)> {
    let url = std::env::var("DATABASE_URL").ok()?;
    let admin = PgPoolOptions::new().max_connections(1).connect(&url).await.ok()?;
    let name = format!("t061_{}", std::process::id());
    sqlx::query(&format!("CREATE DATABASE {name}")).execute(&admin).await.ok()?;
    let (base, _) = url.rsplit_once('/')?;
    let pg = PgPoolOptions::new()
        .max_connections(1)
        .connect(&format!("{base}/{name}"))
        .await
        .ok()?;
    Some((admin, pg, name))
}

fn migration_files() -> Vec<(String, String)> {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../migrations");
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "sql"))
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|p| {
            (
                p.file_stem().unwrap().to_string_lossy().into_owned(),
                std::fs::read_to_string(&p).unwrap(),
            )
        })
        .collect()
}

#[tokio::test]
async fn cutover_moves_rows_into_tiers_by_status_and_age() {
    let Some((admin, pg, name)) = scratch_db().await else {
        eprintln!("skip: no DATABASE_URL");
        return;
    };
    let files = migration_files();
    for (stem, sql) in &files {
        if stem.as_str() < "061" {
            sqlx::raw_sql(sql).execute(&pg).await.unwrap_or_else(|e| panic!("{stem}: {e}"));
        }
    }
    sqlx::raw_sql(
        "INSERT INTO symbols (symbol, base_asset, quote_asset) VALUES ('C61_USDT','C','USDT');
         INSERT INTO users (id, email, password_hash) VALUES (61, 'c61@example.test', 'x');",
    )
    .execute(&pg)
    .await
    .unwrap();
    // id, status, age in days of updated_at
    for (id, status, age) in [(1, 2, 30), (2, 5, 1), (3, 4, 30), (4, 6, 8), (5, 7, 0)] {
        sqlx::query(
            "INSERT INTO orders (id, user_id, instrument_id, side, order_type, time_in_force, source,
                                 quantity_atoms, status, created_at, updated_at)
             VALUES ($1, 61, instrument_id_of('C61_USDT'), 1, 1, 1, 1, 10, $2,
                     now() - make_interval(days => $3), now() - make_interval(days => $3))",
        )
        .bind(id as i64)
        .bind(status as i16)
        .bind(age)
        .execute(&pg)
        .await
        .unwrap();
    }
    sqlx::raw_sql(&files.iter().find(|(s, _)| s.starts_with("061")).unwrap().1)
        .execute(&pg)
        .await
        .unwrap();

    let count = |t: &'static str| {
        let pg = pg.clone();
        async move {
            sqlx::query_scalar::<_, i64>(&format!("SELECT count(*) FROM {t}"))
                .fetch_one(&pg)
                .await
                .unwrap()
        }
    };
    // Live and untriggered stay active whatever their age; a finished order
    // is recent for 7 days, archived after.
    assert_eq!(count("orders_active").await, 2);
    assert_eq!(count("orders_recent").await, 1);
    assert_eq!(count("orders_archive").await, 2);
    assert_eq!(count("orders").await, 5);
    assert_eq!(count("orders_readable").await, 5);

    // Old names still take writes: a terminal update moves the row.
    sqlx::query("UPDATE orders SET status = 5, reason = 2 WHERE id = 1").execute(&pg).await.unwrap();
    assert_eq!(count("orders_active").await, 1);
    assert_eq!(count("orders_recent").await, 2);
    sqlx::query("DELETE FROM orders WHERE id = 3").execute(&pg).await.unwrap();
    assert_eq!(count("orders").await, 4);

    pg.close().await;
    sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)")).execute(&admin).await.unwrap();
}
