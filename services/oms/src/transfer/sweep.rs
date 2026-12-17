//! Finishes transfers left Pending.
//!
//! - At boot, [`hydrate_and_redeliver`] applies the Pending rows read in
//!   the same snapshot as the hydrated accounts: rows a dead process may
//!   or may not have applied.
//! - While running, [`run`] re-delivers rows Pending for more than
//!   [`PENDING_FOR_SECS`] every 30 s: a reply lost to a timeout, a full
//!   management queue, or a refusal whose refund failed. Dedup turns a
//!   repeat into the recorded outcome.

use std::time::Duration;

use crossbeam_queue::ArrayQueue;
use lightning_domain::risk::RiskEngine;
use lightning_model::TransferStatus;
use lightning_storage::pg::transfer_repository::{TransferRepository, TransferRow};
use lightning_transport::wire::persist_event::PersistFrame;
use sqlx::PgPool;

use super::{Executor, Outcome, TransferService};
use crate::risk::risk_persist::{
    HydrateStats, hydrate_with_pending_transfers, rebuild_order_margins,
};
use crate::runtime::{OrderRuntimeMeta, order_margin_by_user};

const PENDING_FOR_SECS: i64 = 5;
const EVERY: Duration = Duration::from_secs(30);

/// Boot: hydrates the risk engine (`shard` as for
/// `hydrate_from_pg_for_shard`) and restores the open orders into
/// `open_orders` from the same snapshot (see `preload_open_orders`), sets each account's order margin to what
/// its restored open orders hold (see `rebuild_order_margins`; a transfer
/// out checks transferable), and
/// applies every Pending transfer of the users `owner` owns, whatever its
/// age, by direct call under the user's state lock. Run before the process
/// serves anything.
///
/// Why this applies each transfer exactly once:
/// - The accounts and the Pending rows come from ONE `REPEATABLE READ`
///   snapshot. pg-writer commits a transfer's account snapshot and the
///   row's Pending → Done in one transaction, and later snapshots of that
///   account follow it on the same per-user lane. So a row Pending in the
///   snapshot is absent from the hydrated account, and a Done row is in it
///   and is not re-delivered.
/// - A late `TransferApplied` frame from the dead process, landing after
///   this pass, cannot apply the transfer a second time or contradict our
///   decision. pg-writer moves money AND writes a frame's account snapshot
///   only when that frame moves the row Pending → Done; a frame for a row
///   already Done or Rejected writes nothing at all.
///   - Boot applied it: whichever frame lands first (ours or the dead
///     one) moves the row and writes its post-transfer account; the other
///     writes nothing. Both describe the hydrated account plus this
///     transfer, at the same version, if the transfer was the dead
///     process's only change after the snapshot.
///   - Boot refused it (the decision can differ, e.g. marks differ at
///     boot) and `reject` moved the row to Rejected: the dead frame, with
///     its debited account, then writes nothing and PG keeps the account
///     memory has.
///   - Boot refused it but the dead frame landed first (after the
///     snapshot, before `reject`): the row is Done, the wallet is paid and
///     memory is not debited. `reject` changes nothing and the boot fails;
///     the next boot hydrates the debited account with the row Done.
///   (Other frames of the dead process still in flight are the general
///   stale-hydrate case, not specific to transfers.)
pub(crate) async fn hydrate_and_redeliver(
    engine: &RiskEngine,
    db: &PgPool,
    shard: Option<(u16, u16)>,
    owner: (u16, u16),
    transfers: &TransferService,
    queue: &ArrayQueue<PersistFrame>,
    open_orders: &crate::runtime::OrderIndex<OrderRuntimeMeta>,
    external_adl: bool,
) -> anyhow::Result<HydrateStats> {
    let (stats, pending) =
        hydrate_with_pending_transfers(engine, db, shard, owner, open_orders, external_adl).await?;
    rebuild_order_margins(engine, &order_margin_by_user(open_orders), owner, queue);
    redeliver(engine, db, transfers, queue, &pending).await?;
    Ok(stats)
}

/// The re-delivery step of [`hydrate_and_redeliver`], for `pending` rows
/// read in the hydrate snapshot.
async fn redeliver(
    engine: &RiskEngine,
    db: &PgPool,
    transfers: &TransferService,
    queue: &ArrayQueue<PersistFrame>,
    pending: &[TransferRow],
) -> anyhow::Result<()> {
    let repo = TransferRepository::new(db);
    let exec = Executor::Direct { engine, queue };
    for row in pending {
        // Invariant: no account serves while PostgreSQL has paid out a
        // transfer its memory refused. A refusal must be stored as Rejected
        // before the boot goes on; if the row is Done (the dead process's
        // frame landed after the snapshot) or the refusal cannot be stored,
        // fail the boot. The next boot's snapshot has the row settled.
        if let Err((status, error)) = transfers.execute(&repo, &exec, row).await {
            anyhow::bail!(
                "boot re-delivery of transfer {} failed ({status}): {error}",
                row.id
            );
        }
        if matches!(transfers.outcome(row.id), Some(Outcome::Rejected(_)))
            && repo.get(row.id).await?.map(|row| row.status)
                != Some(i16::from(TransferStatus::Rejected.code()))
        {
            anyhow::bail!(
                "transfer {} was refused at boot but PostgreSQL did not record it Rejected: \
                 pg-writer applied a frame of the previous process after the hydrate snapshot; \
                 restart once pg-writer has caught up",
                row.id
            );
        }
    }
    if !pending.is_empty() {
        tracing::info!(
            rows = pending.len(),
            "re-delivered Pending transfers from the hydrate snapshot"
        );
    }
    Ok(())
}

/// Every 30 s, re-delivers the Pending rows of `shard` older than the
/// threshold. Start after [`hydrate_and_redeliver`].
pub(crate) async fn run(
    transfers: &TransferService,
    db: &PgPool,
    exec: &Executor<'_>,
    (shard, shard_count): (u16, u16),
) {
    let repo = TransferRepository::new(db);
    loop {
        tokio::time::sleep(EVERY).await;
        match repo
            .pending_for_shard(u32::from(shard), u32::from(shard_count), PENDING_FOR_SECS)
            .await
        {
            Ok(rows) => {
                for row in &rows {
                    if let Err((status, error)) = transfers.execute(&repo, exec, row).await {
                        tracing::warn!(transfer_id = row.id, %status, %error, "transfer sweep: retry next pass");
                    }
                }
                if !rows.is_empty() {
                    tracing::info!(
                        rows = rows.len(),
                        "transfer sweep re-delivered Pending rows"
                    );
                }
            }
            Err(error) => tracing::warn!(%error, "transfer sweep: reading Pending rows failed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_storage::pg::pg_store::PgWriteBatch;
    use lightning_storage::pg::transfer_repository::Begin;

    /// A shard count no other test uses, so leftover rows of other tests
    /// stay out of this test's shard.
    const SHARDS: u16 = 65_521;

    async fn try_pg() -> Option<PgPool> {
        let url = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
        let pg = lightning_infra::db::create_pool_sized(&url, 4).await.ok()?;
        lightning_infra::db::run_migrations(&pg).await.ok()?;
        Some(pg)
    }

    /// A user with 1 000 in the wallet, a trading account of `cash` at
    /// `version`, and a 200 to_funding transfer in `status`.
    async fn setup(
        pg: &PgPool,
        tag: &str,
        cash: i64,
        version: i64,
        status: TransferStatus,
    ) -> (i64, i64) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let user: i64 = sqlx::query_scalar(
            "INSERT INTO users (email, password_hash) VALUES ($1, 'x') RETURNING id",
        )
        .bind(format!("oms_boot_{tag}_{nanos}@lightning.test"))
        .fetch_one(pg)
        .await
        .unwrap();
        sqlx::query("INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms) VALUES ($1, 'USDT', 1000, 0)")
            .bind(user)
            .execute(pg)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO risk_accounts (user_id, equity_atoms, used_margin_atoms, order_margin_atoms, status, cash_atoms, version)
             VALUES ($1, $2, 0, 0, 'normal', $2, $3)",
        )
        .bind(user)
        .bind(cash)
        .bind(version)
        .execute(pg)
        .await
        .unwrap();
        let Begin::Created(row) = TransferRepository::new(pg)
            .begin_to_funding(user, 200, "boot-1")
            .await
            .unwrap()
        else {
            panic!("expected a new transfer row");
        };
        sqlx::query("UPDATE transfers SET status = $2 WHERE id = $1")
            .bind(row.id)
            .bind(i16::from(status.code()))
            .execute(pg)
            .await
            .unwrap();
        (user, row.id)
    }

    async fn boot(
        pg: &PgPool,
        user: i64,
    ) -> (std::sync::Arc<RiskEngine>, ArrayQueue<PersistFrame>) {
        let engine = RiskEngine::new();
        let queue = ArrayQueue::new(16);
        let transfers =
            TransferService::new(crate::gateway_link::new_user_locks(), Default::default());
        let shard = Some(((user % i64::from(SHARDS)) as u16, SHARDS));
        hydrate_and_redeliver(
            &engine,
            pg,
            shard,
            shard.unwrap(),
            &transfers,
            &queue,
            &crate::runtime::OrderIndex::default(),
            false,
        )
        .await
        .unwrap();
        (engine, queue)
    }

    async fn flush(pg: &PgPool, mut frame: PersistFrame, seq: u64) {
        frame.publisher_id = 62;
        frame.seq = seq;
        let mut batch = PgWriteBatch::new();
        assert!(batch.push(&frame));
        batch.flush(pg).await.unwrap();
    }

    async fn cleanup(pg: &PgPool, user: i64) {
        for sql in [
            "DELETE FROM transfers WHERE user_id = $1",
            "DELETE FROM risk_accounts WHERE user_id = $1",
            "DELETE FROM accounts WHERE user_id = $1",
            "DELETE FROM users WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(user).execute(pg).await;
        }
    }

    #[tokio::test]
    #[ignore = "requires a disposable PostgreSQL database"]
    async fn boot_reserves_an_unposted_adl_leg_before_pending_transfers() {
        let pg = PgPool::connect(&std::env::var("ADL_OMS_TEST_DATABASE_URL").unwrap()).await.unwrap();
        lightning_infra::db::run_migrations(&pg).await.unwrap();
        let rows = lightning_infra::db::load_instrument_rows(&pg).await.unwrap();
        lightning_transport::wire::instruments::install_rows(rows).unwrap();
        let (user, transfer_id) = setup(&pg, "adl", 500, 3, TransferStatus::Pending).await;
        let (other, _) = setup(&pg, "adl_other", 500, 2, TransferStatus::Done).await;
        let owner = ((user % 2) as u16, 2);
        sqlx::query(
            "INSERT INTO adl_cases (bankrupt_mode,counterparty_mode,instrument_id, ioc_order_id, bankrupt_user_id, bankrupt_owner,
                bankrupt_epoch, bankrupt_side, bankrupt_version, counterparty_user_id,
                counterparty_owner, counterparty_epoch, counterparty_version, decision_epoch,
                qty_lots, status, settlement_price_ticks, settlement_plan, committed_at,
                bankrupt_prepared_until, counterparty_prepared_until, bankrupt_commit_safe,
                counterparty_commit_safe, counterparty_applied_at)
             VALUES (2,1,instrument_id_of('BTC_USDT'), 41, $1, ($1 % 2)::smallint, 4, 0, 3,
                $2, ($2 % 2)::smallint, 7, 2, 9, 1, 'committed', 90,
                '{\"price_ticks\":90,\"bankrupt\":{\"cost_reduction_atoms\":10,\"margin_release_atoms\":0,
                    \"realized_pnl_atoms\":-1,\"cash_delta_atoms\":-1,\"insurance_delta_atoms\":0},
                    \"counterparty\":{\"cost_reduction_atoms\":10,\"margin_release_atoms\":0,
                    \"realized_pnl_atoms\":1,\"cash_delta_atoms\":1,\"insurance_delta_atoms\":0}}',
                now()-interval '1 minute', now()-interval '1 minute',
                now()-interval '1 minute', TRUE, TRUE, now())",
        ).bind(user).bind(other).execute(&pg).await.unwrap();

        let engine = RiskEngine::new();
        let queue = ArrayQueue::new(16);
        let transfers = TransferService::new(crate::gateway_link::new_user_locks(), Default::default());
        let refused = hydrate_and_redeliver(&RiskEngine::new(), &pg, Some(owner), owner,
            &transfers, &queue, &crate::runtime::OrderIndex::default(), false).await.unwrap_err();
        assert!(refused.to_string().contains("unposted committed ADL legs require external ADL"));
        assert!(queue.is_empty(), "a mode that could apply local ADL must stop before transfers");
        hydrate_and_redeliver(&engine, &pg, Some(owner), owner, &transfers, &queue, &crate::runtime::OrderIndex::default(), true)
            .await.unwrap();
        let hold = engine.adl_reservation(user).expect("the next shard owner must protect the unposted leg");
        assert_eq!(hold.mode, lightning_model::MarginKind::Isolated);
        assert_eq!((hold.ioc_order_id, hold.bankrupt_epoch, hold.bankrupt), (41, 4, true));
        assert!(queue.is_empty());
        assert_eq!(transfers.outcome(transfer_id), None);
        let row = TransferRepository::new(&pg).get(transfer_id).await.unwrap().unwrap();
        assert_eq!(row.status, i16::from(TransferStatus::Pending.code()));
        assert_eq!(engine.accounts.get(&user).unwrap().cash(), 500);
        assert!(!crate::risk::adl_reservation::abort(&pg, user, hold).await.unwrap());
        assert!(engine.adl_account_reserved(user));

        sqlx::query("DELETE FROM adl_cases WHERE bankrupt_user_id=$1 AND ioc_order_id=41")
            .bind(user).execute(&pg).await.unwrap();
        cleanup(&pg, user).await;
        cleanup(&pg, other).await;
    }

    #[tokio::test]
    async fn boot_redelivers_exactly_the_pending_rows_of_the_hydrate_snapshot() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };

        // Pending row, pre-transfer account (cash 500, version 3).
        let (user, id) = setup(&pg, "pending", 500, 3, TransferStatus::Pending).await;
        let (engine, queue) = boot(&pg, user).await;
        let frames: Vec<_> = std::iter::from_fn(|| queue.pop()).collect();
        assert_eq!(frames.len(), 1, "one TransferApplied frame");
        let ours = frames[0].as_transfer_applied().unwrap();
        let (tid, cash, version) = (
            ours.transfer_id,
            ours.account.cash_atoms,
            ours.account.version,
        );
        assert_eq!((tid, cash, version), (id, 300, 4));
        assert_eq!(
            engine.account_view(user).unwrap().equity,
            300,
            "applied once in memory"
        );

        // The dead process's frame for the same transfer lands late (same
        // content: it applied the transfer to the same account), then ours.
        let seq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_micros() as u64;
        flush(&pg, frames[0], seq).await;
        flush(&pg, frames[0], seq + 1).await;
        let wallet: i64 = sqlx::query_scalar(
            "SELECT balance_atoms FROM accounts WHERE user_id = $1 AND asset = 'USDT'",
        )
        .bind(user)
        .fetch_one(&pg)
        .await
        .unwrap();
        assert_eq!(wallet, 1_200, "wallet credited exactly once");
        let row = TransferRepository::new(&pg).get(id).await.unwrap().unwrap();
        assert_eq!(row.status, i16::from(TransferStatus::Done.code()));
        let stored: (Option<i64>, i64) =
            sqlx::query_as("SELECT cash_atoms, version FROM risk_accounts WHERE user_id = $1")
                .bind(user)
                .fetch_one(&pg)
                .await
                .unwrap();
        assert_eq!(
            stored,
            (Some(engine.account_view(user).unwrap().equity), 4),
            "risk_accounts equals memory"
        );
        cleanup(&pg, user).await;

        // Boot refuses what the dead process accepted (here: transferable
        // 100 < 200). The row is Rejected before the dead frame (account
        // debited, newer version) lands; that frame must write nothing.
        let (user, id) = setup(&pg, "refused", 100, 3, TransferStatus::Pending).await;
        let (engine, queue) = boot(&pg, user).await;
        assert!(queue.is_empty(), "a refusal emits no frame");
        let row = TransferRepository::new(&pg).get(id).await.unwrap().unwrap();
        assert_eq!(row.status, i16::from(TransferStatus::Rejected.code()));
        let mut dead = ours;
        dead.transfer_id = id;
        dead.user_id = user;
        dead.account.user_id = user;
        dead.account.equity_atoms = -100;
        dead.account.cash_atoms = -100;
        flush(&pg, PersistFrame::transfer_applied(dead), seq + 2).await;
        let wallet: i64 = sqlx::query_scalar(
            "SELECT balance_atoms FROM accounts WHERE user_id = $1 AND asset = 'USDT'",
        )
        .bind(user)
        .fetch_one(&pg)
        .await
        .unwrap();
        assert_eq!(wallet, 1_000, "wallet unchanged");
        let stored: (Option<i64>, i64) =
            sqlx::query_as("SELECT cash_atoms, version FROM risk_accounts WHERE user_id = $1")
                .bind(user)
                .fetch_one(&pg)
                .await
                .unwrap();
        let memory = engine.account_view(user).unwrap().equity;
        assert_eq!(
            (memory, stored),
            (100, (Some(100), 3)),
            "PG account equals memory, not debited"
        );
        let row = TransferRepository::new(&pg).get(id).await.unwrap().unwrap();
        assert_eq!(row.status, i16::from(TransferStatus::Rejected.code()));
        cleanup(&pg, user).await;

        // The dead frame lands BETWEEN the hydrate snapshot and the
        // refusal: PostgreSQL has paid the wallet and stored the debited
        // account, memory holds the undebited one. The boot must fail.
        let (user, id) = setup(&pg, "late", 100, 3, TransferStatus::Pending).await;
        let shard = Some(((user % i64::from(SHARDS)) as u16, SHARDS));
        let (engine, queue) = (RiskEngine::new(), ArrayQueue::new(16));
        let transfers =
            TransferService::new(crate::gateway_link::new_user_locks(), Default::default());
        let (_, pending) =
            hydrate_with_pending_transfers(&engine, &pg, shard, shard.unwrap(), &crate::runtime::OrderIndex::default(), false)
                .await
                .unwrap();
        assert_eq!(
            pending.iter().map(|row| row.id).collect::<Vec<_>>(),
            vec![id]
        );
        dead.transfer_id = id;
        dead.user_id = user;
        dead.account.user_id = user;
        flush(&pg, PersistFrame::transfer_applied(dead), seq + 3).await;
        let booted = redeliver(&engine, &pg, &transfers, &queue, &pending).await;
        assert!(
            booted.is_err(),
            "boot went on with an account that misses a paid-out transfer"
        );
        let row = TransferRepository::new(&pg).get(id).await.unwrap().unwrap();
        assert_eq!(row.status, i16::from(TransferStatus::Done.code()));
        // The next boot's snapshot holds the Done row and the debited
        // account: 1 200 in the wallet, −100 in trading, 1 100 as before.
        let (engine, queue) = boot(&pg, user).await;
        assert!(queue.is_empty(), "a Done row is not re-delivered");
        let wallet: i64 = sqlx::query_scalar(
            "SELECT balance_atoms FROM accounts WHERE user_id = $1 AND asset = 'USDT'",
        )
        .bind(user)
        .fetch_one(&pg)
        .await
        .unwrap();
        assert_eq!(
            (wallet, engine.account_view(user).unwrap().equity),
            (1_200, -100)
        );
        cleanup(&pg, user).await;

        // Mirror: Done row, post-transfer account. Nothing re-delivered.
        let (user, _) = setup(&pg, "done", 300, 4, TransferStatus::Done).await;
        let (engine, queue) = boot(&pg, user).await;
        assert!(queue.is_empty(), "a Done row is not re-delivered");
        assert_eq!(engine.account_view(user).unwrap().equity, 300);
        cleanup(&pg, user).await;

        println!("BOOT_REDELIVER_PG_OK");
    }

    /// While running: the engine refuses a row that a frame of an earlier
    /// process has already turned Done. Nothing is refunded and the
    /// request answers from the row, not from the refusal.
    #[tokio::test]
    async fn a_refusal_of_a_row_already_done_answers_done() {
        use lightning_domain::risk::{AccountSnapshot, RiskStatus};
        use lightning_transport::wire::persist_event::TransferAppliedPayload;
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let (user, id) = setup(&pg, "running", 100, 3, TransferStatus::Pending).await;
        let repo = TransferRepository::new(&pg);
        let stale = repo.get(id).await.unwrap().unwrap();
        let seq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_micros() as u64;
        let debited = AccountSnapshot {
            user_id: user,
            equity: -100,
            used_margin: 0,
            order_margin: 0,
            cash: -100,
            version: 4,
            status: RiskStatus::Normal,
        };
        let dead = PersistFrame::transfer_applied(TransferAppliedPayload {
            transfer_id: id,
            user_id: user,
            amount_atoms: 200,
            direction: lightning_model::TransferDirection::ToFunding.code(),
            _pad: 0,
            trading_account_no: 0,
            _pad2: [0; 4],
            account: crate::risk::risk_persist::risk_account_payload(debited),
        });
        flush(&pg, dead, seq).await;

        let (engine, queue) = (RiskEngine::new(), ArrayQueue::new(16));
        engine.ensure_account(user);
        let transfers =
            TransferService::new(crate::gateway_link::new_user_locks(), Default::default());
        let exec = Executor::Direct {
            engine: &engine,
            queue: &queue,
        };
        assert!(transfers.execute(&repo, &exec, &stale).await.unwrap());
        assert!(matches!(transfers.outcome(id), Some(Outcome::Rejected(_))));

        let row = repo.get(id).await.unwrap().unwrap();
        assert_eq!(
            (row.status, row.reject_reason),
            (i16::from(TransferStatus::Done.code()), None)
        );
        let wallet: i64 = sqlx::query_scalar(
            "SELECT balance_atoms FROM accounts WHERE user_id = $1 AND asset = 'USDT'",
        )
        .bind(user)
        .fetch_one(&pg)
        .await
        .unwrap();
        assert_eq!(
            wallet, 1_200,
            "credited once by the frame, nothing refunded"
        );
        let reason = lightning_model::TransferRejectReason::InsufficientTransferable;
        assert!(
            !crate::transfer::record_refusal(&repo, id, reason)
                .await
                .unwrap()
        );
        cleanup(&pg, user).await;
        println!("REFUSAL_OF_DONE_ROW_PG_OK");
    }
}
