use lightning_storage::pg::insurance::{Policy, Reservation::{Approved, Busy, Diverted}, configure, reserve, settle};
use sqlx::PgPool;

/// Run against an empty, disposable PostgreSQL database.
#[sqlx::test]
#[ignore = "requires an isolated PostgreSQL database"]
async fn shared_budget_survives_reconnect_and_replay() -> anyhow::Result<()> {
    let url = std::env::var("FUND_TEST_DATABASE_URL")?;
    let pool = PgPool::connect(&url).await?;
    sqlx::raw_sql("CREATE TABLE insurance_fund(id int PRIMARY KEY,balance_atoms bigint,updated_at timestamptz);
        INSERT INTO insurance_fund VALUES(1,100,now());
        CREATE TABLE insurance_balance_log(id bigserial,balance_atoms bigint,created_at timestamptz);
        INSERT INTO insurance_balance_log(balance_atoms,created_at) VALUES
          (200,now()-interval '3 hours'),(100,now()-interval '2 hours');")
        .execute(&pool).await?;
    sqlx::raw_sql(include_str!("../../../migrations/087_insurance_budget.sql")).execute(&pool).await?;
    let p = Policy { reserve_floor_atoms: 50, max_drawdown_bps: 2000,
        drawdown_window_secs: 3600, recovery_buffer_bps: 500 };
    configure(&pool, Some(p)).await?;
    assert!(configure(&pool, None).await.is_err());
    let (a,b) = futures::join!(reserve(&pool,p,1,5,1,20), reserve(&pool,p,2,6,1,20));
    let (a,b) = (a?,b?);
    assert!(matches!((a,b), (Approved,Diverted) | (Diverted,Approved)));
    let (id, user) = if a == Approved { (1,5) } else { (2,6) };
    assert_eq!(reserve(&pool,p,7,user,1,1).await?, Busy);
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM insurance_iocs").fetch_one(&pool).await?, 2);
    pool.close().await;
    let pool = PgPool::connect(&url).await?;
    assert_eq!(reserve(&pool,p,3,7,1,1).await?, Diverted);
    let mut tx = pool.begin().await?;
    assert!(settle(&mut tx,id,-21).await.is_err());
    settle(&mut tx,id,-20).await?;
    tx.rollback().await?;
    assert_eq!(reserve(&pool,p,4,8,1,1).await?, Diverted);
    let mut tx = pool.begin().await?;
    settle(&mut tx,id,-20).await?;
    settle(&mut tx,id,-20).await?;
    assert!(settle(&mut tx,id,-19).await.is_err());
    tx.commit().await?;
    let balance: i64 = sqlx::query_scalar("SELECT balance_atoms FROM insurance_fund").fetch_one(&pool).await?;
    assert_eq!(balance,80);
    sqlx::query("UPDATE insurance_fund SET balance_atoms=84").execute(&pool).await?;
    assert_eq!(reserve(&pool,p,5,9,1,1).await?, Diverted);
    sqlx::query("UPDATE insurance_fund SET balance_atoms=85").execute(&pool).await?;
    assert_eq!(reserve(&pool,p,7,user,1,5).await?, Approved);
    Ok(())
}
