//! Account state kept from the OMS's persist events (stream 30), on top of the database baseline.
//! The liquidator uses what it receives, as received: no gap detection and no freshness check.

use crate::baseline::Baseline;
use crate::wire::AccountFrame;
use crate::{MarginMode, Position};
use lightning_domain::risk::{LiquidationRemainder, PositionSide};
use lightning_transport::wire::persist_event::{PersistFrame, PersistKind, RiskAccountSetPayload};
use std::collections::{BTreeMap, HashSet};

pub struct AccountBook {
    count: u16,
    epoch: u64,
    symbols: Vec<([u8; 16], i64)>,
    isolated: HashSet<(i64, [u8; 16])>,
    accounts: BTreeMap<i64, AccountFrame>,
    sequence: u64,
}

impl AccountBook {
    pub fn new(count: u16, epoch: u64, symbols: Vec<([u8; 16], i64)>, baseline: Baseline) -> Self {
        let mut book = Self { count, epoch, symbols, isolated: baseline.isolated, accounts: baseline.accounts, sequence: 0 };
        // A command carries its account's sequence, and 0 means "none": number the baseline accounts.
        let users: Vec<i64> = book.accounts.keys().copied().collect();
        for user_id in users {
            let sequence = book.next_sequence();
            if let Some(account) = book.accounts.get_mut(&user_id) {
                account.sequence = sequence;
            }
        }
        book
    }

    pub fn accounts(&self) -> impl Iterator<Item = &AccountFrame> {
        self.accounts.values()
    }

    pub fn get(&self, user_id: i64) -> Option<&AccountFrame> {
        self.accounts.get(&user_id)
    }

    /// Apply one persist frame. Returns the user whose account is complete and changed: position
    /// frames only update the book, the account frame that follows them in the same OMS event
    /// (`margin_state_frames`: position, then account) is what the caller evaluates.
    pub fn apply(&mut self, frame: &PersistFrame) -> Option<i64> {
        match frame.kind()? {
            PersistKind::PositionUpsert => {
                let p = frame.as_position_upsert()?;
                let symbol = lightning_transport::wire::instruments::symbol_of(p.instrument_id)?;
                let &(_, notional_scale) = self.symbols.iter().find(|(s, _)| *s == symbol)?;
                let side = PositionSide::from_u8(p.side)?;
                let (user_id, used_margin) = (p.user_id, p.used_margin_atoms);
                let mode = if self.isolated.contains(&(user_id, symbol)) {
                    MarginMode::Isolated { collateral_atoms: used_margin }
                } else {
                    MarginMode::Cross
                };
                let position = Position {
                    symbol, mode, side, qty_lots: p.qty_lots, entry_ticks: p.entry_price_ticks,
                    cost_atoms: Some(p.cost_atoms), initial_margin_atoms: Some(used_margin), notional_scale,
                    mark_ticks: None, maintenance_atoms: p.maintenance_atoms,
                    liquidation_remainder: (p.remainder_qty_lots > 0).then_some(LiquidationRemainder {
                        order_id: p.remainder_order_id, qty_lots: p.remainder_qty_lots,
                    }),
                    bankruptcy_ticks: (p.bankruptcy_price_ticks > 0).then_some(p.bankruptcy_price_ticks),
                };
                let account = self.account_mut(user_id)?;
                match account.positions.iter_mut().find(|held| held.symbol == symbol) {
                    // The price input belongs to the mark feed, not to this event.
                    Some(held) => *held = Position { mark_ticks: held.mark_ticks, ..position },
                    None => account.positions.push(position),
                }
                None
            }
            PersistKind::PositionDelete => {
                let p = frame.as_position_delete()?;
                let user_id = p.user_id;
                let symbol = lightning_transport::wire::instruments::symbol_of(p.instrument_id)?;
                if let Some(account) = self.accounts.get_mut(&user_id) {
                    account.positions.retain(|held| held.symbol != symbol);
                }
                None
            }
            PersistKind::RiskAccountSet => self.set_account(frame.as_risk_account_set()?),
            PersistKind::TransferApplied => self.set_account(frame.as_transfer_applied()?.account),
            _ => None,
        }
    }

    fn set_account(&mut self, p: RiskAccountSetPayload) -> Option<i64> {
        let (user_id, equity, used_margin, version, cash) =
            (p.user_id, p.equity_atoms, p.used_margin_atoms, p.version, p.cash_atoms);
        // A legacy frame (version 0) has no cash: its equity is the best value there is.
        let cash_atoms = if version == 0 { equity } else { cash };
        let sequence = self.next_sequence();
        let account = self.account_mut(user_id)?;
        account.cash_atoms = cash_atoms;
        account.account_version = version;
        account.used_margin_atoms = Some(used_margin);
        account.sequence = sequence;
        Some(user_id)
    }

    fn next_sequence(&mut self) -> u64 {
        self.sequence += 1;
        self.sequence
    }

    /// The account of a user, created empty when the baseline has none (a new user, or one the
    /// baseline read missed). Users of another shard count are not tracked.
    fn account_mut(&mut self, user_id: i64) -> Option<&mut AccountFrame> {
        if user_id <= 0 {
            return None;
        }
        let owner = (user_id % i64::from(self.count)) as u16;
        Some(self.accounts.entry(user_id).or_insert_with(|| AccountFrame {
            owner, owner_epoch: self.epoch, sequence: 0, user_id, trading_account_no: 0,
            account_version: 0, cash_atoms: 0, used_margin_atoms: None, positions: Vec::new(),
        }))
    }
}

/// True when pg-writer has written everything published before the first frame we saw from each
/// publisher: its checkpoint reached `first_seen - 1`. A baseline read before that would miss
/// changes that happened before we subscribed.
pub fn baseline_covers(first_seen: &BTreeMap<u16, u64>, checkpoints: &BTreeMap<i64, i64>) -> bool {
    first_seen.iter().all(|(publisher, &first)| {
        first <= 1 || checkpoints.get(&i64::from(*publisher)).is_some_and(|&done| done >= first as i64 - 1)
    })
}

/// Start-up sequence: subscribe and buffer, wait until the database has caught up with what was
/// published before the subscription, read the baseline, then replay the buffered frames.
/// Returns the subscriber (still live) and the book.
pub fn start(
    client: std::sync::Arc<aeron_wrapper::AeronClient>, runtime: &tokio::runtime::Runtime,
    pool: &sqlx::PgPool, count: u16, epoch: u64, symbols: Vec<([u8; 16], i64)>, timeout: std::time::Duration,
) -> anyhow::Result<(lightning_transport::aeron::aeron_transport::PersistSubscriber, AccountBook)> {
    use lightning_transport::aeron::aeron_channels::{PERSIST_CHANNEL, PERSIST_STREAM};
    use std::time::{Duration, Instant};
    let mut subscriber = lightning_transport::aeron::aeron_transport::PersistSubscriber::new(
        client, PERSIST_CHANNEL, PERSIST_STREAM).map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut buffered = Vec::new();
    let mut first_seen = BTreeMap::<u16, u64>::new();
    let deadline = Instant::now() + timeout;
    let mut last_checkpoints = None;
    loop {
        subscriber.do_work();
        while let Some(frame) = subscriber.poll() {
            if frame.seq != 0 {
                first_seen.entry(frame.publisher_id).or_insert(frame.seq);
            }
            buffered.push(frame);
        }
        // Keep draining the stream while the database is read: a subscriber that stops polling
        // back-pressures the OMS's persist publisher, and at a million holders the read takes seconds.
        let read = runtime.spawn({
            let (pool, symbols) = (pool.clone(), symbols.clone());
            async move { crate::baseline::read_baseline(&pool, count, epoch, &symbols).await }
        });
        while !read.is_finished() {
            subscriber.do_work();
            while let Some(frame) = subscriber.poll() {
                if frame.seq != 0 {
                    first_seen.entry(frame.publisher_id).or_insert(frame.seq);
                }
                buffered.push(frame);
            }
            std::thread::sleep(Duration::from_micros(200));
        }
        let baseline = runtime.block_on(read)??;
        // Nothing seen yet means nothing to compare with: accept the database once it has stopped moving.
        let settled = last_checkpoints.as_ref() == Some(&baseline.checkpoints);
        if baseline_covers(&first_seen, &baseline.checkpoints) && (!first_seen.is_empty() || settled) {
            subscriber.do_work();
            while let Some(frame) = subscriber.poll() {
                buffered.push(frame);
            }
            let mut book = AccountBook::new(count, epoch, symbols, baseline);
            for frame in &buffered {
                book.apply(frame);
            }
            return Ok((subscriber, book));
        }
        anyhow::ensure!(Instant::now() < deadline,
            "the database did not catch up with the persist stream within {timeout:?}");
        last_checkpoints = Some(baseline.checkpoints);
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_transport::wire::persist_event::{
        PositionDeletePayload, PositionUpsertPayload, TransferAppliedPayload,
    };

    fn sym() -> [u8; 16] {
        let mut s = [0u8; 16];
        s[..8].copy_from_slice(b"BTC_USDT");
        s
    }

    fn book() -> AccountBook {
        AccountBook::new(2, 1, vec![(sym(), 1_000_000)], Baseline {
            checkpoints: BTreeMap::new(), accounts: BTreeMap::new(), isolated: HashSet::new(),
        })
    }

    fn upsert(user_id: i64, qty: i64, maintenance: i64) -> PersistFrame {
        PersistFrame::position_upsert(PositionUpsertPayload {
            user_id, instrument_id: lightning_transport::wire::instruments::ensure(&sym()), side: 0, leverage: 10, trading_account_no: 0,
            qty_lots: qty, entry_price_ticks: 100, used_margin_atoms: 50, cost_atoms: qty * 100,
            maintenance_atoms: maintenance, bankruptcy_price_ticks: 90, remainder_order_id: 7, remainder_qty_lots: 1,
        })
    }

    fn account(user_id: i64, cash: i64, version: u64) -> RiskAccountSetPayload {
        RiskAccountSetPayload {
            user_id, equity_atoms: cash + 5, used_margin_atoms: 50, order_margin_atoms: 0, status: 0,
            _pad: 0, trading_account_no: 0, _pad2: [0; 4], cash_atoms: cash, version,
        }
    }

    #[test]
    fn baseline_covers_only_when_every_publisher_is_written_up_to_just_before_its_first_frame() {
        let seen = BTreeMap::from([(1u16, 100u64), (2, 5)]);
        let at = |a: i64, b: i64| BTreeMap::from([(1i64, a), (2, b)]);
        assert!(baseline_covers(&seen, &at(99, 4)));
        assert!(baseline_covers(&seen, &at(150, 9)));
        assert!(!baseline_covers(&seen, &at(98, 4)), "publisher 1 is behind");
        assert!(!baseline_covers(&seen, &BTreeMap::from([(1i64, 99)])), "publisher 2 has no checkpoint yet");
        assert!(baseline_covers(&BTreeMap::from([(3u16, 1u64)]), &BTreeMap::new()), "a publisher whose first frame is 1 has nothing before it");
        assert!(baseline_covers(&BTreeMap::new(), &BTreeMap::new()));
    }

    #[test]
    fn baseline_accounts_get_distinct_nonzero_sequences() {
        let mut baseline = Baseline { checkpoints: BTreeMap::new(), accounts: BTreeMap::new(), isolated: HashSet::new() };
        for user_id in [3, 5, 9] {
            baseline.accounts.insert(user_id, AccountFrame {
                owner: 1, owner_epoch: 1, sequence: 0, user_id, trading_account_no: 0, account_version: 1,
                cash_atoms: 1, used_margin_atoms: None, positions: Vec::new(),
            });
        }
        let book = AccountBook::new(2, 1, vec![(sym(), 1_000_000)], baseline);
        let mut sequences: Vec<u64> = book.accounts().map(|a| a.sequence).collect();
        sequences.sort_unstable();
        assert_eq!(sequences, [1, 2, 3]);
    }

    #[test]
    fn position_upsert_then_account_gives_a_complete_changed_account() {
        let mut book = book();
        assert_eq!(book.apply(&upsert(11, 3, 12)), None, "a position frame alone is not evaluated");
        assert_eq!(book.apply(&PersistFrame::risk_account_set(account(11, 4_000, 5))), Some(11));
        let a = book.get(11).unwrap();
        assert_eq!((a.owner, a.cash_atoms, a.account_version, a.used_margin_atoms), (1, 4_000, 5, Some(50)));
        let p = &a.positions[0];
        assert_eq!((p.qty_lots, p.maintenance_atoms, p.bankruptcy_ticks), (3, 12, Some(90)));
        assert_eq!(p.liquidation_remainder.map(|r| (r.order_id, r.qty_lots)), Some((7, 1)));
    }

    #[test]
    fn a_second_upsert_replaces_the_position_and_keeps_its_mark() {
        let mut book = book();
        book.apply(&upsert(11, 3, 12));
        book.accounts.get_mut(&11).unwrap().positions[0].mark_ticks = Some(105);
        book.apply(&upsert(11, 8, 20));
        let a = book.get(11).unwrap();
        assert_eq!(a.positions.len(), 1);
        assert_eq!((a.positions[0].qty_lots, a.positions[0].maintenance_atoms, a.positions[0].mark_ticks), (8, 20, Some(105)));
    }

    #[test]
    fn delete_removes_the_position_and_is_a_noop_for_an_unknown_user() {
        let mut book = book();
        book.apply(&upsert(11, 3, 12));
        let delete = |user_id| PersistFrame::position_delete(PositionDeletePayload {
            user_id, instrument_id: lightning_transport::wire::instruments::ensure(&sym()), trading_account_no: 0,
        });
        assert_eq!(book.apply(&delete(11)), None);
        assert!(book.get(11).unwrap().positions.is_empty());
        assert_eq!(book.apply(&delete(99)), None);
        assert!(book.get(99).is_none(), "an unknown user is not created by a delete");
    }

    #[test]
    fn transfer_applied_updates_cash_from_its_embedded_account() {
        let mut book = book();
        let transfer = PersistFrame::transfer_applied(TransferAppliedPayload {
            transfer_id: 1, user_id: 12, amount_atoms: 100, direction: 0, _pad: 0, trading_account_no: 0,
            _pad2: [0; 4], account: account(12, 777, 2),
        });
        assert_eq!(book.apply(&transfer), Some(12));
        assert_eq!(book.get(12).unwrap().cash_atoms, 777);
    }

    #[test]
    fn legacy_account_frame_uses_equity_as_cash() {
        let mut book = book();
        let mut legacy = account(13, 0, 0);
        legacy.equity_atoms = 900;
        assert_eq!(book.apply(&PersistFrame::risk_account_set(legacy)), Some(13));
        assert_eq!(book.get(13).unwrap().cash_atoms, 900);
    }

    #[test]
    fn replaying_older_events_over_a_newer_baseline_ends_in_the_latest_state() {
        // Baseline already holds cash 4_000 / qty 8 (version 6). The buffered events are older
        // (qty 3, cash 3_000, version 4) and then the newer ones (qty 8, cash 4_000, version 6).
        let mut baseline = Baseline { checkpoints: BTreeMap::new(), accounts: BTreeMap::new(), isolated: HashSet::new() };
        let mut start = book();
        start.apply(&upsert(11, 8, 20));
        start.apply(&PersistFrame::risk_account_set(account(11, 4_000, 6)));
        baseline.accounts = start.accounts;
        let mut book = AccountBook::new(2, 1, vec![(sym(), 1_000_000)], baseline);
        for frame in [upsert(11, 3, 12), PersistFrame::risk_account_set(account(11, 3_000, 4)),
                      upsert(11, 8, 20), PersistFrame::risk_account_set(account(11, 4_000, 6))] {
            book.apply(&frame);
        }
        let a = book.get(11).unwrap();
        assert_eq!((a.cash_atoms, a.account_version, a.positions[0].qty_lots), (4_000, 6, 8));
    }

    #[test]
    fn isolated_market_from_the_baseline_makes_a_new_position_isolated() {
        let mut baseline = Baseline { checkpoints: BTreeMap::new(), accounts: BTreeMap::new(), isolated: HashSet::new() };
        baseline.isolated.insert((11, sym()));
        let mut book = AccountBook::new(2, 1, vec![(sym(), 1_000_000)], baseline);
        book.apply(&upsert(11, 3, 12));
        assert!(book.get(11).unwrap().positions[0].mode == MarginMode::Isolated { collateral_atoms: 50 });
    }
}
