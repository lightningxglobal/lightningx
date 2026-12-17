use lightning_domain::risk::{PositionSide, RiskStatus};
use lightning_storage::pg::adl::{
    AdlBookBefore, AdlCaseKey, AdlCommitEpochs, AdlLeg, AdlLegPosting, AdlPostResult,
    apply_adl_leg, commit_ready_adl, pending_adl_legs, settle_prepared_adl,
};
use lightning_storage::pg::pg_store::PgWriteLanes;
use lightning_transport::wire::persist_event::{
    AdlPreparePayload, FundingSettledPayload, PersistFrame, PositionDeletePayload,
    RiskAccountSetPayload, pack_str,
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
        "INSERT INTO positions (user_id,instrument_id,side,qty_lots,entry_price_ticks,leverage,used_margin_atoms,cost_atoms)
         VALUES ($1,instrument_id_of('BTC_USDT'),'long',1,100,10,10,100), ($2,instrument_id_of('BTC_USDT'),'short',$3,100,10,10*$3,100*$3)",
    ).bind(bankrupt).bind(winner).bind(winning_lots).execute(pool).await.unwrap();
    sqlx::query(
        r#"INSERT INTO adl_cases (bankrupt_mode,counterparty_mode,
            instrument_id,ioc_order_id,bankrupt_user_id,bankrupt_owner,bankrupt_epoch,bankrupt_side,bankrupt_version,
            counterparty_user_id,counterparty_owner,counterparty_epoch,counterparty_version,decision_epoch,
            qty_lots,settlement_price_ticks,settlement_plan,bankrupt_prepared_until,counterparty_prepared_until
         ) VALUES (1,1,instrument_id_of('BTC_USDT'),11,$1,1,7,0,4,$2,0,9,5,12,1,90,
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
        before: AdlBookBefore { margin_mode: 1, version: 3, cash_atoms: 5, equity_atoms: -5, used_margin_atoms: 10,
            side: PositionSide::Long, qty_lots: 1, cost_atoms: 100, position_margin_atoms: 10 },
        version: 5, equity_atoms: 0, status: RiskStatus::Normal,
    }
}

fn winning_posting(user_id: i64, lots: i64) -> AdlLegPosting {
    AdlLegPosting {
        owner: 0, user_id, leg: AdlLeg::Counterparty,
        before: AdlBookBefore { margin_mode: 1, version: 5, cash_atoms: 100, equity_atoms: 100 + 10 * lots,
            used_margin_atoms: 10 * lots, side: PositionSide::Short,
            qty_lots: lots, cost_atoms: 100 * lots, position_margin_atoms: 10 * lots },
        version: 6, equity_atoms: 100 + 10 * lots, status: RiskStatus::Normal,
    }
}

fn prepare_payload(bankrupt: i64, winner: i64, is_bankrupt: bool) -> AdlPreparePayload {
    AdlPreparePayload {
        symbol: pack_str("BTC_USDT"),
        user_id: if is_bankrupt { bankrupt } else { winner },
        bankrupt_user_id: bankrupt,
        ioc_order_id: 11,
        bankrupt_epoch: EPOCHS.bankrupt,
        owner_epoch: if is_bankrupt { EPOCHS.bankrupt } else { EPOCHS.counterparty },
        decision_epoch: EPOCHS.decision,
        account_version: if is_bankrupt { 4 } else { 5 },
        price_ticks: 90,
        qty_lots: 1,
        cash_atoms: if is_bankrupt { 5 } else { 100 },
        used_margin_atoms: 10,
        position_lots: 1,
        cost_atoms: 100,
        position_margin_atoms: 10,
        owner: u16::from(is_bankrupt),
        position_side: if is_bankrupt { 0 } else { 1 },
        bankrupt: u8::from(is_bankrupt),
        margin_mode: 1, _pad: [0; 3],
    }
}

fn sequenced(mut frame: PersistFrame, seq: u64) -> PersistFrame {
    frame.publisher_id = 93;
    frame.seq = seq;
    frame
}

fn account_frame(user_id: i64, cash_atoms: i64, version: u64, seq: u64) -> PersistFrame {
    sequenced(PersistFrame::risk_account_set(RiskAccountSetPayload {
        user_id, equity_atoms: cash_atoms - 10, used_margin_atoms: 10, order_margin_atoms: 0,
        status: RiskStatus::Bankruptcy.to_u8(), _pad: 0, trading_account_no: 0, _pad2: [0; 4],
        cash_atoms, version,
    }), seq)
}

async fn prepared_flags(pool: &PgPool, bankrupt: i64) -> (bool, bool) {
    sqlx::query_as("SELECT bankrupt_commit_safe,counterparty_commit_safe FROM adl_cases WHERE bankrupt_user_id=$1")
        .bind(bankrupt).fetch_one(pool).await.unwrap()
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL database migrated through 053"]
async fn writer_prepares_both_legs_in_order_and_preserves_the_first_book() {
    let url = std::env::var("ADL_STORAGE_TEST_DATABASE_URL").expect("disposable database URL");
    let pool = PgPool::connect(&url).await.unwrap();
    // Both owners' accounts map to the same writer lane.
    seed(&pool, 2001, 2004, 1).await;
    sqlx::query("UPDATE adl_cases SET bankrupt_version=5 WHERE bankrupt_user_id=2001")
        .execute(&pool).await.unwrap();
    let mut writer = PgWriteLanes::load(&pool, 3).await.unwrap();
    let seller = AdlPreparePayload { account_version: 5, ..prepare_payload(2001, 2004, true) };
    let buyer = prepare_payload(2001, 2004, false);
    let before = account_frame(2001, 4, 4, 1);
    let retry = sequenced(PersistFrame::adl_prepare(seller), 2);
    assert!(writer.push(&before));
    assert!(writer.requires_flush_before(&retry));
    writer.flush(&pool).await.unwrap();
    assert!(writer.push(&retry));
    writer.flush(&pool).await.unwrap();
    assert_eq!(prepared_flags(&pool, 2001).await, (false, false));

    // The preceding transaction reached the in-memory ledger first. It
    // reaches PG later, so the OMS sends the same preparation again.
    let late = account_frame(2001, 5, 5, 3);
    assert!(writer.push(&late));
    let retry = sequenced(retry, 4);
    assert!(writer.requires_flush_before(&retry));
    writer.flush(&pool).await.unwrap();
    assert!(writer.push(&retry));
    assert!(writer.push(&sequenced(retry, 5)));
    assert!(writer.push(&sequenced(PersistFrame::adl_prepare(buyer), 6)));

    // A failed checkpoint write rolls back the preparations too.
    pool.execute("ALTER TABLE persist_checkpoints ADD CONSTRAINT adl_prepare_fail_checkpoint
        CHECK ((publisher_id & 65535) <> 93 OR last_seq <= 3)").await.unwrap();
    assert!(writer.flush(&pool).await.is_err());
    assert_eq!(prepared_flags(&pool, 2001).await, (false, false));
    pool.execute("ALTER TABLE persist_checkpoints DROP CONSTRAINT adl_prepare_fail_checkpoint").await.unwrap();
    let after = account_frame(2001, 7, 6, 8);
    assert!(writer.requires_flush_before(&after));
    writer.flush(&pool).await.unwrap();
    assert_eq!(prepared_flags(&pool, 2001).await, (true, true));
    assert_eq!(balances(&pool, 2001).await, (5, -5, 10));
    assert_eq!(balances(&pool, 2004).await, (100, 110, 10));
    pool.execute("UPDATE risk_accounts SET equity_atoms=-6 WHERE user_id=2001").await.unwrap();
    assert!(writer.push(&sequenced(retry, 7)));
    writer.flush(&pool).await.unwrap();
    assert!(writer.push(&after));
    writer.flush(&pool).await.unwrap();
    let stored: (i64, i64) = sqlx::query_as(
        "SELECT (bankrupt_prepared_book->>'cash_atoms')::bigint,
                (bankrupt_prepared_book->>'equity_atoms')::bigint
         FROM adl_cases WHERE bankrupt_user_id=2001",
    ).fetch_one(&pool).await.unwrap();
    assert_eq!(stored, (5, -5));
    let settled: i64 = sqlx::query_scalar("SELECT count(*) FROM adl_cases WHERE status<>'pending' AND bankrupt_user_id=2001")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(settled, 0);

    seed(&pool, 2011, 2014, 1).await;
    // Funding changes cash without advancing the version in the ledger.
    pool.execute("UPDATE risk_accounts SET version=4 WHERE user_id=2011").await.unwrap();
    pool.execute("UPDATE risk_accounts SET cash_atoms=cash_atoms-1, equity_atoms=equity_atoms-1 WHERE user_id=2011")
        .await.unwrap();
    assert!(writer.push(&sequenced(PersistFrame::adl_prepare(prepare_payload(2011, 2014, true)), 10)));
    assert!(writer.push(&sequenced(PersistFrame::adl_prepare(AdlPreparePayload {
        owner_epoch: EPOCHS.counterparty - 1, ..prepare_payload(2011, 2014, false)
    }), 11)));
    writer.flush(&pool).await.unwrap();
    assert_eq!(prepared_flags(&pool, 2011).await, (false, false));
    assert!(writer.push(&sequenced(PersistFrame::adl_prepare(prepare_payload(2011, 2014, false)), 12)));
    writer.flush(&pool).await.unwrap();
    assert_eq!(prepared_flags(&pool, 2011).await, (false, true));

    seed(&pool, 2021, 2024, 1).await;
    let mut locked = pool.begin().await.unwrap();
    locked.execute("UPDATE adl_cases SET bankrupt_prepared_until=clock_timestamp()+interval '150 milliseconds'
        WHERE bankrupt_user_id=2021").await.unwrap();
    assert!(writer.push(&sequenced(PersistFrame::adl_prepare(prepare_payload(2021, 2024, true)), 13)));
    let (result, ()) = futures::join!(writer.flush(&pool), async move {
        locked.execute("SELECT pg_sleep(0.2)").await.unwrap();
        locked.commit().await.unwrap();
    });
    result.unwrap();
    assert_eq!(prepared_flags(&pool, 2021).await, (false, false));

    seed(&pool, 3001, 3004, 1).await;
    pool.execute("UPDATE positions SET instrument_id=instrument_id_of('ETH_USDT') WHERE user_id IN (3001,3004)").await.unwrap();
    pool.execute("UPDATE adl_cases SET instrument_id=instrument_id_of('ETH_USDT') WHERE bankrupt_user_id=3001").await.unwrap();
    lightning_transport::wire::instruments::install_rows(
        sqlx::query_as::<_, (i32, String)>("SELECT instrument_id, symbol FROM symbols")
            .fetch_all(&pool).await.unwrap(),
    ).unwrap();
    let eth = pack_str("ETH_USDT");
    let funding = sequenced(PersistFrame::funding_settled(FundingSettledPayload {
        instrument_id: lightning_transport::wire::instruments::id_of(&eth), rate_e9: 10_000_000, mark_price_ticks: 100, notional_scale: 1_000_000,
        settled_at_ms: 1_800_001_000_000, next_settlement_at_ms: 1_800_001_001_000,
    }), 14);
    let close = sequenced(PersistFrame::position_delete(PositionDeletePayload {
        margin_mode: 1,
        user_id: 3001, instrument_id: lightning_transport::wire::instruments::id_of(&eth), trading_account_no: 0,
    }), 15);
    assert!(writer.push(&funding));
    pool.execute("ALTER TABLE persist_checkpoints ADD CONSTRAINT adl_prepare_fail_checkpoint
        CHECK ((publisher_id & 65535) <> 93 OR last_seq < 14)").await.unwrap();
    assert!(writer.flush(&pool).await.is_err());
    assert!(writer.requires_flush_before(&close));
    assert_eq!(balances(&pool, 3001).await, (5, -5, 10));
    assert_eq!(balances(&pool, 3004).await, (100, 110, 10));
    pool.execute("ALTER TABLE persist_checkpoints DROP CONSTRAINT adl_prepare_fail_checkpoint").await.unwrap();
    writer.flush(&pool).await.unwrap();
    assert!(writer.push(&close));
    let after_funding = sequenced(PersistFrame::adl_prepare(AdlPreparePayload {
        symbol: eth, cash_atoms: 101, ..prepare_payload(3001, 3004, false)
    }), 16);
    assert!(writer.requires_flush_before(&after_funding));
    writer.flush(&pool).await.unwrap();
    assert!(writer.push(&after_funding));
    writer.flush(&pool).await.unwrap();
    assert_eq!(prepared_flags(&pool, 3001).await, (false, true));
    assert_eq!(balances(&pool, 3001).await, (4, -6, 10));
    assert_eq!(balances(&pool, 3004).await, (101, 111, 10));
    let funding_rows: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT long_paid_atoms,short_received_atoms FROM funding_history_readable WHERE symbol='ETH_USDT'",
    ).fetch_all(&pool).await.unwrap();
    assert_eq!(funding_rows, [(1, 1)]);
}

async fn balances(pool: &PgPool, user_id: i64) -> (i64, i64, i64) {
    sqlx::query_as("SELECT cash_atoms,equity_atoms,used_margin_atoms FROM risk_accounts WHERE user_id=$1")
        .bind(user_id).fetch_one(pool).await.unwrap()
}

async fn prepare_paired_case(pool: &PgPool, case: AdlCaseKey<'_>, winner: i64) {
    seed(pool, case.bankrupt_user_id, winner, 1).await;
    sqlx::query("INSERT INTO symbols (symbol, base_asset, quote_asset, active) VALUES ($1, 'X', 'USDT', FALSE) ON CONFLICT (symbol) DO NOTHING").bind(case.symbol).execute(pool).await.unwrap();
    lightning_transport::wire::instruments::install_rows(sqlx::query_as::<_, (i32, String)>("SELECT instrument_id, symbol FROM symbols").fetch_all(pool).await.unwrap()).unwrap();
    sqlx::query("UPDATE positions SET instrument_id=instrument_id_of($1) WHERE user_id IN ($2,$3)")
        .bind(case.symbol).bind(case.bankrupt_user_id).bind(winner).execute(pool).await.unwrap();
    sqlx::query(
        r#"UPDATE adl_cases SET instrument_id=instrument_id_of($1),
            bankrupt_projection='{"equity_atoms":0,"status":"normal"}',
            counterparty_projection='{"equity_atoms":110,"status":"normal"}'
           WHERE bankrupt_user_id=$2"#,
    ).bind(case.symbol).bind(case.bankrupt_user_id).execute(pool).await.unwrap();
    let mut writer = PgWriteLanes::load(pool, 3).await.unwrap();
    for bankrupt in [true, false] {
        assert!(writer.push(&PersistFrame::adl_prepare(AdlPreparePayload {
            symbol: pack_str(case.symbol), ..prepare_payload(case.bankrupt_user_id, winner, bankrupt)
        })));
    }
    writer.flush(pool).await.unwrap();
    assert_eq!(prepared_flags(pool, case.bankrupt_user_id).await, (true, true));
}

async fn insurance_balance(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT balance_atoms FROM insurance_fund WHERE id=1")
        .fetch_one(pool).await.unwrap()
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL database migrated through 054"]
async fn ready_case_posts_both_legs_and_fund_on_commit() {
    let url = std::env::var("ADL_STORAGE_TEST_DATABASE_URL").expect("disposable database URL");
    let pool = PgPool::connect(&url).await.unwrap();
    let case = key(5501);
    prepare_paired_case(&pool, case, 5504).await;
    let balance_before = insurance_balance(&pool).await;

    let mut connection = pool.acquire().await.unwrap();
    pool.execute("ALTER TABLE risk_accounts ADD CONSTRAINT adl_winner_post_fails
        CHECK (user_id<>5504 OR cash_atoms<=100)").await.unwrap();
    let failed = settle_prepared_adl(&mut connection, case, EPOCHS).await.unwrap_err();
    assert!(failed.to_string().contains("adl_winner_post_fails"), "{failed:#}");
    assert_eq!(balances(&pool, 5501).await, (5, -5, 10));
    assert_eq!(balances(&pool, 5504).await, (100, 110, 10));
    assert_eq!(insurance_balance(&pool).await, balance_before);
    let positions: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT user_id,qty_lots FROM positions WHERE user_id IN (5501,5504) ORDER BY user_id",
    ).fetch_all(&pool).await.unwrap();
    assert_eq!(positions, [(5501, 1), (5504, 1)]);
    let funding_unblocked: bool = sqlx::query_scalar(
        "SELECT pg_try_advisory_xact_lock(hashtextextended('lightning:funding-adl', 0))",
    ).fetch_one(&pool).await.unwrap();
    assert!(funding_unblocked, "a failed ADL retained the funding lock");
    let still_pending: bool = sqlx::query_scalar(
        "SELECT status='pending' AND ledger_receipt IS NULL AND bankrupt_applied_at IS NULL
           AND counterparty_applied_at IS NULL FROM adl_cases WHERE bankrupt_user_id=5501",
    ).fetch_one(&pool).await.unwrap();
    assert!(still_pending);
    pool.execute("ALTER TABLE risk_accounts DROP CONSTRAINT adl_winner_post_fails").await.unwrap();

    let receipt = settle_prepared_adl(&mut connection, case, EPOCHS).await.unwrap().unwrap();
    assert_eq!(balances(&pool, 5501).await, (0, 0, 0));
    assert_eq!(balances(&pool, 5504).await, (110, 110, 0));
    assert_eq!(insurance_balance(&pool).await, balance_before - 5);
    assert_eq!((receipt.bankrupt.user_id, receipt.bankrupt.version, receipt.bankrupt.position_lots), (5501, 5, 0));
    assert_eq!((receipt.counterparty.user_id, receipt.counterparty.version, receipt.counterparty.position_lots), (5504, 6, 0));
    pool.execute("UPDATE risk_accounts SET cash_atoms=200,version=7 WHERE user_id=5504").await.unwrap();
    assert_eq!(settle_prepared_adl(&mut connection, case, EPOCHS).await.unwrap(), Some(receipt));
    assert!(settle_prepared_adl(&mut connection, case, AdlCommitEpochs { decision: 11, ..EPOCHS })
        .await.unwrap().is_none());
    assert_eq!(balances(&pool, 5504).await, (200, 110, 0));
    assert_eq!(insurance_balance(&pool).await, balance_before - 5);
}

#[sqlx::test]
#[ignore = "requires a disposable migrated PostgreSQL database"]
async fn dual_margin_adl_posts_only_the_planned_legs() {
    let url = std::env::var("ADL_STORAGE_TEST_DATABASE_URL").unwrap();
    let pool = PgPool::connect(&url).await.unwrap();
    lightning_transport::wire::instruments::install_rows(sqlx::query_as(
        "SELECT instrument_id, symbol FROM symbols").fetch_all(&pool).await.unwrap()).unwrap();
    seed(&pool, 6101, 6104, 2).await;
    let fund_before = insurance_balance(&pool).await;
    pool.execute(r#"
        UPDATE adl_cases SET counterparty_mode=2,
            bankrupt_projection='{"equity_atoms":30,"status":"normal"}',
            counterparty_projection='{"equity_atoms":120,"status":"normal"}'
            WHERE bankrupt_user_id=6101;
        UPDATE positions SET margin_mode=2 WHERE user_id=6104;
        INSERT INTO positions (user_id,instrument_id,margin_mode,side,qty_lots,entry_price_ticks,leverage,used_margin_atoms,cost_atoms)
            SELECT user_id,instrument_id,3-margin_mode,side,3,100,10,30,300
            FROM positions WHERE user_id IN (6101,6104);
        UPDATE risk_accounts SET used_margin_atoms=used_margin_atoms+30 WHERE user_id IN (6101,6104);
        UPDATE risk_accounts SET cash_atoms=35,equity_atoms=25 WHERE user_id=6101;
    "#).await.unwrap();
    let mut writer = PgWriteLanes::load(&pool, 3).await.unwrap();
    let buyer = AdlPreparePayload { position_lots: 2, cost_atoms: 200, position_margin_atoms: 20,
        used_margin_atoms: 50, ..prepare_payload(6101, 6104, false) };
    assert!(writer.push(&PersistFrame::adl_prepare(buyer)));
    writer.flush(&pool).await.unwrap();
    assert_eq!(prepared_flags(&pool, 6101).await, (false, false));
    for leg in [AdlPreparePayload { cash_atoms: 35, used_margin_atoms: 40, ..prepare_payload(6101, 6104, true) },
                AdlPreparePayload { margin_mode: 2, ..buyer }] {
        assert!(writer.push(&PersistFrame::adl_prepare(leg)));
    }
    writer.flush(&pool).await.unwrap();
    assert_eq!(prepared_flags(&pool, 6101).await, (true, true));
    let mut conn = pool.acquire().await.unwrap();
    let receipt = settle_prepared_adl(&mut conn, key(6101), EPOCHS).await.unwrap().unwrap();
    assert_eq!((receipt.bankrupt.margin_mode, receipt.bankrupt.position_lots), (1, 0));
    assert_eq!((receipt.counterparty.margin_mode, receipt.counterparty.position_lots), (2, 1));
    assert_eq!(settle_prepared_adl(&mut conn, key(6101), EPOCHS).await.unwrap(), Some(receipt));
    let rows: Vec<(i64,i16,i64,i64,i64)> = sqlx::query_as(
        "SELECT user_id,margin_mode,qty_lots,cost_atoms,used_margin_atoms FROM positions
         WHERE user_id IN (6101,6104) ORDER BY user_id,margin_mode",
    ).fetch_all(&pool).await.unwrap();
    assert_eq!(rows, [(6101,2,3,300,30),(6104,1,3,300,30),(6104,2,1,100,10)]);
    assert_eq!(balances(&pool, 6101).await, (30,30,30));
    assert_eq!(balances(&pool, 6104).await, (110,120,40));
    assert_eq!(insurance_balance(&pool).await, fund_before - 5);
}

async fn wait_for_funding_adl_waiters(pool: &PgPool, want: i64) {
    let start = std::time::Instant::now();
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks WHERE locktype='advisory' AND NOT granted",
        ).fetch_one(pool).await.unwrap();
        if waiting == want {
            return;
        }
        assert!(start.elapsed().as_secs() < 2, "wanted {want} advisory lock waiters, found {waiting}");
        pool.execute("SELECT pg_sleep(0.005)").await.unwrap();
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL database migrated through 054"]
async fn funding_and_paired_adl_use_one_position_boundary() {
    let url = std::env::var("ADL_STORAGE_TEST_DATABASE_URL").expect("disposable database URL");
    let pool = PgPool::connect(&url).await.unwrap();
    for (funding_first, symbol, bankrupt, winner) in [
        (true, "ETH_LOCK", 5601, 5604), (false, "BTC_LOCK", 5701, 5704),
    ] {
        let case = AdlCaseKey { symbol, ..key(bankrupt) };
        prepare_paired_case(&pool, case, winner).await;
        let balance_before = insurance_balance(&pool).await;
        let mut writer = PgWriteLanes::load(&pool, 3).await.unwrap();
        assert!(writer.push(&PersistFrame::funding_settled(FundingSettledPayload {
            instrument_id: lightning_transport::wire::instruments::ensure(&pack_str(symbol)), rate_e9: 10_000_000, mark_price_ticks: 100, notional_scale: 1_000_000,
            settled_at_ms: 1_800_001_000_000, next_settlement_at_ms: 1_800_001_001_000,
        })));
        let mut adl = pool.acquire().await.unwrap();
        let mut blocker = pool.begin().await.unwrap();
        blocker.execute("SELECT pg_advisory_xact_lock(hashtextextended('lightning:funding-adl', 0))")
            .await.unwrap();

        let (funding, settlement, ()) = futures::join!(
            async {
                if !funding_first { wait_for_funding_adl_waiters(&pool, 1).await; }
                writer.flush(&pool).await
            },
            async {
                if funding_first { wait_for_funding_adl_waiters(&pool, 1).await; }
                settle_prepared_adl(&mut adl, case, EPOCHS).await
            },
            async {
                wait_for_funding_adl_waiters(&pool, 2).await;
                blocker.commit().await.unwrap();
            },
        );
        funding.unwrap();
        let amounts: (i64, i64) = sqlx::query_as(
            "SELECT long_paid_atoms,short_received_atoms FROM funding_history_readable WHERE symbol=$1",
        ).bind(symbol).fetch_one(&pool).await.unwrap();
        if funding_first {
            assert!(settlement.unwrap_err().to_string().contains("ADL account ledger baseline changed"));
            assert_eq!(amounts, (1, 1));
            assert_eq!(balances(&pool, bankrupt).await, (4, -6, 10));
            assert_eq!(balances(&pool, winner).await, (101, 111, 10));
            assert_eq!(insurance_balance(&pool).await, balance_before);
        } else {
            assert!(settlement.unwrap().is_some());
            assert_eq!(amounts, (0, 0));
            assert_eq!(balances(&pool, bankrupt).await, (0, 0, 0));
            assert_eq!(balances(&pool, winner).await, (110, 110, 0));
            assert_eq!(insurance_balance(&pool).await, balance_before - 5);
        }
    }
}

#[sqlx::test]
#[ignore = "requires a disposable PostgreSQL database migrated through 052"]
async fn committed_adl_posts_each_leg_once_and_recovers_an_unposted_leg() {
    let url = std::env::var("ADL_STORAGE_TEST_DATABASE_URL").expect("disposable database URL");
    let pool = PgPool::connect(&url).await.unwrap();
    for (bankrupt, winner, winning_lots) in [(1001, 1002, 2), (1003, 1004, 1)] {
        seed(&pool, bankrupt, winner, winning_lots).await;
        sqlx::query("UPDATE positions SET maintenance_atoms=999, bankruptcy_price_ticks=1,
                     remainder_order_id=11, remainder_qty_lots=1 WHERE user_id=$1")
            .bind(winner).execute(&pool).await.unwrap();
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
        let risk: Option<(i64, i64, i64, i64)> = sqlx::query_as(
            "SELECT maintenance_atoms,bankruptcy_price_ticks,remainder_order_id,remainder_qty_lots
             FROM positions WHERE user_id=$1",
        ).bind(winner).fetch_optional(&pool).await.unwrap();
        assert_eq!(risk, (winning_lots == 2).then_some((0, 110, 0, 0)));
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
