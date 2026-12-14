//! `symbols.instrument_id` is allocated in order when a symbol is created.

use lightning_infra::db;

#[tokio::test]
async fn a_new_symbol_gets_the_next_instrument_id() {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        eprintln!("skip: no DATABASE_URL");
        return;
    };
    let pg = db::create_pool_sized(&url, 2).await.expect("pool");
    db::run_migrations(&pg).await.expect("migrations");

    let mut tx = pg.begin().await.unwrap();
    let max: i32 = sqlx::query_scalar("SELECT COALESCE(MAX(instrument_id), 0) FROM symbols")
        .fetch_one(&mut *tx).await.unwrap();
    let mut ids = Vec::new();
    for name in ["SEQ_A_USDT", "SEQ_B_USDT"] {
        ids.push(sqlx::query_scalar::<_, i32>(
            "INSERT INTO symbols (symbol, base_asset, quote_asset) VALUES ($1, 'X', 'USDT') RETURNING instrument_id")
            .bind(name).fetch_one(&mut *tx).await.unwrap());
    }
    // An explicit id is kept, and the next one follows the largest.
    let explicit: i32 = sqlx::query_scalar(
        "INSERT INTO symbols (symbol, base_asset, quote_asset, instrument_id) VALUES ('SEQ_C_USDT', 'X', 'USDT', $1) RETURNING instrument_id")
        .bind(max + 100).fetch_one(&mut *tx).await.unwrap();
    let after: i32 = sqlx::query_scalar(
        "INSERT INTO symbols (symbol, base_asset, quote_asset) VALUES ('SEQ_D_USDT', 'X', 'USDT') RETURNING instrument_id")
        .fetch_one(&mut *tx).await.unwrap();
    tx.rollback().await.unwrap();

    assert_eq!(ids, vec![max + 1, max + 2]);
    assert_eq!((explicit, after), (max + 100, max + 101));
}
