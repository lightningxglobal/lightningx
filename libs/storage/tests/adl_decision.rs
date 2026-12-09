use lightning_domain::risk::{PositionSide, RiskStatus};
use lightning_storage::pg::adl::{
    AdlBookBefore, AdlCaseKey, AdlCommitEpochs, AdlLeg, AdlLegPosting, AdlPostResult,
    apply_adl_leg, commit_ready_adl, pending_adl_legs,
};
use sqlx::{PgPool, Executor};

const EPOCHS: AdlCommitEpochs = AdlCommitEpochs { bankrupt: 7, counterparty: 9, decision: 12 };

async fn seed(pool: &PgPool, bankrupt: i64, winner: i64, winning_lots: i64) {
    sqlx::query(
        "INSERT INTO users (id,email,password_hash) VALUES ($1,$1::text || '@adl.test','x'),
          ($2,$2::text || '@adl.test','x')",
    ).bind(bankrupt).bind(winner).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO risk_accounts (user_id,cash_atoms,equity_atoms,used_margin_atoms,order_margin_atoms,version)
         VALUES ($1,5,-5,10,0,3), ($2,100,100+10*$3,10*$3,0,5)",
    ).bind(bankrupt).bind(winner).bind(winning_lots).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO positions (user_id,symbol,side,qty_lots,entry_price_ticks,leverage,used_margin_atoms,cost_atoms)
         VALUES ($1,'BTC_USDT','long',1,100,10,10,100), ($2,'BTC_USDT','short',$3,100,10,10*$3,100*$3)",
    ).bind(bankrupt).bind(winner).bind(winning_lots).execute(pool).await.unwrap();
    sqlx::query(
        r#"INSERT INTO adl_cases (
            symbol,ioc_order_id,bankrupt_user_id,bankrupt_owner,bankrupt_epoch,bankrupt_side,bankrupt_version,
            counterparty_user_id,counterparty_owner,counterparty_epoch,counterparty_version,decision_epoch,
            qty_lots,settlement_price_ticks,settlement_plan,bankrupt_prepared_until,counterparty_prepared_until
         ) VALUES ('BTC_USDT',11,$1,1,7,0,4,$2,0,9,5,12,1,90,
            '{"price_ticks":90,
              "bankrupt":{"cost_reduction_atoms":100,"margin_release_atoms":10,"realized_pnl_atoms":-10,
                           "cash_delta_atoms":-5,"insurance_delta_atoms":-5},
              "counterparty":{"cost_reduction_atoms":100,"margin_release_atoms":10,"realized_pnl_atoms":10,
                               "cash_delta_atoms":10,"insurance_delta_atoms":0}}',
            clock_timestamp()+interval '30 seconds',clock_timestamp()+interval '30 seconds')"#,
    ).bind(bankrupt).bind(winner).execute(pool).await.unwrap();
}

fn key(bankrupt_user_id: i64) -> AdlCaseKey<'static> {
    AdlCaseKey { symbol: "BTC_USDT", bankrupt_user_id, bankrupt_epoch: 7, ioc_order_id: 11 }
}

fn bankrupt_posting(user_id: i64) -> AdlLegPosting {
    AdlLegPosting {
        owner: 1, user_id, leg: AdlLeg::Bankrupt,
        before: AdlBookBefore { version: 3, cash_atoms: 5, equity_atoms: -5, used_margin_atoms: 10,
            side: PositionSide::Long, qty_lots: 1, cost_atoms: 100, position_margin_atoms: 10 },
        version: 5, equity_atoms: 0, status: RiskStatus::Normal,
    }
}

fn winning_posting(user_id: i64, lots: i64) -> AdlLegPosting {
    AdlLegPosting {
        owner: 0, user_id, leg: AdlLeg::Counterparty,
        before: AdlBookBefore { version: 5, cash_atoms: 100, equity_atoms: 100 + 10 * lots,
            used_margin_atoms: 10 * lots, side: PositionSide::Short,
            qty_lots: lots, cost_atoms: 100 * lots, position_margin_atoms: 10 * lots },
        version: 6, equity_atoms: 100 + 10 * lots, status: RiskStatus::Normal,
    }
}

async fn balances(pool: &PgPool, user_id: i64) -> (i64, i64, i64) {
    sqlx::query_as("SELECT cash_atoms,equity_atoms,used_margin_atoms FROM risk_accounts WHERE user_id=$1")
        .bind(user_id).fetch_one(pool).await.unwrap()
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL database migrated through 052"]
async fn committed_adl_posts_each_leg_once_and_recovers_an_unposted_leg() {
    let url = std::env::var("ADL_STORAGE_TEST_DATABASE_URL").expect("disposable database URL");
    let pool = PgPool::connect(&url).await.unwrap();
    for (bankrupt, winner, winning_lots) in [(1001, 1002, 2), (1003, 1004, 1)] {
        seed(&pool, bankrupt, winner, winning_lots).await;
        let case = key(bankrupt);
        let mut publisher = pool.acquire().await.unwrap();
        assert!(!commit_ready_adl(&mut publisher, case, EPOCHS).await.unwrap(), "legacy leases cannot commit");
        sqlx::query("UPDATE adl_cases SET bankrupt_commit_safe=TRUE WHERE bankrupt_user_id=$1")
            .bind(bankrupt).execute(&pool).await.unwrap();
        assert!(!commit_ready_adl(&mut publisher, case, EPOCHS).await.unwrap(), "one safe lease is insufficient");
        sqlx::query("UPDATE adl_cases SET counterparty_commit_safe=TRUE WHERE bankrupt_user_id=$1")
            .bind(bankrupt).execute(&pool).await.unwrap();
        let stale = AdlCommitEpochs { decision: 11, ..EPOCHS };
        assert!(!commit_ready_adl(&mut publisher, case, stale).await.unwrap());
        let stale_owner = AdlCommitEpochs { counterparty: 8, ..EPOCHS };
        assert!(!commit_ready_adl(&mut publisher, case, stale_owner).await.unwrap());
        assert!(commit_ready_adl(&mut publisher, case, EPOCHS).await.unwrap());
        let committed_at: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            "SELECT committed_at FROM adl_cases WHERE bankrupt_user_id=$1",
        ).bind(bankrupt).fetch_one(&pool).await.unwrap();
        publisher.close().await.unwrap();
        let mut publisher = pool.acquire().await.unwrap();
        assert!(commit_ready_adl(&mut publisher, case, EPOCHS).await.unwrap(),
            "a coordinator retry after reconnect must find its durable decision");

        let mut bad = winning_posting(winner, winning_lots);
        bad.before.equity_atoms -= 1;
        assert!(apply_adl_leg(&mut publisher, case, &bad).await.is_err());
        assert_eq!(balances(&pool, winner).await, (100, 100 + 10 * winning_lots, 10 * winning_lots));

        let first = bankrupt_posting(bankrupt);
        if bankrupt == 1001 {
            pool.execute("DELETE FROM insurance_fund WHERE id=1").await.unwrap();
            assert!(apply_adl_leg(&mut publisher, case, &first).await.is_err());
            assert_eq!(balances(&pool, bankrupt).await, (5, -5, 10));
            let position_lots: i64 = sqlx::query_scalar("SELECT qty_lots FROM positions WHERE user_id=$1")
                .bind(bankrupt).fetch_one(&pool).await.unwrap();
            assert_eq!(position_lots, 1, "a failed fund posting rolled back the position deletion");
            pool.execute("INSERT INTO insurance_fund (id,balance_atoms) VALUES (1,0)").await.unwrap();
        }
        assert_eq!(apply_adl_leg(&mut publisher, case, &first).await.unwrap(), AdlPostResult::Applied);
        publisher.close().await.unwrap();
        let mut recovered = pool.acquire().await.unwrap();
        let pending = pending_adl_legs(&mut recovered, 0, 10).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!((pending[0].bankrupt_user_id, pending[0].user_id, pending[0].leg),
            (bankrupt, winner, AdlLeg::Counterparty));
        let mut wrong_owner = bankrupt_posting(bankrupt);
        wrong_owner.owner = 0;
        assert!(apply_adl_leg(&mut recovered, case, &wrong_owner).await.is_err());
        assert_eq!(apply_adl_leg(&mut recovered, case, &first).await.unwrap(), AdlPostResult::AlreadyApplied);
        let second = winning_posting(winner, winning_lots);
        assert_eq!(apply_adl_leg(&mut recovered, case, &second).await.unwrap(), AdlPostResult::Applied);
        assert_eq!(apply_adl_leg(&mut recovered, case, &second).await.unwrap(), AdlPostResult::AlreadyApplied);
        assert!(pending_adl_legs(&mut recovered, 0, 10).await.unwrap().is_empty());
        assert!(!commit_ready_adl(&mut recovered, case, stale).await.unwrap());
        assert!(commit_ready_adl(&mut recovered, case, EPOCHS).await.unwrap(),
            "completed cases still record a successful decision");
        let replayed_at: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            "SELECT committed_at FROM adl_cases WHERE bankrupt_user_id=$1",
        ).bind(bankrupt).fetch_one(&pool).await.unwrap();
        assert_eq!(replayed_at, committed_at);
        assert_eq!(balances(&pool, bankrupt).await, (0, 0, 0));
        assert_eq!(balances(&pool, winner).await, (110, 100 + 10 * winning_lots, 10 * (winning_lots - 1)));
        let position: Option<(i64, i64, i64)> = sqlx::query_as(
            "SELECT qty_lots,cost_atoms,used_margin_atoms FROM positions WHERE user_id=$1",
        ).bind(winner).fetch_optional(&pool).await.unwrap();
        assert_eq!(position, (winning_lots == 2).then_some((1, 100, 10)));
        let status: String = sqlx::query_scalar("SELECT status FROM adl_cases WHERE bankrupt_user_id=$1")
            .bind(bankrupt).fetch_one(&pool).await.unwrap();
        assert_eq!(status, "completed");
    }
    let fund: i64 = sqlx::query_scalar("SELECT balance_atoms FROM insurance_fund WHERE id=1")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(fund, -10);

    seed(&pool, 1005, 1006, 1).await;
    let mut locked = pool.begin().await.unwrap();
    locked.execute(
        "UPDATE adl_cases SET bankrupt_commit_safe=TRUE,counterparty_commit_safe=TRUE,
         bankrupt_prepared_until=clock_timestamp()+interval '200 milliseconds' WHERE bankrupt_user_id=1005",
    ).await.unwrap();
    let mut publisher = pool.acquire().await.unwrap();
    let commit_after_fence = commit_ready_adl(&mut publisher, key(1005), EPOCHS);
    let let_lease_expire = async move {
        locked.execute("SELECT pg_sleep(0.3)").await.unwrap();
        locked.commit().await.unwrap();
    };
    let (committed, ()) = futures::join!(commit_after_fence, let_lease_expire);
    assert!(!committed.unwrap(), "eligibility is tested after acquiring the row lock");
}
