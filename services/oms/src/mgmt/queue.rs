//! Lock-free hand-off between the management runtime and the order
//! workers. A worker takes at most one command per loop, applies it under
//! the user's state lock and pushes the result; it never touches the
//! database, a oneshot or anything that wakes another thread.

use std::sync::Arc;

use crossbeam_queue::ArrayQueue;
use lightning_domain::risk::RiskEngine;
use lightning_model::{TransferDirection, TransferRejectReason};

use crate::runtime::PersistSink;
use crate::transfer::{Outcome, TransferService};

const COMMANDS_PER_WORKER: usize = 1024;
const RESULTS: usize = 4096;

#[derive(Clone, Copy)]
pub struct MgmtCommand {
    pub transfer_id: i64,
    pub user_id: i64,
    pub amount: i64,
    /// `TransferDirection` code.
    pub direction: u8,
}

#[derive(Clone, Copy)]
pub struct MgmtResult {
    pub transfer_id: i64,
    /// 0 = applied, otherwise the `TransferRejectReason` code.
    pub outcome: u8,
}

#[derive(Clone)]
pub struct MgmtQueues {
    /// One per order worker, indexed like the order queues.
    pub commands: Box<[Arc<ArrayQueue<MgmtCommand>>]>,
    pub results: Arc<ArrayQueue<MgmtResult>>,
}

impl MgmtQueues {
    pub fn new(workers: usize) -> Self {
        Self {
            commands: (0..workers)
                .map(|_| Arc::new(ArrayQueue::new(COMMANDS_PER_WORKER)))
                .collect(),
            results: Arc::new(ArrayQueue::new(RESULTS)),
        }
    }
}

/// Takes at most one management command, applies it under the user's
/// state lock and pushes its result (spinning while the result queue is
/// full). Returns whether a command was taken.
pub(crate) fn drain_one_mgmt(
    commands: &ArrayQueue<MgmtCommand>,
    results: &ArrayQueue<MgmtResult>,
    transfers: &TransferService,
    engine: &RiskEngine,
    sink: &impl PersistSink,
) -> bool {
    let Some(command) = commands.pop() else {
        return false;
    };
    let outcome = match TransferDirection::from_code(command.direction) {
        Some(direction) => transfers.apply_locked(
            engine,
            sink,
            command.transfer_id,
            command.user_id,
            direction,
            command.amount,
        ),
        // Commands are built from `TransferDirection::code`, so this does
        // not happen; answer anyway so no waiter hangs. Nothing was applied.
        None => Outcome::Rejected(TransferRejectReason::InvalidAmount),
    };
    let mut result = MgmtResult {
        transfer_id: command.transfer_id,
        outcome: match outcome {
            Outcome::Applied => 0,
            Outcome::Rejected(reason) => reason.code(),
        },
    };
    while let Err(full) = results.push(result) {
        result = full;
        std::hint::spin_loop();
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_transport::wire::persist_event::PersistFrame;

    struct Discard;

    impl PersistSink for Discard {
        fn enqueue(&self, _: PersistFrame) {}
    }

    fn command(transfer_id: i64, direction: TransferDirection, amount: i64) -> MgmtCommand {
        MgmtCommand { transfer_id, user_id: 7, amount, direction: direction.code() }
    }

    /// The worker loop pops one order, then takes at most one management
    /// command: three rounds over three of each drain both evenly.
    #[test]
    fn one_management_command_per_loop() {
        let engine = RiskEngine::new();
        let transfers = TransferService::new(crate::gateway_link::new_user_locks(), Default::default());
        let queues = MgmtQueues::new(1);
        let (commands, results) = (&queues.commands[0], &queues.results);
        for c in [
            command(1, TransferDirection::ToTrading, 500),
            command(2, TransferDirection::ToFunding, 900),
            command(3, TransferDirection::ToFunding, 200),
        ] {
            commands.push(c).ok().unwrap();
        }
        let orders = ArrayQueue::new(4);
        for order in 0..3 {
            orders.push(order).unwrap();
        }

        for round in 0..3 {
            let packet = orders.pop();
            let did_mgmt = drain_one_mgmt(commands, results, &transfers, &engine, &Discard);
            assert!(packet.is_some() && did_mgmt, "round {round}");
            assert_eq!((orders.len(), commands.len(), results.len()), (2 - round, 2 - round, round + 1));
        }
        assert!(!drain_one_mgmt(commands, results, &transfers, &engine, &Discard));

        let outcomes: Vec<_> = std::iter::from_fn(|| results.pop())
            .map(|r| (r.transfer_id, r.outcome))
            .collect();
        let refused = TransferRejectReason::InsufficientTransferable.code();
        assert_eq!(outcomes, [(1, 0), (2, refused), (3, 0)]);
        assert_eq!(engine.account_view(7).unwrap().equity, 300);
    }

    #[test]
    fn unknown_direction_still_answers() {
        let engine = RiskEngine::new();
        let transfers = TransferService::new(crate::gateway_link::new_user_locks(), Default::default());
        let queues = MgmtQueues::new(1);
        let bad = MgmtCommand { transfer_id: 4, user_id: 7, amount: 1, direction: 99 };
        queues.commands[0].push(bad).ok().unwrap();
        assert!(drain_one_mgmt(&queues.commands[0], &queues.results, &transfers, &engine, &Discard));
        let result = queues.results.pop().expect("a result for the waiter");
        assert_eq!((result.transfer_id, result.outcome), (4, TransferRejectReason::InvalidAmount.code()));
        assert!(engine.account_view(7).is_none(), "nothing applied");
    }
}
