//! Persist ADL proposals on a dedicated worker before OMS prepares their legs.
use arc_swap::ArcSwapOption;
use liquidator::adl::Pair;
use sqlx::{Connection, PgConnection, QueryBuilder};
use std::{
    sync::{Arc, atomic::{AtomicBool, Ordering}},
    thread::{self, Thread},
    time::{Duration, Instant},
};

const CASES_PER_INSERT: usize = 65_535 / 17;
const EXPIRY_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Default)]
struct Mailbox {
    latest: ArcSwapOption<Vec<Pair>>,
    closed: AtomicBool,
}

impl Mailbox {
    fn publish(&self, pairs: Vec<Pair>) {
        self.latest.store(Some(Arc::new(pairs)));
    }

    fn take(&self) -> Option<Arc<Vec<Pair>>> {
        self.latest.swap(None)
    }
}

pub struct Recorder {
    mailbox: Arc<Mailbox>,
    worker: Thread,
}

impl Recorder {
    /// The latest complete scan supersedes scans the writer hasn't started.
    pub fn publish(&self, pairs: Vec<Pair>) {
        self.mailbox.publish(pairs);
        self.worker.unpark();
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.mailbox.closed.store(true, Ordering::Release);
        self.worker.unpark();
    }
}

pub fn start(decision_epoch: u64) -> anyhow::Result<Recorder> {
    let url = lightning_infra::db::database_url_from_env()
        .ok_or_else(|| anyhow::anyhow!("DATABASE_URL is required for ADL recording"))?;
    start_with_database(decision_epoch, url)
}

fn start_with_database(decision_epoch: u64, url: String) -> anyhow::Result<Recorder> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let mailbox = Arc::new(Mailbox::default());
    let pending = mailbox.clone();
    let worker = thread::Builder::new().name("liquidator-adl-db".into()).spawn(move || {
        let epoch = decision_epoch.to_string();
        let mut connection = None;
        let mut reported = false;
        let mut expiry_warned = false;
        let automatic = std::env::var_os("INSURANCE_FUND_CONFIG").is_some();
        let mut next_commit = Instant::now();
        let mut next_expiry = Instant::now();
        while !pending.closed.load(Ordering::Acquire) {
            let now = Instant::now();
            if automatic && now >= next_commit {
                next_commit = now + Duration::from_millis(100);
                if let Err(error) = runtime.block_on(async {
                    settle_ready(connect(&mut connection, &url).await?, decision_epoch).await
                }) {
                    connection = None;
                    tracing::error!(%error, "ADL settlement retry pending");
                }
            }
            if now >= next_expiry {
                next_expiry = now + EXPIRY_INTERVAL;
                let result = runtime.block_on(async {
                    expire_unprepared(connect(&mut connection, &url).await?, &epoch).await
                });
                match result {
                    Ok(expired) => {
                        expiry_warned = false;
                        if expired > 0 {
                            tracing::info!(expired, "Liquidator expired unprepared ADL cases");
                        }
                    }
                    Err(error) if retryable(&error) => {
                        connection = None;
                        if !expiry_warned {
                            expiry_warned = true;
                            tracing::warn!(%error, "Liquidator ADL expiry could not reach the ledger");
                        }
                    }
                    Err(error) => recorder_failed(&error),
                }
            }
            let Some(pairs) = pending.take() else {
                thread::park_timeout((if automatic { next_commit.min(next_expiry) } else { next_expiry }).saturating_duration_since(Instant::now()));
                continue;
            };
            if pairs.is_empty() { continue; }
            let result = runtime.block_on(record_batch(&pairs, async |chunk: &[Pair]| {
                let result = insert(connect(&mut connection, &url).await?, chunk, &epoch).await;
                if result.is_err() { connection = None; }
                result
            }));
            match result {
                Ok(inserted) if !reported => {
                    reported = true;
                    tracing::info!(attempted = pairs.len(), inserted, "Liquidator ADL batch confirmed");
                }
                Ok(_) => {}
                Err(error) => recorder_failed(&error),
            }
        }
    })?;
    Ok(Recorder { mailbox, worker: worker.thread().clone() })
}

async fn connect<'a>(connection: &'a mut Option<PgConnection>, url: &str) -> sqlx::Result<&'a mut PgConnection> {
    if connection.is_none() {
        *connection = Some(PgConnection::connect(url).await?);
    }
    Ok(connection.as_mut().unwrap())
}

fn recorder_failed(error: &anyhow::Error) -> ! {
    tracing::error!(%error, "Liquidator ADL recorder stopped");
    std::process::exit(1);
}

async fn settle_ready(conn: &mut PgConnection, decision: u64) -> anyhow::Result<()> {
    use lightning_storage::pg::adl::{AdlCaseKey, AdlCommitEpochs, settle_prepared_adl};
    let ready: Vec<(String,i64,String,String,String)> = sqlx::query_as(
        "SELECT symbol,bankrupt_user_id,bankrupt_epoch::text,counterparty_epoch::text,ioc_order_id::text
         FROM adl_cases_readable WHERE status='pending' AND decision_epoch=$1::text::numeric
         AND bankrupt_commit_safe AND counterparty_commit_safe
         AND settlement_plan->'bankrupt'->>'insurance_delta_atoms'='0' ORDER BY created_at")
        .bind(decision.to_string()).fetch_all(&mut *conn).await?;
    for (symbol, bankrupt_user_id, left, right, ioc) in ready {
        let epochs = AdlCommitEpochs { bankrupt: left.parse()?, counterparty: right.parse()?, decision };
        let key = AdlCaseKey { symbol: &symbol, bankrupt_user_id, bankrupt_epoch: epochs.bankrupt,
            ioc_order_id: ioc.parse()? };
        if let Err(error) = settle_prepared_adl(conn, key, epochs).await {
            if retryable(&error) { return Err(error); }
            tracing::error!(%error, bankrupt_user_id, %ioc, "ADL case requires reconciliation");
        }
    }
    Ok(())
}

async fn expire_unprepared(connection: &mut PgConnection, decision_epoch: &str) -> anyhow::Result<u64> {
    Ok(sqlx::query(
        "UPDATE adl_cases SET status='aborted'
         WHERE status='pending' AND decision_epoch <= $1::text::numeric
           AND created_at <= statement_timestamp() - interval '30 seconds'
           AND bankrupt_prepared_until IS NULL AND counterparty_prepared_until IS NULL",
    ).bind(decision_epoch).execute(connection).await?.rows_affected())
}

async fn record_batch(
    pairs: &[Pair], mut write: impl AsyncFnMut(&[Pair]) -> anyhow::Result<u64>,
) -> anyhow::Result<u64> {
    let mut inserted = 0;
    for chunk in pairs.chunks(CASES_PER_INSERT) {
        let mut warned = false;
        loop {
            match write(chunk).await {
                Ok(rows) => { inserted += rows; break; }
                Err(error) if retryable(&error) => {
                    if !warned {
                        warned = true;
                        tracing::warn!(attempted = chunk.len(), %error, "Liquidator ADL write unconfirmed");
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(error) => return Err(error),
            }
        }
    }
    Ok(inserted)
}

fn retryable(error: &anyhow::Error) -> bool {
    match error.downcast_ref::<sqlx::Error>() {
        Some(sqlx::Error::Io(_) | sqlx::Error::Protocol(_)) => true,
        Some(sqlx::Error::Database(error)) => error.code().is_some_and(|code|
            code.starts_with("08") || code.starts_with("40")
                || matches!(code.as_ref(), "53300" | "55P03" | "57P01" | "57P02" | "57P03")),
        _ => false,
    }
}

async fn insert(connection: &mut PgConnection, pairs: &[Pair], decision_epoch: &str) -> anyhow::Result<u64> {
    let rows = pairs.iter().map(|pair| -> anyhow::Result<_> {
        let symbol = lightning_transport::unpack_str16(&pair.symbol)
            .ok_or_else(|| anyhow::anyhow!("invalid ADL symbol"))?;
        Ok((symbol, i16::try_from(pair.bankrupt.owner)?, i16::try_from(pair.counterparty.owner)?, pair))
    }).collect::<anyhow::Result<Vec<_>>>()?;
    let mut query = QueryBuilder::new(
        "INSERT INTO adl_cases (instrument_id, ioc_order_id, bankrupt_user_id, bankrupt_owner,
           bankrupt_epoch, bankrupt_version, counterparty_user_id, counterparty_owner,
           counterparty_epoch, counterparty_version, decision_epoch, qty_lots, bankrupt_side,
           settlement_price_ticks, settlement_plan, bankrupt_mode, counterparty_mode) ",
    );
    query.push_values(rows, |mut row, (symbol, bankrupt_owner, counterparty_owner, pair)| {
        row.push("instrument_id_of(").push_bind_unseparated(symbol).push_unseparated(")")
            .push_bind(pair.ioc_order_id.to_string()).push_unseparated("::text::numeric")
            .push_bind(pair.bankrupt.user_id)
            .push_bind(bankrupt_owner)
            .push_bind(pair.bankrupt_epoch.to_string()).push_unseparated("::text::numeric")
            .push_bind(pair.bankrupt.version.to_string()).push_unseparated("::text::numeric")
            .push_bind(pair.counterparty.user_id)
            .push_bind(counterparty_owner)
            .push_bind(pair.counterparty_epoch.to_string()).push_unseparated("::text::numeric")
            .push_bind(pair.counterparty.version.to_string()).push_unseparated("::text::numeric")
            .push_bind(decision_epoch).push_unseparated("::text::numeric")
            .push_bind(pair.counterparty.qty_lots)
            .push_bind(i16::from(pair.bankrupt_side.to_u8()))
            .push_bind(pair.settlement.map(|plan| plan.price_ticks))
            .push_bind(pair.settlement.map(sqlx::types::Json))
            .push_bind(pair.bankrupt.mode as i16)
            .push_bind(pair.counterparty.mode as i16);
    });
    query.push(" ON CONFLICT DO NOTHING");
    Ok(query.build().persistent(false).execute(connection).await?.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_domain::risk::PositionSide;
    use liquidator::adl::Leg;

    fn pair(user_id: i64) -> Pair {
        Pair {
            ioc_order_id: user_id as u64, symbol: lightning_transport::wire::persist_event::pack_str("BTC_USDT"),
            bankrupt_side: PositionSide::Long,
            bankrupt: Leg { mode: lightning_model::MarginKind::Cross, owner: 0, user_id, version: 1, qty_lots: 1 },
            counterparty: Leg { mode: lightning_model::MarginKind::Cross, owner: 1, user_id: 20_001, version: 3, qty_lots: 1 },
            bankrupt_epoch: 1, counterparty_epoch: 2, settlement: None,
        }
    }

    #[test]
    fn complete_sweep_hands_off_every_eligible_case() {
        let mailbox = Mailbox::default();
        mailbox.publish((1..=96).map(pair).collect());
        let in_flight = mailbox.take().unwrap();
        assert_eq!(in_flight.len(), 96);
        mailbox.publish(vec![pair(97)]);
        mailbox.publish(Vec::new());
        assert!(mailbox.take().unwrap().is_empty());
        assert_eq!(in_flight.last().unwrap().bankrupt.user_id, 96);
        assert!(mailbox.take().is_none());
    }

    #[tokio::test]
    #[ignore = "requires a disposable PostgreSQL database"]
    async fn idle_recorder_expires_orphans_and_allows_a_new_ioc() {
        let url = std::env::var("ADL_BATCH_TEST_DATABASE_URL").unwrap();
        let pool = sqlx::PgPool::connect(&url).await.unwrap();
        lightning_infra::db::run_migrations(&pool).await.unwrap();
        let mut conn = pool.acquire().await.unwrap();
        let epoch = "927083";
        let newer_epoch = "927084";
        assert_eq!(insert(&mut conn, &(11..=14).map(pair).collect::<Vec<_>>(), epoch).await.unwrap(), 4);
        assert_eq!(insert(&mut conn, &[pair(15)], newer_epoch).await.unwrap(), 1);
        sqlx::query(
            "UPDATE adl_cases SET created_at=created_at - interval '31 seconds'
             WHERE (decision_epoch=$1::text::numeric AND bankrupt_user_id IN (11, 13, 14))
                OR (decision_epoch=$2::text::numeric AND bankrupt_user_id=15)",
        ).bind(epoch).bind(newer_epoch).execute(&mut *conn).await.unwrap();
        sqlx::query("UPDATE adl_cases SET bankrupt_prepared_until=clock_timestamp() + interval '1 minute'
                     WHERE bankrupt_user_id=13 AND decision_epoch=$1::text::numeric")
            .bind(epoch).execute(&mut *conn).await.unwrap();
        sqlx::query("UPDATE adl_cases SET status='completed'
                     WHERE bankrupt_user_id=14 AND decision_epoch=$1::text::numeric")
            .bind(epoch).execute(&mut *conn).await.unwrap();
        let recorder = start_with_database(epoch.parse().unwrap(), url).unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let status: String = sqlx::query_scalar(
                    "SELECT status FROM adl_cases WHERE bankrupt_user_id=11 AND decision_epoch=$1::text::numeric",
                ).bind(epoch).fetch_one(&mut *conn).await.unwrap();
                if status == "aborted" { break; }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.expect("unprepared case must expire without another proposal");
        let kept: Vec<String> = sqlx::query_scalar(
            "SELECT status FROM adl_cases
             WHERE (decision_epoch=$1::text::numeric AND bankrupt_user_id BETWEEN 12 AND 14)
                OR (decision_epoch=$2::text::numeric AND bankrupt_user_id=15)
             ORDER BY bankrupt_user_id",
        ).bind(epoch).bind(newer_epoch).fetch_all(&mut *conn).await.unwrap();
        assert_eq!(kept, ["pending", "pending", "completed", "pending"]);
        assert_eq!(insert(&mut conn, &[pair(11)], epoch).await.unwrap(), 0);
        assert_eq!(insert(&mut conn, &[Pair { ioc_order_id: 21, ..pair(11) }], epoch).await.unwrap(), 1);
        drop(recorder);
        sqlx::query("DELETE FROM adl_cases WHERE decision_epoch IN ($1::text::numeric, $2::text::numeric)")
            .bind(epoch).bind(newer_epoch).execute(&mut *conn).await.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires a disposable PostgreSQL database"]
    async fn exhausting_connection_slots_does_not_abandon_the_batch() {
        use sqlx::postgres::PgConnectOptions;

        let url = std::env::var("ADL_BATCH_TEST_DATABASE_URL").unwrap();
        let mut admin = PgConnection::connect(&url).await.unwrap();
        sqlx::query("CREATE ROLE adl_batch_writer LOGIN CONNECTION LIMIT 1 PASSWORD 'batch-test-only'")
            .execute(&mut admin).await.unwrap();
        let opts = url.parse::<PgConnectOptions>().unwrap().username("adl_batch_writer").password("batch-test-only");
        let mut first = Some(PgConnection::connect_with(&opts).await.unwrap());
        let code = PgConnection::connect_with(&opts).await.err().unwrap();
        let sqlx::Error::Database(database) = &code else { panic!("expected PostgreSQL SQLSTATE, got {code}") };
        assert_eq!(database.code().as_deref(), Some("53300"));

        let cases = [pair(1)];
        let mut attempted = Vec::new();
        assert_eq!(record_batch(&cases, async |chunk: &[Pair]| {
            attempted.push(chunk[0].ioc_order_id);
            let result = PgConnection::connect_with(&opts).await;
            if let Some(occupied) = first.take() { occupied.close().await?; }
            let spare = result?;
            spare.close().await?;
            Ok(1)
        }).await.unwrap(), 1);
        assert!(attempted.len() >= 2 && attempted.iter().all(|&ioc| ioc == 1));
        sqlx::query("DROP ROLE adl_batch_writer").execute(&mut admin).await.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires a disposable PostgreSQL database"]
    async fn sql_batches_confirm_the_original_cases_before_starting_a_new_scan() {
        use lightning_domain::risk::calc::{AdlCloseAmounts, SettlementPlan};
        use sqlx::{PgPool, types::Json};

        let url = std::env::var("ADL_BATCH_TEST_DATABASE_URL").unwrap();
        let pool = PgPool::connect(&url).await.unwrap();
        lightning_infra::db::run_migrations(&pool).await.unwrap();
        let epoch = "927081";
        let first_count = CASES_PER_INSERT as i64 + 1;
        let losing = AdlCloseAmounts { cost_reduction_atoms: 110, margin_release_atoms: 11,
            realized_pnl_atoms: -20, cash_delta_atoms: -15, insurance_delta_atoms: -5 };
        let winning = AdlCloseAmounts { cost_reduction_atoms: 70, margin_release_atoms: 9,
            realized_pnl_atoms: 20, cash_delta_atoms: 20, insurance_delta_atoms: 0 };
        let plan = SettlementPlan { price_ticks: 90, bankrupt: losing, counterparty: winning };
        let revised = SettlementPlan { price_ticks: 95, ..plan };
        let mailbox = Mailbox::default();
        mailbox.publish((1..=first_count).map(|user| Pair { settlement: Some(plan), ..pair(user) }).collect());
        let original = mailbox.take().unwrap();
        let mut connection = Some(PgConnection::connect(&url).await.unwrap());
        let mut attempted = Vec::new();
        let confirmed = record_batch(&original, async |chunk: &[Pair]| {
            attempted.push((chunk[0].ioc_order_id, chunk.len()));
            if connection.is_none() { connection = Some(PgConnection::connect(&url).await?); }
            let rows = insert(connection.as_mut().unwrap(), chunk, epoch).await?;
            if attempted.len() == 1 {
                assert_eq!(rows as usize, CASES_PER_INSERT);
                mailbox.publish(vec![
                    Pair { settlement: Some(revised), ..pair(1) },
                    Pair { ioc_order_id: 10_001, settlement: Some(revised), ..pair(1) },
                    Pair { settlement: Some(revised), ..pair(first_count + 1) },
                ]);
                // The real INSERT already committed. Simulate the caller losing its response.
                connection.take().unwrap().close().await?;
                return Err(sqlx::Error::Io(std::io::ErrorKind::UnexpectedEof.into()).into());
            }
            Ok(rows)
        }).await.unwrap();
        assert_eq!(attempted, [(1, CASES_PER_INSERT), (1, CASES_PER_INSERT), (first_count as u64, 1)]);
        assert_eq!(confirmed, 1);

        let latest = mailbox.take().unwrap();
        let newer = record_batch(&latest, async |chunk: &[Pair]|
            insert(connection.as_mut().unwrap(), chunk, epoch).await).await.unwrap();
        assert_eq!(newer, 1, "neither a replay nor a later IOC may overwrite an open case");
        let stored: (i64, i64, i64) = sqlx::query_as(
            "SELECT count(*), count(*) FILTER (WHERE settlement_plan=$2),
                    count(*) FILTER (WHERE bankrupt_user_id=$3 AND settlement_plan=$4)
             FROM adl_cases WHERE decision_epoch=$1::text::numeric",
        ).bind(epoch).bind(Json(plan)).bind(first_count + 1).bind(Json(revised)).fetch_one(&pool).await.unwrap();
        assert_eq!(stored, (first_count + 1, first_count, 1));
        sqlx::query("DELETE FROM adl_cases WHERE decision_epoch=$1::text::numeric")
            .bind(epoch).execute(&pool).await.unwrap();
    }
}
