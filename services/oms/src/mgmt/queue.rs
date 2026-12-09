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

/// A command for an order worker. This channel is the permanent route for
/// every management command (transfers, marks, later snapshots, pausing
/// the OMS or a symbol). A new kind is a new variant here, one arm in the
/// match in [`drain_one_mgmt`] and one HTTP route, and must keep to this
/// contract: fixed size with no heap data (symbols are `[u8; 16]`);
/// applied only on the worker, inside that match; bounded work per command,
/// stated at its variant (the worker takes one per loop, between orders);
/// an answer, if one is needed, goes to the result queue as a
/// [`MgmtResult`] carrying a correlation id.
#[derive(Clone, Copy)]
pub enum MgmtCommand {
    Transfer {
        transfer_id: i64,
        user_id: i64,
        amount: i64,
        /// `TransferDirection` code.
        direction: u8,
    },
    /// A posted mark price, already validated by the management side.
    /// Fire and forget: no result. NOT cheap: O(holders of the symbol) —
    /// one heap `Vec` of their ids, then per holder a `get_mut` on the
    /// position and one on the account (shard write locks). With tens of
    /// thousands of holders that is milliseconds of worker 0's time per
    /// mark, during which its orders wait; size the posting rate and the
    /// number of symbols against it. Ends the symbol's dispute if
    /// `dispute_epoch` is still current.
    MarkPrice {
        symbol: [u8; 16],
        price_ticks: i64,
        notional_scale: i64,
        dispute_epoch: u64,
    },
}

/// A worker's answer to a command; the variant is the kind, the id
/// correlates it with the waiting request.
#[derive(Clone, Copy)]
pub enum MgmtResult {
    Transfer {
        transfer_id: i64,
        /// 0 = applied, 255 = still pending, otherwise the `TransferRejectReason` code.
        outcome: u8,
    },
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

/// Takes at most one management command and applies it: the single
/// dispatch point for every kind. A transfer runs under the user's state
/// lock and pushes its result (spinning while the result queue is full).
/// Returns whether a command was taken.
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
    match command {
        MgmtCommand::Transfer {
            transfer_id,
            user_id,
            amount,
            direction,
        } => {
            let outcome = match TransferDirection::from_code(direction) {
                Some(direction) => {
                    transfers.apply_locked(engine, sink, transfer_id, user_id, direction, amount)
                }
                // Commands are built from `TransferDirection::code`, so this does
                // not happen; answer anyway so no waiter hangs. Nothing was applied.
                None => Outcome::Rejected(TransferRejectReason::InvalidAmount),
            };
            let outcome = match outcome {
                Outcome::Applied => 0,
                Outcome::Rejected(reason) => reason.code(),
                Outcome::Deferred => u8::MAX,
            };
            push_result(
                results,
                MgmtResult::Transfer {
                    transfer_id,
                    outcome,
                },
            );
        }
        // Revalues the symbol's holders (O(holders)); the 10 ms risk tick
        // picks up any liquidation.
        MgmtCommand::MarkPrice {
            symbol,
            price_ticks,
            notional_scale,
            dispute_epoch,
        } => {
            engine.set_mark_price(symbol, price_ticks, notional_scale);
            engine.clear_mark_dispute(symbol, dispute_epoch);
        }
    }
    true
}

fn push_result(results: &ArrayQueue<MgmtResult>, mut result: MgmtResult) {
    while let Err(full) = results.push(result) {
        result = full;
        std::hint::spin_loop();
    }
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
        MgmtCommand::Transfer {
            transfer_id,
            user_id: 7,
            amount,
            direction: direction.code(),
        }
    }

    fn transfer_result(result: MgmtResult) -> (i64, u8) {
        match result {
            MgmtResult::Transfer {
                transfer_id,
                outcome,
            } => (transfer_id, outcome),
        }
    }

    /// The worker loop pops one order, then takes at most one management
    /// command: three rounds over three of each drain both evenly.
    #[test]
    fn one_management_command_per_loop() {
        let engine = RiskEngine::new();
        let transfers =
            TransferService::new(crate::gateway_link::new_user_locks(), Default::default());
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
            assert_eq!(
                (orders.len(), commands.len(), results.len()),
                (2 - round, 2 - round, round + 1)
            );
        }
        assert!(!drain_one_mgmt(
            commands, results, &transfers, &engine, &Discard
        ));

        let outcomes: Vec<_> = std::iter::from_fn(|| results.pop())
            .map(transfer_result)
            .collect();
        let refused = TransferRejectReason::InsufficientTransferable.code();
        assert_eq!(outcomes, [(1, 0), (2, refused), (3, 0)]);
        assert_eq!(engine.account_view(7).unwrap().equity, 300);
    }

    #[test]
    fn unknown_direction_still_answers() {
        let engine = RiskEngine::new();
        let transfers =
            TransferService::new(crate::gateway_link::new_user_locks(), Default::default());
        let queues = MgmtQueues::new(1);
        let bad = MgmtCommand::Transfer {
            transfer_id: 4,
            user_id: 7,
            amount: 1,
            direction: 99,
        };
        queues.commands[0].push(bad).ok().unwrap();
        assert!(drain_one_mgmt(
            &queues.commands[0],
            &queues.results,
            &transfers,
            &engine,
            &Discard
        ));
        let result = queues.results.pop().expect("a result for the waiter");
        assert_eq!(
            transfer_result(result),
            (4, TransferRejectReason::InvalidAmount.code())
        );
        assert!(engine.account_view(7).is_none(), "nothing applied");
    }

    /// A posted mark is applied on the worker as given: the holder's
    /// unrealised PnL follows it, and it answers nothing.
    #[test]
    fn a_posted_mark_revalues_holders_on_the_worker() {
        const SCALE: i64 = 1_000_000;
        let symbol = *b"BTC_USDT\0\0\0\0\0\0\0\0";
        let engine = RiskEngine::new();
        engine.transfer_in(7, 1000, |_| {}).unwrap();
        engine.check_and_reserve_margin(7, 100).unwrap();
        engine.on_fill(
            7,
            symbol,
            lightning_model::Side::Buy,
            1000,
            1,
            100,
            SCALE,
            10,
            50,
            0,
        );
        let transfers =
            TransferService::new(crate::gateway_link::new_user_locks(), Default::default());
        let queues = MgmtQueues::new(1);
        let mark = MgmtCommand::MarkPrice {
            symbol,
            price_ticks: 1250,
            notional_scale: SCALE,
            dispute_epoch: 0,
        };
        queues.commands[0].push(mark).ok().unwrap();
        assert!(drain_one_mgmt(
            &queues.commands[0],
            &queues.results,
            &transfers,
            &engine,
            &Discard
        ));
        assert_eq!(engine.mark_price_ticks(&symbol), Some(1250));
        let view = engine.account_view(7).unwrap();
        assert_eq!((view.unrealized_pnl, view.mark_available), (250, true));
        assert!(queues.results.is_empty());
    }
}
