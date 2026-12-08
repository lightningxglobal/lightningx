//! Wallet <-> trading-account transfer rows: the wallet is debited at most
//! once per transfer, refunded at most once, and a repeated request with the
//! same client id never moves money again.

use lightning_infra::db;
use lightning_model::{TransferDirection, TransferRejectReason, TransferStatus};
use lightning_storage::pg::transfer_repository::{Begin, TransferRepository};
use sqlx::PgPool;
use uuid::Uuid;

const USDT: &str = "USDT";
const ONE: i64 = 100_000_000;

async fn try_pg() -> Option<PgPool> {
    let url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
    let pg = db::create_pool_sized(&url, 4).await.ok()?;
    db::run_migrations(&pg).await.ok()?;
    Some(pg)
}

async fn make_user(pg: &PgPool, balance: i64, frozen: i64) -> i64 {
    let id: i64 =
        sqlx::query_scalar("INSERT INTO users (email, password_hash) VALUES ($1, $2) RETURNING id")
            .bind(format!("xfer_{}@lightning.test", Uuid::new_v4()))
            .bind("$argon2id$v=19$test$abcdefghijklmnopqrstuvwxyz0123456789")
            .fetch_one(pg)
            .await
            .expect("user");
    sqlx::query(
        "INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms) VALUES ($1, $2, $3, $4)",
    )
    .bind(id)
    .bind(USDT)
    .bind(balance)
    .bind(frozen)
    .execute(pg)
    .await
    .expect("fund");
    id
}

async fn wallet(pg: &PgPool, user: i64) -> i64 {
    sqlx::query_scalar("SELECT balance_atoms FROM accounts WHERE user_id = $1 AND asset = $2")
        .bind(user)
        .bind(USDT)
        .fetch_one(pg)
        .await
        .expect("wallet")
}

async fn audit_count(pg: &PgPool, user: i64, kind: &str, ref_id: i64) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM fund_audit WHERE user_id = $1 AND kind = $2 AND ref_id = $3",
    )
    .bind(user)
    .bind(kind)
    .bind(ref_id)
    .fetch_one(pg)
    .await
    .expect("audit count")
}

async fn cleanup(pg: &PgPool, user: i64) {
    for sql in [
        "DELETE FROM transfers WHERE user_id = $1",
        "DELETE FROM accounts WHERE user_id = $1",
        "DELETE FROM users WHERE id = $1",
    ] {
        let _ = sqlx::query(sql).bind(user).execute(pg).await;
    }
}

fn created(begin: Begin) -> lightning_storage::pg::transfer_repository::TransferRow {
    match begin {
        Begin::Created(row) => row,
        Begin::Existing(row) => panic!("expected Created, got Existing({})", row.id),
        Begin::Conflict(row) => panic!("expected Created, got Conflict({})", row.id),
    }
}

#[tokio::test]
async fn transfer_rows_move_wallet_money_at_most_once() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let repo = TransferRepository::new(&pg);
    let user = make_user(&pg, 1000 * ONE, 0).await;
    let pending = TransferStatus::Pending.code() as i16;
    let rejected = TransferStatus::Rejected.code() as i16;

    // To trading: the wallet is debited with the Pending row.
    let row = created(
        repo.begin_to_trading(user, 600 * ONE, "in-1")
            .await
            .expect("begin in-1"),
    );
    assert_eq!(row.status, pending);
    assert_eq!(row.direction, TransferDirection::ToTrading.code() as i16);
    assert_eq!(row.amount_atoms, 600 * ONE);
    assert_eq!(row.asset, USDT);
    assert_eq!(row.trading_account_no, 0);
    assert_eq!(wallet(&pg, user).await, 400 * ONE);
    assert_eq!(audit_count(&pg, user, "transfer_out_w", row.id).await, 1);

    // Not enough in the wallet: the row is Rejected and nothing moves.
    let short = created(
        repo.begin_to_trading(user, 500 * ONE, "in-2")
            .await
            .expect("begin in-2"),
    );
    assert_eq!(short.status, rejected);
    assert_eq!(
        short.reject_reason,
        Some(TransferRejectReason::InsufficientFunding.code() as i16)
    );
    assert!(short.finished_at.is_some());
    assert_eq!(wallet(&pg, user).await, 400 * ONE);
    assert_eq!(audit_count(&pg, user, "transfer_out_w", short.id).await, 0);

    // Same client id again: Existing, no second debit; different amount is a Conflict.
    match repo
        .begin_to_trading(user, 600 * ONE, "in-1")
        .await
        .expect("repeat in-1")
    {
        Begin::Existing(existing) => assert_eq!(existing.id, row.id),
        other => panic!("repeat must return Existing, got {other:?}"),
    }
    assert_eq!(wallet(&pg, user).await, 400 * ONE);
    assert!(matches!(
        repo.begin_to_trading(user, 1 * ONE, "in-1").await.expect("other amount"),
        Begin::Conflict(existing) if existing.id == row.id
    ));
    assert!(
        matches!(
            repo.begin_to_funding(user, 600 * ONE, "in-1").await.expect("other direction"),
            Begin::Conflict(existing) if existing.id == row.id
        ),
        "other direction, same id"
    );
    assert_eq!(wallet(&pg, user).await, 400 * ONE);

    // Reject twice: refunded once.
    assert!(
        repo.reject(row.id, TransferRejectReason::AccountRestricted)
            .await
            .expect("reject 1")
    );
    assert_eq!(wallet(&pg, user).await, 1000 * ONE);
    assert!(
        !repo
            .reject(row.id, TransferRejectReason::AccountRestricted)
            .await
            .expect("reject 2")
    );
    assert_eq!(wallet(&pg, user).await, 1000 * ONE);
    assert_eq!(audit_count(&pg, user, "transfer_refund", row.id).await, 1);
    let after = repo.get(row.id).await.expect("get").expect("row exists");
    assert_eq!(after.status, rejected);
    assert_eq!(
        after.reject_reason,
        Some(TransferRejectReason::AccountRestricted.code() as i16)
    );

    // A rejected row cannot be rejected into a refund either.
    assert!(
        !repo
            .reject(short.id, TransferRejectReason::AccountRestricted)
            .await
            .expect("reject short")
    );
    assert_eq!(wallet(&pg, user).await, 1000 * ONE);

    // To funding: Pending row, wallet untouched; repeat returns Existing.
    let out = created(
        repo.begin_to_funding(user, 50 * ONE, "out-1")
            .await
            .expect("begin out-1"),
    );
    assert_eq!(out.status, pending);
    assert_eq!(out.direction, TransferDirection::ToFunding.code() as i16);
    assert_eq!(wallet(&pg, user).await, 1000 * ONE);
    assert!(matches!(
        repo.begin_to_funding(user, 50 * ONE, "out-1").await.expect("repeat out-1"),
        Begin::Existing(existing) if existing.id == out.id
    ));
    // Rejecting a to-funding transfer never touches the wallet.
    assert!(
        repo.reject(out.id, TransferRejectReason::InsufficientTransferable)
            .await
            .expect("reject out")
    );
    assert_eq!(wallet(&pg, user).await, 1000 * ONE);
    assert_eq!(audit_count(&pg, user, "transfer_refund", out.id).await, 0);

    let listed = repo.list_for_user(user, 10).await.expect("list");
    let ids: Vec<i64> = listed.iter().map(|r| r.id).collect();
    assert_eq!(ids, vec![out.id, short.id, row.id], "newest first");
    assert_eq!(repo.list_for_user(user, 1).await.expect("list 1").len(), 1);
    assert!(repo.get(-1).await.expect("get missing").is_none());

    cleanup(&pg, user).await;
    println!("TRANSFER-REPO-TEST-RAN");
}

#[tokio::test]
async fn wallet_available_excludes_frozen() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let repo = TransferRepository::new(&pg);
    // 1000 in the wallet, 300 frozen by a withdrawal in flight: 700 available.
    let user = make_user(&pg, 1000 * ONE, 300 * ONE).await;

    let over = created(
        repo.begin_to_trading(user, 701 * ONE, "f-1")
            .await
            .expect("begin f-1"),
    );
    assert_eq!(over.status, TransferStatus::Rejected.code() as i16);
    assert_eq!(wallet(&pg, user).await, 1000 * ONE);

    let exact = created(
        repo.begin_to_trading(user, 700 * ONE, "f-2")
            .await
            .expect("begin f-2"),
    );
    assert_eq!(exact.status, TransferStatus::Pending.code() as i16);
    assert_eq!(wallet(&pg, user).await, 300 * ONE);

    cleanup(&pg, user).await;
}

#[tokio::test]
async fn pending_for_shard_returns_only_old_pending_rows_of_the_shard() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };
    let repo = TransferRepository::new(&pg);
    let user = make_user(&pg, 1000 * ONE, 0).await;
    let shard_count = 4u32;
    let shard = (user % i64::from(shard_count)) as u32;

    let old = created(
        repo.begin_to_funding(user, ONE, "p-old")
            .await
            .expect("old"),
    );
    let fresh = created(
        repo.begin_to_funding(user, ONE, "p-new")
            .await
            .expect("new"),
    );
    let done = created(
        repo.begin_to_funding(user, ONE, "p-done")
            .await
            .expect("done"),
    );
    assert!(
        repo.reject(done.id, TransferRejectReason::AccountRestricted)
            .await
            .expect("reject")
    );
    sqlx::query("UPDATE transfers SET created_at = NOW() - INTERVAL '1 hour' WHERE id = ANY($1)")
        .bind(vec![old.id, done.id])
        .execute(&pg)
        .await
        .expect("age rows");

    let mine = |rows: Vec<lightning_storage::pg::transfer_repository::TransferRow>| -> Vec<i64> {
        rows.into_iter()
            .filter(|r| r.user_id == user)
            .map(|r| r.id)
            .collect()
    };
    assert_eq!(
        mine(
            repo.pending_for_shard(shard, shard_count, 60)
                .await
                .expect("own shard")
        ),
        vec![old.id]
    );
    let other = (shard + 1) % shard_count;
    assert!(
        mine(
            repo.pending_for_shard(other, shard_count, 60)
                .await
                .expect("other shard")
        )
        .is_empty()
    );
    let all = mine(
        repo.pending_for_shard(shard, shard_count, 0)
            .await
            .expect("no age"),
    );
    assert_eq!(all, vec![old.id, fresh.id]);

    cleanup(&pg, user).await;
}
