//! Gate-1 fund-conservation property test (integration, PG).
//!
//! Drives a seeded pseudo-random sequence of freeze → settle_trade_atoms
//! cycles across a pool of users and asserts, in exact atoms:
//!   1. base-asset conservation: Σ(base balances) is constant — base only
//!      moves between users, never appears or disappears;
//!   2. quote-asset conservation: Σ(quote balances before) − Σ(after)
//!      == Σ(fees collected) — the only quote sink is fee revenue;
//!   3. no negative balances, no residual frozen after all settles — the
//!      wallet's frozen amount equals the in-flight withdrawals (none here),
//!      which is what the reconcile sweep's check 1 enforces.
//!
//! Deterministic: a fixed-seed LCG generates prices/quantities/fees, so a
//! failure reproduces exactly.

use lightning_domain::money::AmountAtoms;
use lightning_infra::db;
use lightning_storage::pg::account_repository::AccountRepository;
use lightning_storage::pg::reconcile::hanging_frozen_for_users;
use sqlx::{PgPool, Row};
use uuid::Uuid;

const USERS: usize = 6;
const TRADES: usize = 200;
const SEED: u64 = 0x5EED_CAFE_F00D_0001;

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        // Numerical Recipes LCG constants; quality is irrelevant here,
        // determinism is the point.
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 16
    }
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + (self.next() % (hi - lo + 1) as u64) as i64
    }
}

async fn try_pg() -> Option<PgPool> {
    let url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
    let pg = db::create_pool_sized(&url, 4).await.ok()?;
    db::run_migrations(&pg).await.ok()?;
    Some(pg)
}

async fn make_user(pg: &PgPool) -> Option<i64> {
    let email = format!("conserve_{}@lightning.test", Uuid::new_v4());
    sqlx::query("INSERT INTO users (email, password_hash) VALUES ($1, $2) RETURNING id")
        .bind(email)
        .bind("$argon2id$v=19$test$abcdefghijklmnopqrstuvwxyz0123456789")
        .fetch_one(pg)
        .await
        .ok()?
        .try_get("id")
        .ok()
}

async fn seed_account(pg: &PgPool, user_id: i64, asset: &str, balance_atoms: i64) {
    sqlx::query(
        "INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms)
         VALUES ($1, $2, $3, 0)
         ON CONFLICT (user_id, asset) DO UPDATE SET
            balance_atoms = EXCLUDED.balance_atoms, frozen_atoms = EXCLUDED.frozen_atoms",
    )
    .bind(user_id)
    .bind(asset)
    .bind(balance_atoms)
    .execute(pg)
    .await
    .expect("seed account");
}

async fn sum_balances(pg: &PgPool, users: &[i64], asset: &str) -> (i64, i64) {
    sqlx::query_as(
        "SELECT COALESCE(SUM(balance_atoms),0)::bigint, COALESCE(SUM(frozen_atoms),0)::bigint
           FROM accounts WHERE user_id = ANY($1::bigint[]) AND asset = $2",
    )
    .bind(users)
    .bind(asset)
    .fetch_one(pg)
    .await
    .expect("sum balances")
}

async fn cleanup(pg: &PgPool, users: &[i64]) {
    let _ = sqlx::query("DELETE FROM accounts WHERE user_id = ANY($1::bigint[])")
        .bind(users)
        .execute(pg)
        .await;
    let _ = sqlx::query("DELETE FROM users WHERE id = ANY($1::bigint[])")
        .bind(users)
        .execute(pg)
        .await;
}

#[tokio::test]
async fn random_settle_sequence_conserves_funds_exactly() {
    let Some(pg) = try_pg().await else {
        eprintln!("skip: no PG");
        return;
    };

    let mut users = Vec::with_capacity(USERS);
    for _ in 0..USERS {
        let Some(u) = make_user(&pg).await else {
            eprintln!("skip: cannot create users");
            cleanup(&pg, &users).await;
            return;
        };
        users.push(u);
    }

    // Everyone starts with 1,000,000 USDT and 100 BASE (atoms).
    const QUOTE_START: i64 = 1_000_000 * 100_000_000;
    const BASE_START: i64 = 100 * 100_000_000;
    for &u in &users {
        seed_account(&pg, u, "USDT", QUOTE_START).await;
        seed_account(&pg, u, "BASE", BASE_START).await;
    }

    let (quote_before, _) = sum_balances(&pg, &users, "USDT").await;
    let (base_before, _) = sum_balances(&pg, &users, "BASE").await;

    let repo = AccountRepository::new(&pg);
    let mut rng = Lcg(SEED);
    let mut total_fees_atoms: i64 = 0;
    let mut settled = 0usize;

    for _ in 0..TRADES {
        let buyer = users[rng.range(0, USERS as i64 - 1) as usize];
        let seller = users[rng.range(0, USERS as i64 - 1) as usize];
        if buyer == seller {
            continue; // self-trades are compliance's offline concern
        }
        // price in [0.01, 1000.00] atoms-aligned; qty in [0.0001, 0.5] BASE.
        let price = AmountAtoms::from_atoms(rng.range(1_000_000, 100_000_000_000));
        let qty = AmountAtoms::from_atoms(rng.range(10_000, 50_000_000));
        let cost = price.checked_mul_scaled(qty).expect("cost");
        // Fees: 0–20 bps of cost, integer division (floor).
        let buy_fee = AmountAtoms::from_atoms(cost.atoms() * rng.range(0, 20) / 10_000);
        let sell_fee = AmountAtoms::from_atoms(cost.atoms() * rng.range(0, 20) / 10_000);

        // Freeze exactly what settle will debit; skip the trade if a party
        // can't afford it (mirrors order-entry rejection).
        let buyer_needs = cost.checked_add(buy_fee).expect("debit");
        if repo.freeze_atoms(buyer, "USDT", buyer_needs).await.is_err() {
            continue;
        }
        if repo.freeze_atoms(seller, "BASE", qty).await.is_err() {
            // release the buyer freeze we just took
            repo.release_frozen_atoms(buyer, "USDT", buyer_needs)
                .await
                .expect("release");
            continue;
        }

        repo.settle_trade_atoms(buyer, seller, "BASE", "USDT", price, qty, buy_fee, sell_fee)
            .await
            .expect("settle");
        total_fees_atoms += buy_fee.atoms() + sell_fee.atoms();
        settled += 1;
    }

    assert!(
        settled > TRADES / 2,
        "test should settle most trades, got {settled}"
    );

    let (quote_after, quote_frozen) = sum_balances(&pg, &users, "USDT").await;
    let (base_after, base_frozen) = sum_balances(&pg, &users, "BASE").await;

    // 1. Base conservation: exact.
    assert_eq!(base_before, base_after, "base asset must be conserved");
    // 2. Quote conservation: only sink is fee revenue. Exact.
    assert_eq!(
        quote_before - quote_after,
        total_fees_atoms,
        "quote delta must equal collected fees exactly (settled={settled})"
    );
    // 3. No residual frozen, no negative balances.
    assert_eq!(quote_frozen, 0, "no residual quote freeze");
    assert_eq!(base_frozen, 0, "no residual base freeze");
    let negatives: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM accounts WHERE user_id = ANY($1::bigint[])
           AND (balance_atoms < 0 OR frozen_atoms < 0)",
    )
    .bind(&users)
    .fetch_one(&pg)
    .await
    .expect("negatives");
    assert_eq!(negatives, 0, "no negative balances");
    let hanging = hanging_frozen_for_users(&pg, &users)
        .await
        .expect("check 1 per user");
    assert!(
        hanging.is_empty(),
        "frozen funds left without an in-flight withdrawal: {hanging:?}"
    );

    cleanup(&pg, &users).await;
    println!("settle_conservation: done");
}

// ── The wallet / trading-account split ─────────────────────────────────────
//
// Money enters a trading account only by a transfer and fills never touch
// the wallet, so the law is: Σ wallets + Σ trading cash + Σ Pending
// transfers in + the insurance fund's change == what was paid in. Fees and
// funding residue go to the insurance fund; realised PnL moves between
// users' cash. A Pending transfer in has left the wallet but not reached
// the trading account; a Pending transfer out has changed neither row
// (pg-writer credits the wallet and stores the debited cash in one
// transaction). Driven here through the OMS's transfer repository and
// pg-writer's batch, the two writers of these rows.

mod pending_transfers {
    use super::*;
    use lightning_model::{TransferDirection, TransferRejectReason};
    use lightning_storage::pg::pg_store::PgWriteBatch;
    use lightning_storage::pg::transfer_repository::{Begin, TransferRepository, TransferRow};
    use lightning_transport::wire::persist_event::{
        PersistFrame, RiskAccountSetPayload, TransferAppliedPayload,
    };

    const PAID_IN: i64 = 1_000;

    fn created(begin: Begin) -> TransferRow {
        match begin {
            Begin::Created(row) => row,
            Begin::Existing(row) | Begin::Conflict(row) => {
                panic!("transfer {} already existed", row.id)
            }
        }
    }

    fn account(user_id: i64, cash_atoms: i64, version: u64) -> RiskAccountSetPayload {
        RiskAccountSetPayload {
            user_id,
            equity_atoms: cash_atoms,
            used_margin_atoms: 0,
            order_margin_atoms: 0,
            status: 0,
            _pad: 0,
            trading_account_no: 0,
            _pad2: [0; 4],
            cash_atoms,
            version,
        }
    }

    fn applied(
        row: &TransferRow,
        direction: TransferDirection,
        cash_after: i64,
        version: u64,
    ) -> PersistFrame {
        PersistFrame::transfer_applied(TransferAppliedPayload {
            transfer_id: row.id,
            user_id: row.user_id,
            amount_atoms: row.amount_atoms,
            direction: direction.code(),
            _pad: 0,
            trading_account_no: 0,
            _pad2: [0; 4],
            account: account(row.user_id, cash_after, version),
        })
    }

    async fn write(pg: &PgPool, frames: &[PersistFrame]) {
        let mut batch = PgWriteBatch::new();
        for frame in frames {
            assert!(batch.push(frame), "batch refused a frame");
        }
        batch.flush(pg).await.expect("flush");
    }

    /// Σ wallets + Σ trading cash + Σ Pending transfers in, and the fund.
    async fn on_record(pg: &PgPool, users: &[i64]) -> (i64, i64) {
        sqlx::query_as(
            "SELECT
                (SELECT COALESCE(SUM(balance_atoms), 0)::bigint FROM accounts
                  WHERE user_id = ANY($1) AND asset = 'USDT')
              + (SELECT COALESCE(SUM(cash_atoms), 0)::bigint FROM risk_accounts WHERE user_id = ANY($1))
              + (SELECT COALESCE(SUM(amount_atoms), 0)::bigint FROM transfers
                  WHERE user_id = ANY($1) AND direction = $2 AND status = $3),
                (SELECT balance_atoms FROM insurance_fund WHERE id = 1)",
        )
        .bind(users)
        .bind(i16::from(TransferDirection::ToTrading.code()))
        .bind(i16::from(lightning_model::TransferStatus::Pending.code()))
        .fetch_one(pg)
        .await
        .expect("funds on record")
    }

    #[tokio::test]
    async fn transfers_fills_and_fees_conserve_funds() {
        let Some(pg) = try_pg().await else {
            eprintln!("skip: no PG");
            return;
        };
        let (Some(a), Some(b)) = (make_user(&pg).await, make_user(&pg).await) else {
            eprintln!("skip: cannot create users");
            return;
        };
        let users = [a, b];
        seed_account(&pg, a, "USDT", PAID_IN).await;
        seed_account(&pg, b, "USDT", PAID_IN).await;
        let (_, fund_before) = on_record(&pg, &users).await;
        let conserved = |step: &'static str| {
            let pg = pg.clone();
            async move {
                let (held, fund) = on_record(&pg, &users).await;
                assert_eq!(
                    held + (fund - fund_before),
                    2 * PAID_IN,
                    "not conserved after {step}"
                );
            }
        };
        conserved("seeding").await;

        let repo = TransferRepository::new(&pg);
        let a_in = created(
            repo.begin_to_trading(a, 600, "cons-a-in")
                .await
                .expect("begin a in"),
        );
        conserved("a transfer in left the wallet (Pending)").await;
        let b_refused = created(
            repo.begin_to_trading(b, 500, "cons-b-refused")
                .await
                .expect("begin b in"),
        );
        assert!(
            repo.reject(b_refused.id, TransferRejectReason::AccountRestricted)
                .await
                .expect("reject")
        );
        conserved("a refused transfer in was refunded").await;
        let b_in = created(
            repo.begin_to_trading(b, 500, "cons-b-in")
                .await
                .expect("begin b in again"),
        );
        write(&pg, &[applied(&a_in, TransferDirection::ToTrading, 600, 1)]).await;
        conserved("one transfer in applied, one Pending").await;
        write(&pg, &[applied(&b_in, TransferDirection::ToTrading, 500, 1)]).await;
        conserved("both transfers in applied").await;

        // A fill: a loses 50 to b; the taker fee 7 and maker fee 3 go to
        // the insurance fund.
        write(
            &pg,
            &[
                PersistFrame::risk_account_set(account(a, 600 - 50 - 7, 2)),
                PersistFrame::risk_account_set(account(b, 500 + 50 - 3, 2)),
                PersistFrame::insurance_fund_delta(10),
            ],
        )
        .await;
        conserved("a fill with fees").await;

        let a_out = created(
            repo.begin_to_funding(a, 543, "cons-a-out")
                .await
                .expect("begin a out"),
        );
        conserved("a transfer out is Pending (nothing moved in PG yet)").await;
        write(&pg, &[applied(&a_out, TransferDirection::ToFunding, 0, 3)]).await;
        conserved("the transfer out credited the wallet").await;
        assert_eq!(sum_balances(&pg, &[a], "USDT").await.0, 400 + 543);

        for sql in [
            "DELETE FROM transfers WHERE user_id = ANY($1)",
            "DELETE FROM risk_accounts WHERE user_id = ANY($1)",
        ] {
            let _ = sqlx::query(sql).bind(&users[..]).execute(&pg).await;
        }
        let _ = sqlx::query(
            "UPDATE insurance_fund SET balance_atoms = balance_atoms - 10 WHERE id = 1",
        )
        .execute(&pg)
        .await;
        cleanup(&pg, &users).await;
        println!("transfer_conservation: done");
    }
}
