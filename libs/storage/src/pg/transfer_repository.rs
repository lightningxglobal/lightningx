//! Wallet <-> trading-account transfer rows.
//!
//! Money invariant: per transfer id the wallet is debited at most once
//! (`begin_to_trading`), refunded at most once (`reject` of a to-trading
//! transfer) and credited at most once (pg-writer applying a to-funding
//! `TransferApplied` frame). Every state change is `WHERE status = Pending`
//! and money moves only when exactly one row changed, in the same
//! transaction.

use crate::pg::account_repository::fund_audit;
use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use lightning_model::{TransferDirection, TransferRejectReason, TransferStatus};
use sqlx::PgPool;

/// The wallet asset transfers move.
pub const TRANSFER_ASSET: &str = "USDT";

pub(crate) async fn wallet_owner(tx:&mut sqlx::Transaction<'_,sqlx::Postgres>,id:i64)->Result<i64,sqlx::Error>{
    if lightning_domain::counter_shard::account_owner(id)==id { return Ok(id) }
    sqlx::query_scalar("SELECT owner_id FROM users WHERE id=$1 AND owner_id IS NOT NULL")
        .bind(id).fetch_one(&mut **tx).await
}

pub(crate) async fn check_outflow(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, user: i64) -> Result<()> {
    sqlx::query("SELECT id FROM users WHERE id=$1 FOR NO KEY UPDATE")
        .bind(user).fetch_one(&mut **tx).await?;
    if sqlx::query_scalar::<_, bool>("SELECT block_outflow FROM oms_account_controls WHERE user_id=$1")
        .bind(user).fetch_optional(&mut **tx).await?.unwrap_or(false) {
        bail!("account outflow blocked");
    }
    Ok(())
}

const COLUMNS: &str = "id, user_id, trading_account_no, asset, direction, amount_atoms, status,
    reject_reason, client_transfer_id, created_at, finished_at";

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct TransferRow {
    pub id: i64,
    pub user_id: i64,
    pub trading_account_no: i16,
    pub asset: String,
    /// `TransferDirection` code.
    pub direction: i16,
    pub amount_atoms: i64,
    /// `TransferStatus` code.
    pub status: i16,
    /// `TransferRejectReason` code.
    pub reject_reason: Option<i16>,
    pub client_transfer_id: String,
    pub created_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

/// Result of a `begin_*` call: a new row, the row an earlier call with
/// the same `client_transfer_id` created, or that row when it was created
/// with different parameters (nothing moved).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Begin {
    Created(TransferRow),
    Existing(TransferRow),
    Conflict(TransferRow),
}

fn code(v: u8) -> i16 {
    i16::from(v)
}

pub struct TransferRepository<'a> {
    pool: &'a PgPool,
}

impl<'a> TransferRepository<'a> {
    pub fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    /// Insert a Pending row, or return the existing row for this client id
    /// (`Conflict` if it was created with different parameters). The insert
    /// runs inside the caller's transaction.
    async fn insert_or_existing(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        user: i64,
        direction: TransferDirection,
        amount: i64,
        client_id: &str,
    ) -> Result<Begin> {
        if amount <= 0 {
            bail!("transfer amount must be positive");
        }
        let inserted: Option<TransferRow> = sqlx::query_as(&format!(
            "INSERT INTO transfers (user_id, trading_account_no, asset, direction, amount_atoms,
                                    status, client_transfer_id)
             VALUES ($1, 0, $2, $3, $4, $5, $6)
             ON CONFLICT (user_id, client_transfer_id) DO NOTHING
             RETURNING {COLUMNS}"
        ))
        .bind(user)
        .bind(TRANSFER_ASSET)
        .bind(code(direction.code()))
        .bind(amount)
        .bind(code(TransferStatus::Pending.code()))
        .bind(client_id)
        .fetch_optional(&mut **tx)
        .await?;
        if let Some(row) = inserted {
            return Ok(Begin::Created(row));
        }
        let existing: TransferRow = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM transfers WHERE user_id = $1 AND client_transfer_id = $2"
        ))
        .bind(user)
        .bind(client_id)
        .fetch_one(&mut **tx)
        .await?;
        if existing.direction != code(direction.code())
            || existing.amount_atoms != amount
            || existing.asset != TRANSFER_ASSET
            || existing.trading_account_no != 0
        {
            return Ok(Begin::Conflict(existing));
        }
        Ok(Begin::Existing(existing))
    }

    /// To trading: in one transaction insert a Pending row and debit the
    /// wallet. When the wallet's available balance (balance − frozen) is
    /// short, the row is stored Rejected/InsufficientFunding and nothing is
    /// debited. A known `client_id` returns `Existing` and moves nothing.
    pub async fn begin_to_trading(&self, user: i64, amount: i64, client_id: &str) -> Result<Begin> {
        let mut tx = self.pool.begin().await?;
        let row = match Self::insert_or_existing(
            &mut tx,
            user,
            TransferDirection::ToTrading,
            amount,
            client_id,
        )
        .await?
        {
            Begin::Created(row) => row,
            existing @ (Begin::Existing(_) | Begin::Conflict(_)) => {
                tx.rollback().await?;
                return Ok(existing);
            }
        };
        let owner = wallet_owner(&mut tx,user).await?;
        if owner != user {
            check_outflow(&mut tx, owner).await?;
        }
        let user = owner;
        // Single conditional UPDATE: two concurrent begins cannot both pass.
        let debited = sqlx::query(
            "UPDATE accounts SET balance_atoms = balance_atoms - $3, updated_at = NOW()
             WHERE user_id = $1 AND asset = $2 AND balance_atoms - frozen_atoms >= $3",
        )
        .bind(user)
        .bind(TRANSFER_ASSET)
        .bind(amount)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let row = if debited == 1 {
            fund_audit(
                &mut tx,
                user,
                TRANSFER_ASSET,
                "transfer_out_w",
                amount,
                row.id,
            )
            .await?;
            row
        } else {
            sqlx::query_as(&format!(
                "UPDATE transfers SET status = $2, reject_reason = $3, finished_at = NOW()
                 WHERE id = $1 RETURNING {COLUMNS}"
            ))
            .bind(row.id)
            .bind(code(TransferStatus::Rejected.code()))
            .bind(code(TransferRejectReason::InsufficientFunding.code()))
            .fetch_one(&mut *tx)
            .await?
        };
        tx.commit().await?;
        Ok(Begin::Created(row))
    }

    /// To funding: insert a Pending row (or return `Existing`). The wallet
    /// is credited later, when pg-writer applies the `TransferApplied` frame.
    pub async fn begin_to_funding(&self, user: i64, amount: i64, client_id: &str) -> Result<Begin> {
        let mut tx = self.pool.begin().await?;
        let begin = Self::insert_or_existing(
            &mut tx,
            user,
            TransferDirection::ToFunding,
            amount,
            client_id,
        )
        .await?;
        if matches!(begin, Begin::Created(_)) {
            check_outflow(&mut tx, user).await?;
        }
        tx.commit().await?;
        Ok(begin)
    }

    /// Pending → Rejected. For a to-trading transfer the wallet debit is
    /// refunded in the same transaction, only when exactly this call moved
    /// the row out of Pending. Returns whether the row was updated.
    pub async fn reject(&self, id: i64, reason: TransferRejectReason) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let updated: Option<(i64, String, i16, i64)> = sqlx::query_as(
            "UPDATE transfers SET status = $2, reject_reason = $3, finished_at = NOW()
             WHERE id = $1 AND status = $4
             RETURNING user_id, asset, direction, amount_atoms",
        )
        .bind(id)
        .bind(code(TransferStatus::Rejected.code()))
        .bind(code(reason.code()))
        .bind(code(TransferStatus::Pending.code()))
        .fetch_optional(&mut *tx)
        .await?;
        let Some((user, asset, direction, amount)) = updated else {
            tx.rollback().await?;
            return Ok(false);
        };
        if direction == code(TransferDirection::ToTrading.code()) {
            let user=wallet_owner(&mut tx,user).await?;
            sqlx::query(
                "INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms)
                 VALUES ($1, $2, $3, 0)
                 ON CONFLICT (user_id, asset) DO UPDATE SET
                    balance_atoms = accounts.balance_atoms + EXCLUDED.balance_atoms,
                    updated_at = NOW()",
            )
            .bind(user)
            .bind(&asset)
            .bind(amount)
            .execute(&mut *tx)
            .await?;
            fund_audit(&mut tx, user, &asset, "transfer_refund", amount, id).await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    pub async fn get(&self, id: i64) -> Result<Option<TransferRow>> {
        Ok(
            sqlx::query_as(&format!("SELECT {COLUMNS} FROM transfers WHERE id = $1"))
                .bind(id)
                .fetch_optional(self.pool)
                .await?,
        )
    }

    /// The user's transfers, newest first.
    pub async fn list_for_user(&self, user: i64, limit: i64) -> Result<Vec<TransferRow>> {
        Ok(sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM transfers WHERE user_id = $1 ORDER BY id DESC LIMIT $2"
        ))
        .bind(user)
        .bind(limit)
        .fetch_all(self.pool)
        .await?)
    }

    /// One page of the user's transfers, newest first: `limit` rows after
    /// skipping `offset`. On any executor, e.g. inside a snapshot
    /// transaction.
    pub async fn page_for_user_on<'e>(
        executor: impl sqlx::PgExecutor<'e>,
        user: i64,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<TransferRow>, sqlx::Error> {
        sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM transfers WHERE user_id = $1 ORDER BY id DESC LIMIT $2 OFFSET $3"
        ))
        .bind(user)
        .bind(limit)
        .bind(offset)
        .fetch_all(executor)
        .await
    }

    /// Number of the user's transfers, counting at most `cap` rows.
    pub async fn count_for_user_on<'e>(
        executor: impl sqlx::PgExecutor<'e>,
        user: i64,
        cap: i64,
    ) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM (SELECT 1 FROM transfers WHERE user_id = $1 LIMIT $2) capped",
        )
        .bind(user)
        .bind(cap)
        .fetch_one(executor)
        .await
    }

    /// Pending transfers at least `older_than_secs` old whose user belongs to
    /// `shard`, oldest first. Same mapping as the OMS shard map:
    /// `user_id % shard_count`. `status = 1` (Pending) is a literal so the
    /// partial index `transfers_pending` applies.
    pub async fn pending_for_shard(
        &self,
        shard: u32,
        shard_count: u32,
        older_than_secs: i64,
    ) -> Result<Vec<TransferRow>> {
        Self::pending_for_shard_on(self.pool, shard, shard_count, older_than_secs).await
    }

    /// [`Self::pending_for_shard`] on any executor, e.g. inside a snapshot
    /// transaction.
    pub async fn pending_for_shard_on<'e>(
        executor: impl sqlx::PgExecutor<'e>,
        shard: u32,
        shard_count: u32,
        older_than_secs: i64,
    ) -> Result<Vec<TransferRow>> {
        Ok(sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM transfers
             WHERE status = 1 AND user_id % $2 = $1
               AND created_at <= NOW() - $3 * INTERVAL '1 second'
             ORDER BY id"
        ))
        .bind(i64::from(shard))
        .bind(i64::from(shard_count))
        .bind(older_than_secs)
        .fetch_all(executor)
        .await?)
    }
}
