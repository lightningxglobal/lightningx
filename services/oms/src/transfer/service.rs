use std::sync::Arc;

use axum::http::StatusCode;
use crossbeam_queue::ArrayQueue;
use lightning_domain::risk::{AccountSnapshot, RiskEngine};
use lightning_model::{TransferDirection, TransferRejectReason, TransferStatus};
use lightning_storage::pg::transfer_repository::{Begin, TransferRepository, TransferRow};
use lightning_transport::wire::persist_event::{PersistFrame, TransferAppliedPayload};
use sqlx::PgPool;

use super::{Dedup, Outcome};
use crate::entry::rest::{AppState, UserTxRegistry};
use crate::gateway_link::{UserLock, user_state_lock};
use crate::mgmt::{Delivery, Dispatch};
use crate::runtime::PersistSink;

/// Applies a transfer to the in-memory trading account and emits its
/// `TransferApplied` frame. Runs the engine only if `dedup` has no outcome
/// for `row_id` yet, and records the engine's answer there. The frame is
/// enqueued while the account's guard is held, so pass a sink that never
/// drops ([`crate::runtime::SpinningQueue`]) outside tests.
pub(crate) fn apply_in_memory(
    engine: &RiskEngine,
    dedup: &Dedup,
    sink: &impl PersistSink,
    row_id: i64,
    user: i64,
    direction: TransferDirection,
    amount: i64,
) -> Outcome {
    dedup.first_outcome(row_id, || {
        // Runs under the account's exclusive guard: no account map access.
        let emit = |snapshot: AccountSnapshot| {
            sink.enqueue(PersistFrame::transfer_applied(TransferAppliedPayload {
                transfer_id: row_id,
                user_id: user,
                amount_atoms: amount,
                direction: direction.code(),
                _pad: 0,
                trading_account_no: 0,
                _pad2: [0; 4],
                account: crate::risk::risk_persist::risk_account_payload(snapshot),
            }));
        };
        let result = match direction {
            TransferDirection::ToTrading => engine.transfer_in(user, amount, emit),
            TransferDirection::ToFunding => engine.transfer_out(user, amount, emit),
        };
        match result {
            Ok(()) => Outcome::Applied,
            Err(reason) => Outcome::Rejected(reason),
        }
    })
}

fn reply_from_row(row: &TransferRow) -> TransferReply {
    let status = u8::try_from(row.status)
        .ok()
        .and_then(TransferStatus::from_code);
    let reason = row
        .reject_reason
        .and_then(|code| u8::try_from(code).ok())
        .and_then(TransferRejectReason::from_code);
    TransferReply {
        transfer_id: row.id,
        status: status.map_or("pending", TransferStatus::name),
        reject_reason: reason.map(TransferRejectReason::name),
    }
}

/// Records the engine's refusal of transfer `id` (`reject`, which refunds
/// a to-trading debit). Returns `false` when PostgreSQL holds the row Done
/// instead: a frame of an earlier process applied the transfer after this
/// process hydrated, so the wallet is paid and the in-memory account, which
/// refused, misses the debit. Callers must not report such a row rejected.
pub(crate) async fn record_refusal(
    repo: &TransferRepository<'_>,
    id: i64,
    reason: TransferRejectReason,
) -> anyhow::Result<bool> {
    if repo.reject(id, reason).await? {
        return Ok(true);
    }
    let status = repo.get(id).await?.map(|row| row.status);
    if status != Some(i16::from(TransferStatus::Done.code())) {
        return Ok(true);
    }
    tracing::error!(
        transfer_id = id,
        "transfer refused in memory is Done in PostgreSQL: the in-memory trading account misses it"
    );
    Ok(false)
}

/// Database detail goes to the log, not to the customer.
fn internal(e: impl std::fmt::Display) -> (StatusCode, String) {
    tracing::error!(error = %e, "transfer failed");
    (StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
}

pub struct TransferReply {
    pub transfer_id: i64,
    /// "pending" | "done" | "rejected"
    pub status: &'static str,
    pub reject_reason: Option<&'static str>,
}

/// Where the in-memory step of a Pending row runs.
pub(crate) enum Executor<'a> {
    /// Single desk: on the calling thread, under the user's state lock.
    Direct {
        engine: &'a RiskEngine,
        queue: &'a ArrayQueue<PersistFrame>,
    },
    /// Split mode: on the owning order worker, through its management
    /// queue. The results task refunds a refusal before it answers.
    Queue(&'a Dispatch),
}

pub struct TransferService {
    dedup: Dedup,
    pub(crate) locks: Arc<[UserLock]>,
    user_tx: Arc<UserTxRegistry>,
}

impl TransferService {
    /// `locks` must be the table the fill/cancel settlement paths lock;
    /// `user_tx` the registry of the customers' WebSocket channels.
    pub fn new(locks: Arc<[UserLock]>, user_tx: Arc<UserTxRegistry>) -> Self {
        Self {
            dedup: Dedup::default(),
            locks,
            user_tx,
        }
    }

    /// What this process's engine did with transfer `id`, if it ran it.
    pub(crate) fn outcome(&self, id: i64) -> Option<Outcome> {
        self.dedup.get(id)
    }

    /// [`apply_in_memory`] under the user's state lock. Settlement holds the
    /// same lock, and `on_fill` removes a closed position before it debits
    /// the loss: a transfer in between would see neither. A transfer the
    /// engine applies now (not a replayed outcome) pushes the account to
    /// the user's WebSocket.
    pub(crate) fn apply_locked(
        &self,
        engine: &RiskEngine,
        sink: &impl PersistSink,
        row_id: i64,
        user: i64,
        direction: TransferDirection,
        amount: i64,
    ) -> Outcome {
        // Frames are staged under the lock and handed to `sink` after it
        // is released (D12: never publish under a lock).
        let staged = crate::runtime::StagedPersistFrames::default();
        let outcome = {
            let _guard = user_state_lock(&self.locks, user)
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            // Every call for this user holds the lock, so no other call can
            // record this id between the check and the apply.
            let first = self.dedup.get(row_id).is_none();
            if first && engine.adl_account_reserved(user) {
                return Outcome::Deferred;
            }
            let outcome = apply_in_memory(
                engine,
                &self.dedup,
                &staged,
                row_id,
                user,
                direction,
                amount,
            );
            if first && outcome == Outcome::Applied {
                crate::risk::account_push::push_marked(&self.user_tx, engine, user);
            }
            outcome
        };
        staged.forward_to(sink);
        outcome
    }

    /// Single-desk entry: [`Self::submit_with`] on the calling thread.
    pub async fn submit(
        &self,
        state: &AppState,
        user: i64,
        direction: TransferDirection,
        amount: i64,
        client_id: &str,
    ) -> Result<TransferReply, (StatusCode, String)> {
        let Some(queue) = state.persist_pub.as_ref() else {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                "transfers need the persist stream".into(),
            ));
        };
        let exec = Executor::Direct {
            engine: &state.risk_engine,
            queue,
        };
        self.submit_with(&state.db, &exec, user, direction, amount, client_id)
            .await
    }

    /// Runs a Pending row's in-memory step on `exec`. Returns `false` when
    /// no answer came in time: the row stays Pending for the sweep. The
    /// wallet is refunded (`reject`) only for the engine's own refusal.
    pub(crate) async fn execute(
        &self,
        repo: &TransferRepository<'_>,
        exec: &Executor<'_>,
        row: &TransferRow,
    ) -> Result<bool, (StatusCode, String)> {
        let direction = u8::try_from(row.direction)
            .ok()
            .and_then(TransferDirection::from_code)
            .ok_or_else(|| {
                internal(format!(
                    "transfer {} has direction {}",
                    row.id, row.direction
                ))
            })?;
        match exec {
            Executor::Direct { engine, queue } => {
                // A tokio task: stage, then publish without spinning.
                let staged = crate::runtime::StagedPersistFrames::default();
                let outcome = self.apply_locked(
                    engine,
                    &staged,
                    row.id,
                    row.user_id,
                    direction,
                    row.amount_atoms,
                );
                if outcome == Outcome::Deferred {
                    return Ok(false);
                }
                crate::runtime::publish_owed(Some(queue), staged).await;
                // Any error leaves the row Pending; a retry converges on
                // the recorded outcome.
                // The caller answers from the row, so a refusal PostgreSQL
                // settled as Done is reported as Done.
                if let Outcome::Rejected(reason) = outcome {
                    record_refusal(repo, row.id, reason)
                        .await
                        .map_err(internal)?;
                }
                Ok(true)
            }
            Executor::Queue(dispatch) => {
                match dispatch
                    .transfer(row.id, row.user_id, row.amount_atoms, direction.code())
                    .await
                {
                    Delivery::Answered => Ok(true),
                    Delivery::TimedOut => Ok(false),
                    Delivery::QueueFull => Err((
                        StatusCode::SERVICE_UNAVAILABLE,
                        "OMS management queue full".into(),
                    )),
                }
            }
        }
    }

    /// Full flow: `begin_*` → apply in memory → `reject` when the engine
    /// refused. A repeated `client_id` converges on the first attempt's
    /// outcome.
    pub(crate) async fn submit_with(
        &self,
        db: &PgPool,
        exec: &Executor<'_>,
        user: i64,
        direction: TransferDirection,
        amount: i64,
        client_id: &str,
    ) -> Result<TransferReply, (StatusCode, String)> {
        let repo = TransferRepository::new(db);
        let begin = match direction {
            TransferDirection::ToTrading => repo.begin_to_trading(user, amount, client_id).await,
            TransferDirection::ToFunding => repo.begin_to_funding(user, amount, client_id).await,
        };
        let row = match begin {
            Ok(Begin::Created(row)) => {
                crate::risk::account_push::watch_transfer(&self.user_tx, db, user, row.id);
                row
            }
            Ok(Begin::Existing(row)) => row,
            Ok(Begin::Conflict(_)) => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!(
                        "client_transfer_id {client_id:?} already used with different parameters"
                    ),
                ));
            }
            Err(e) if e.to_string() == "account outflow blocked" => return Err((StatusCode::FORBIDDEN, e.to_string())),
            Err(e) => return Err(internal(e)),
        };
        if row.status != i16::from(TransferStatus::Pending.code()) {
            return Ok(reply_from_row(&row));
        }
        if !self.execute(&repo, exec, &row).await? {
            return Ok(TransferReply {
                transfer_id: row.id,
                status: TransferStatus::Pending.name(),
                reject_reason: None,
            });
        }
        // A refusal is already refunded; an applied row turns Done once
        // pg-writer has stored the TransferApplied frame.
        let row = repo
            .get(row.id)
            .await
            .map_err(internal)?
            .ok_or_else(|| internal("transfer row disappeared"))?;
        Ok(reply_from_row(&row))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Frames(RefCell<Vec<PersistFrame>>);

    impl PersistSink for Frames {
        fn enqueue(&self, frame: PersistFrame) {
            self.0.borrow_mut().push(frame);
        }
    }

    impl Frames {
        fn transfer_ids(&self) -> Vec<i64> {
            self.0
                .borrow()
                .iter()
                .filter_map(|f| f.as_transfer_applied().map(|p| p.transfer_id))
                .collect()
        }
    }

    fn equity(engine: &RiskEngine, user: i64) -> i64 {
        engine.account_view(user).expect("account").equity
    }

    #[test]
    fn adl_hold_leaves_new_transfers_pending_until_the_same_id_can_run() {
        let engine = RiskEngine::new();
        engine.initialize_account(7, 1_000);
        let service = TransferService::new(crate::gateway_link::new_user_locks(), Default::default());
        let frames = Frames::default();
        let hold = lightning_domain::risk::AdlReservation {
            mode: lightning_model::MarginKind::Cross, instrument_id: lightning_transport::wire::instruments::ensure(&lightning_transport::wire::persist_event::pack_str("BTC_USDT")),
            bankrupt_user_id: 7, bankrupt_epoch: 2, ioc_order_id: 3, bankrupt: true,
        };
        assert!(engine.try_reserve_adl_account(7, hold));
        for (id, direction) in [(1, TransferDirection::ToTrading), (2, TransferDirection::ToFunding)] {
            assert_eq!(service.apply_locked(&engine, &frames, id, 7, direction, 100), Outcome::Deferred);
            assert_eq!(service.outcome(id), None);
        }
        assert_eq!(equity(&engine, 7), 1_000);
        assert!(frames.transfer_ids().is_empty());
        assert!(engine.release_adl_account(7, hold));
        for _ in 0..2 {
            assert_eq!(service.apply_locked(&engine, &frames, 1, 7, TransferDirection::ToTrading, 100), Outcome::Applied);
        }
        assert_eq!(frames.transfer_ids(), [1]);
        assert_eq!(equity(&engine, 7), 1_100);
    }

    /// D12: a transfer frame that waits for queue room waits after the
    /// user's lock is released, so other work for the user goes on.
    #[test]
    fn a_waiting_transfer_frame_does_not_hold_the_user_lock() {
        let engine = RiskEngine::new();
        let queue = std::sync::Arc::new(ArrayQueue::new(1));
        assert!(queue.push(PersistFrame::zero()).is_ok());
        let locks = crate::gateway_link::new_user_locks();
        let service = std::sync::Arc::new(TransferService::new(locks.clone(), Default::default()));
        let worker = std::thread::spawn({
            let (engine, queue, service) = (engine.clone(), queue.clone(), service.clone());
            move || {
                let sink = crate::runtime::SpinningQueue(&queue);
                service.apply_locked(&engine, &sink, 41, 5, TransferDirection::ToTrading, 700)
            }
        });
        // The worker applied the transfer and now waits for queue room.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while engine.account_view(5).is_none_or(|a| a.equity != 700) {
            assert!(
                std::time::Instant::now() < deadline,
                "transfer never applied"
            );
            std::thread::yield_now();
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(!worker.is_finished(), "its frame is still owed");
        let lock = user_state_lock(&locks, 5);
        assert!(
            lock.state.try_lock().is_ok(),
            "the user's lock is free while it waits"
        );

        assert!(queue.pop().is_some());
        assert_eq!(worker.join().unwrap(), Outcome::Applied);
        assert_eq!(
            queue
                .pop()
                .and_then(|f| f.as_transfer_applied())
                .map(|p| p.transfer_id),
            Some(41)
        );
    }

    #[test]
    fn apply_twice_changes_memory_once() {
        let engine = RiskEngine::new();
        let (dedup, frames) = (Dedup::default(), Frames::default());

        let first = apply_in_memory(
            &engine,
            &dedup,
            &frames,
            1,
            7,
            TransferDirection::ToTrading,
            500,
        );
        let again = apply_in_memory(
            &engine,
            &dedup,
            &frames,
            1,
            7,
            TransferDirection::ToTrading,
            500,
        );

        assert_eq!((first, again), (Outcome::Applied, Outcome::Applied));
        assert_eq!(equity(&engine, 7), 500);
        assert_eq!(frames.transfer_ids(), vec![1]);
        let p = frames.0.borrow()[0].as_transfer_applied().unwrap();
        let (user, amount, dir, cash) =
            (p.user_id, p.amount_atoms, p.direction, p.account.cash_atoms);
        assert_eq!(
            (user, amount, dir, cash),
            (7, 500, TransferDirection::ToTrading.code(), 500)
        );
    }

    #[test]
    fn rejected_then_redelivered_stays_rejected_even_if_now_affordable() {
        let engine = RiskEngine::new();
        engine.ensure_account(7);
        let (dedup, frames) = (Dedup::default(), Frames::default());
        let refused = Outcome::Rejected(TransferRejectReason::InsufficientTransferable);

        let out = |id| {
            apply_in_memory(
                &engine,
                &dedup,
                &frames,
                id,
                7,
                TransferDirection::ToFunding,
                300,
            )
        };
        assert_eq!(out(1), refused);
        let deposit = apply_in_memory(
            &engine,
            &dedup,
            &frames,
            2,
            7,
            TransferDirection::ToTrading,
            1_000,
        );
        assert_eq!(deposit, Outcome::Applied);
        // Now affordable, but transfer 1 was refused and its wallet refund
        // may already be done: running it now would create money.
        assert_eq!(out(1), refused);

        assert_eq!(equity(&engine, 7), 1_000);
        assert_eq!(frames.transfer_ids(), vec![2]);
    }

    /// One push of the post-transfer account per applied transfer, both
    /// directions; a replay or a refusal pushes nothing.
    #[test]
    fn applied_transfer_pushes_the_trading_account_once() {
        use crate::risk::account_push::tests::{as_pushed, connect, pushed};
        let engine = RiskEngine::new();
        let user_tx = Arc::new(UserTxRegistry::new());
        let service = TransferService::new(crate::gateway_link::new_user_locks(), user_tx.clone());
        let mut rx = connect(&user_tx, 7, 8);
        let frames = Frames::default();

        service.apply_locked(&engine, &frames, 1, 7, TransferDirection::ToTrading, 1_000);
        let after_in = as_pushed(engine.account_view(7).unwrap());
        service.apply_locked(&engine, &frames, 1, 7, TransferDirection::ToTrading, 1_000);
        let refused =
            service.apply_locked(&engine, &frames, 2, 7, TransferDirection::ToFunding, 5_000);
        assert_eq!(
            refused,
            Outcome::Rejected(TransferRejectReason::InsufficientTransferable)
        );
        service.apply_locked(&engine, &frames, 3, 7, TransferDirection::ToFunding, 400);
        let after_out = as_pushed(engine.account_view(7).unwrap());

        assert_eq!((after_in.0, after_out.0), (1_000, 600));
        assert_eq!(pushed(&mut rx), vec![after_in, after_out]);
    }

    /// Pins the single-desk race: settlement holds the user's lock between
    /// removing a closed position and debiting its loss. A transfer out in
    /// that moment must wait, then see the debited account.
    #[test]
    fn transfer_waits_for_settlement_between_position_removal_and_debit() {
        let engine = RiskEngine::new();
        let locks = crate::gateway_link::new_user_locks();
        let service = TransferService::new(locks.clone(), Default::default());
        let deposit = service.apply_locked(
            &engine,
            &Frames::default(),
            1,
            7,
            TransferDirection::ToTrading,
            1_000,
        );
        assert_eq!(deposit, Outcome::Applied);

        // Settlement: the losing position is already gone, the 600 loss
        // not yet debited. The account still looks like 1 000 free.
        let settling = user_state_lock(&locks, 7).state.lock().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            s.spawn(|| {
                let frames = Frames::default();
                let outcome = service.apply_locked(
                    &engine,
                    &frames,
                    2,
                    7,
                    TransferDirection::ToFunding,
                    1_000,
                );
                tx.send(outcome).unwrap();
            });
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert!(
                rx.try_recv().is_err(),
                "transfer ran inside the settlement window"
            );

            engine.charge_fee(7, 600); // the realised loss lands
            drop(settling);
            let outcome = rx.recv().unwrap();
            assert_eq!(
                outcome,
                Outcome::Rejected(TransferRejectReason::InsufficientTransferable)
            );
        });
        assert_eq!(equity(&engine, 7), 400);
    }

    /// ADL closes a counterparty through `on_fill` (position removed, then
    /// the account settled). A transfer out for that user must wait for the
    /// whole leg and see the closed position.
    #[test]
    fn transfer_waits_for_an_adl_leg_of_the_same_user() {
        const A: i64 = 1_000_000;
        const SCALE: i64 = 1_000_000;
        let (sym, price, qty, margin) =
            (*b"BTC_USDT\0\0\0\0\0\0\0\0", 5_000_000, 100_000, 50_000 * A);
        let engine = RiskEngine::new();
        engine.initialize_account(1, 60_000 * A);
        engine.check_and_reserve_margin(1, margin).unwrap();
        engine.on_fill(
            1,
            lightning_transport::wire::instruments::ensure(&sym),
            lightning_model::Side::Buy,
            price,
            qty,
            margin,
            SCALE,
            10,
            50,
            0,
        );
        engine.initialize_account(2, 1_000_000 * A);
        engine.check_and_reserve_margin(2, margin).unwrap();
        engine.on_fill(
            2,
            lightning_transport::wire::instruments::ensure(&sym),
            lightning_model::Side::Sell,
            price,
            qty,
            margin,
            SCALE,
            10,
            50,
            0,
        );
        for _ in 0..400 {
            engine.update_mark_price(lightning_transport::wire::instruments::ensure(&sym), 4_000_000, SCALE);
        }
        let _ = engine.run_risk_tick();
        assert!(engine.positions.get(&engine.legacy_key(2, lightning_transport::wire::instruments::ensure(&sym))).is_some());

        let locks = crate::gateway_link::new_user_locks();
        let service = TransferService::new(locks.clone(), Default::default());
        let (started, leg_running) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            let (service, engine) = (&service, &engine);
            let transfer = s.spawn(move || {
                leg_running.recv().unwrap();
                let frames = Frames::default();
                let outcome =
                    service.apply_locked(engine, &frames, 9, 2, TransferDirection::ToFunding, 1);
                let used = frames.0.borrow()[0]
                    .as_transfer_applied()
                    .unwrap()
                    .account
                    .used_margin_atoms;
                (outcome, used)
            });
            let events = engine.run_adl(lightning_transport::wire::instruments::ensure(&sym), SCALE, 10, 50, |uid| {
                let guard = user_state_lock(&locks, uid).state.lock().unwrap();
                if uid == 2 {
                    started.send(()).unwrap();
                    // Give the transfer time to run inside the leg if it could.
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                guard
            });
            assert_eq!(events[0].counterparty_user_id, 2);
            let (outcome, used) = transfer.join().unwrap();
            assert_eq!(outcome, Outcome::Applied);
            assert_eq!(used, 0, "transfer ran before the ADL leg finished");
        });
    }

    async fn try_pg() -> Option<PgPool> {
        let url = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
        let pg = lightning_infra::db::create_pool_sized(&url, 4).await.ok()?;
        lightning_infra::db::run_migrations(&pg).await.ok()?;
        Some(pg)
    }

    async fn wallet(pg: &PgPool, user: i64) -> i64 {
        sqlx::query_scalar(
            "SELECT balance_atoms FROM accounts WHERE user_id = $1 AND asset = 'USDT'",
        )
        .bind(user)
        .fetch_one(pg)
        .await
        .unwrap()
    }

    /// Full flow against PostgreSQL (no pg-writer running, so applied rows
    /// stay Pending). Repeats converge on the first outcome.
    #[tokio::test]
    async fn submit_converges_on_the_first_outcome() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let user: i64 = sqlx::query_scalar(
            "INSERT INTO users (email, password_hash) VALUES ($1, 'x') RETURNING id",
        )
        .bind(format!("oms_xfer_{nanos}@lightning.test"))
        .fetch_one(&pg)
        .await
        .unwrap();
        sqlx::query("INSERT INTO accounts (user_id, asset, balance_atoms, frozen_atoms) VALUES ($1, 'USDT', 1000, 0)")
            .bind(user)
            .execute(&pg)
            .await
            .unwrap();
        let engine = RiskEngine::new();
        let queue = ArrayQueue::new(16);
        let service =
            TransferService::new(crate::gateway_link::new_user_locks(), Default::default());
        let exec = Executor::Direct {
            engine: &engine,
            queue: &queue,
        };
        let submit = |direction, amount, client_id: &'static str| {
            service.submit_with(&pg, &exec, user, direction, amount, client_id)
        };

        // In: wallet debited once, trading account credited once.
        let first = submit(TransferDirection::ToTrading, 600, "in-1")
            .await
            .unwrap();
        let again = submit(TransferDirection::ToTrading, 600, "in-1")
            .await
            .unwrap();
        assert_eq!((first.status, again.status), ("pending", "pending"));
        assert_eq!(first.transfer_id, again.transfer_id);
        assert_eq!((wallet(&pg, user).await, equity(&engine, user)), (400, 600));
        assert_eq!(queue.len(), 1);

        let child = lightning_domain::counter_shard::child_id(user,1,4).unwrap();
        sqlx::query("INSERT INTO users(id,owner_id,trading_slot,password_hash) VALUES ($1,$2,1,'!')")
            .bind(child).bind(user).execute(&pg).await.unwrap();
        let deposits=lightning_storage::pg::account_repository::AccountRepository::new(&pg);
        assert!(deposits.credit_chain_deposit("test","invalid-child",0,child,"USDT",1,None,None).await.is_err());
        let before=wallet(&pg,user).await;
        assert!(before>0);
        let repo=TransferRepository::new(&pg);
        let Begin::Created(row)=repo.begin_to_trading(child,1,"child-refund").await.unwrap() else { panic!("expected debit") };
        assert_eq!(wallet(&pg,user).await,before-1);
        for expected in [true,false] {
            assert_eq!(repo.reject(row.id,TransferRejectReason::InsufficientTransferable).await.unwrap(),expected);
            assert_eq!(wallet(&pg,user).await,before);
        }
        sqlx::query("DELETE FROM transfers WHERE user_id=$1").bind(child).execute(&pg).await.unwrap();
        sqlx::query("DELETE FROM users WHERE id=$1").bind(child).execute(&pg).await.unwrap();

        // Wallet short: refused by PG, the engine never runs.
        let short = submit(TransferDirection::ToTrading, 500, "in-2")
            .await
            .unwrap();
        assert_eq!(
            (short.status, short.reject_reason),
            ("rejected", Some("insufficient_funding"))
        );
        assert_eq!(equity(&engine, user), 600);

        // Out beyond the transferable amount: refused by the engine, stays
        // refused after money arrives.
        let out = submit(TransferDirection::ToFunding, 900, "out-1")
            .await
            .unwrap();
        assert_eq!(
            (out.status, out.reject_reason),
            ("rejected", Some("insufficient_transferable"))
        );
        submit(TransferDirection::ToTrading, 400, "in-3")
            .await
            .unwrap();
        let out_again = submit(TransferDirection::ToFunding, 900, "out-1")
            .await
            .unwrap();
        assert_eq!(
            (out_again.transfer_id, out_again.status),
            (out.transfer_id, "rejected")
        );
        assert_eq!((wallet(&pg, user).await, equity(&engine, user)), (0, 1_000));

        // Same client id, different amount: a parameter error.
        let (code, _) = submit(TransferDirection::ToTrading, 1, "in-1")
            .await
            .err()
            .unwrap();
        assert_eq!(code, StatusCode::BAD_REQUEST);

        for sql in [
            "DELETE FROM transfers WHERE user_id = $1",
            "DELETE FROM accounts WHERE user_id = $1",
            "DELETE FROM users WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(user).execute(&pg).await;
        }
        println!("TRANSFER_SUBMIT_PG_OK");
    }
}
