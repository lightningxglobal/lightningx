use lightning_storage::pg::adl::{AdlCaseKey, AdlCommitEpochs, settle_prepared_adl};
use sqlx::PgPool;

/// The two-OMS smoke supplies its own prepared accounts and disposable database.
#[sqlx::test]
#[ignore = "run from the two-OMS smoke with its prepared ADL case"]
async fn post_prepared_smoke_case() {
    let database_url = std::env::var("ADL_STORAGE_TEST_DATABASE_URL").unwrap();
    let pool = PgPool::connect(&database_url).await.unwrap();
    let ioc: String = sqlx::query_scalar(
        "SELECT ioc_order_id::text FROM adl_cases_readable
         WHERE status='pending' AND symbol='BTC_USDT' AND bankrupt_user_id=5 AND counterparty_user_id=6
           AND bankrupt_epoch=1 AND counterparty_epoch=1 AND decision_epoch=1
           AND bankrupt_commit_safe AND counterparty_commit_safe",
    ).fetch_one(&pool).await.unwrap();
    let key = AdlCaseKey { symbol: "BTC_USDT", bankrupt_user_id: 5,
        bankrupt_epoch: 1, ioc_order_id: ioc.parse().unwrap() };
    let epochs = AdlCommitEpochs { bankrupt: 1, counterparty: 1, decision: 1 };
    let mut conn = pool.acquire().await.unwrap();
    let receipt = settle_prepared_adl(&mut conn, key, epochs).await.unwrap().expect("prepared ADL receipt");
    assert_eq!((receipt.bankrupt.cash_atoms, receipt.counterparty.cash_atoms), (0, 100_800_000_000));
    assert_eq!((receipt.bankrupt.position_lots, receipt.counterparty.position_lots), (0, 0));
}
