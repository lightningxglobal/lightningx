use crate::adl::{AdlIndex, Pair, propose};
use crate::isolated_index::IsolatedIndex;
use crate::wire::{AccountFrame, MarkFrame, Sweep};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

type Accounts = BTreeMap<i64, AccountFrame>;

#[derive(Default)]
struct Owner {
    epoch: u64,
    sequence: u64,
    pending_first: Option<(u64, Instant)>,
    pending: Accounts,
    complete: Option<(Instant, Accounts, AdlIndex)>,
    isolated: IsolatedIndex,
    mark_epoch: u64,
    mark_sequence: u64,
    unprocessed_marks: std::collections::BTreeSet<[u8; 16]>,
    marks: BTreeMap<[u8; 16], (MarkFrame, Instant)>,
}

impl Owner {
    fn accept(&mut self, epoch: u64, sequence: u64) -> bool {
        if epoch < self.epoch || (epoch == self.epoch && sequence <= self.sequence) {
            return false;
        }
        if epoch != self.epoch || self.sequence.checked_add(1) != Some(sequence) {
            self.pending.clear();
            self.pending_first = None;
            self.complete = None;
            self.isolated = IsolatedIndex::default();
            if self.mark_epoch != epoch { self.marks.clear(); self.unprocessed_marks.clear(); }
        }
        self.epoch = epoch;
        self.sequence = sequence;
        true
    }
}

/// The latest complete, contiguous account sweep from every configured owner.
pub struct Roster {
    owners: Vec<Owner>,
    index_isolated: bool,
}

impl Roster {
    pub fn new(count: u16) -> Self {
        Self { owners: (0..count).map(|_| Owner::default()).collect(), index_isolated: false }
    }

    pub fn with_isolated_marks(mut self) -> Self {
        self.index_isolated = true;
        self
    }

    pub fn account(&mut self, frame: AccountFrame, now: Instant) {
        let count = self.owners.len() as i64;
        let Some(owner) = self.owners.get_mut(usize::from(frame.owner)) else { return };
        if frame.user_id <= 0 || frame.user_id % count != i64::from(frame.owner)
            || frame.trading_account_no != 0 || !owner.accept(frame.owner_epoch, frame.sequence)
        {
            return;
        }
        owner.pending_first.get_or_insert((frame.sequence, now));
        owner.pending.insert(frame.user_id, frame);
    }

    pub fn complete(&mut self, sweep: Sweep, now: Instant) -> BTreeMap<[u8; 16], (MarkFrame, Vec<i64>)> {
        let mut crossings = BTreeMap::<_, (MarkFrame, Vec<i64>)>::new();
        let Some(owner) = self.owners.get_mut(usize::from(sweep.owner)) else { return crossings };
        if !owner.accept(sweep.epoch, sweep.end) {
            return crossings;
        }
        if sweep.first == sweep.end || owner.pending_first.is_some_and(|(first, _)| first <= sweep.first) {
            let mut accounts = std::mem::take(&mut owner.pending);
            accounts.retain(|_, account| account.sequence >= sweep.first);
            let first_received = if sweep.first == sweep.end {
                now
            } else {
                owner.pending_first.map_or(now, |(_, at)| at)
            };
            let (_, previous, mut index) = owner.complete.take().unwrap_or_else(|| (now, Accounts::new(), AdlIndex::default()));
            index.update(&previous, &accounts);
            if self.index_isolated {
                for (uid, previous) in &previous {
                    let current = accounts.get(uid);
                    for position in &previous.positions {
                        if current.is_none_or(|a| !a.positions.iter().any(|p| p.symbol == position.symbol)) {
                            owner.isolated.remove(*uid, position);
                        }
                    }
                }
                for (uid, next) in &accounts {
                    for position in &next.positions {
                        let old = previous.get(uid).and_then(|a| a.positions.iter().find(|p| p.symbol == position.symbol));
                        if !owner.isolated.replace(*uid, old, Some(position)) {
                            continue;
                        }
                        if now.saturating_duration_since(first_received) >= Duration::from_millis(500) {
                            owner.unprocessed_marks.insert(position.symbol);
                            continue;
                        }
                        if let Some(&(mark, received)) = owner.marks.get(&position.symbol) {
                            if !owner.unprocessed_marks.contains(&position.symbol)
                                && mark.epoch == sweep.epoch
                                && now.saturating_duration_since(received) < Duration::from_millis(500)
                                && mark.price_ticks.is_some_and(|price| IsolatedIndex::breached(position, price))
                            {
                                crossings.entry(position.symbol).or_insert((mark, Vec::new())).1.push(*uid);
                            }
                        }
                    }
                }
            }
            if now.saturating_duration_since(first_received) < Duration::from_millis(500) {
                for symbol in std::mem::take(&mut owner.unprocessed_marks) {
                    let Some(&(mark, received)) = owner.marks.get(&symbol) else { continue };
                    if mark.epoch == sweep.epoch && now.saturating_duration_since(received) < Duration::from_millis(500) {
                        if let Some(price) = mark.price_ticks {
                            let affected = owner.isolated.crossed(symbol, None, price);
                            if !affected.is_empty() {
                                crossings.insert(symbol, (mark, affected));
                            }
                        }
                    }
                }
            }
            owner.complete = Some((first_received, accounts, index));
        } else {
            owner.complete = None;
            owner.isolated = IsolatedIndex::default();
            owner.pending.clear();
        }
        owner.pending_first = None;
        crossings
    }

    pub fn isolated_crossings(&mut self, frame: MarkFrame, now: Instant, ttl: Duration) -> Vec<i64> {
        let Some(owner) = self.owners.get_mut(usize::from(frame.owner)) else { return Vec::new() };
        if frame.epoch < owner.epoch || frame.epoch < owner.mark_epoch {
            return Vec::new();
        }
        if frame.epoch > owner.mark_epoch {
            owner.marks.clear();
            owner.unprocessed_marks.clear();
            owner.mark_epoch = frame.epoch;
            owner.mark_sequence = 0;
        }
        if frame.sequence <= owner.mark_sequence { return Vec::new(); }
        owner.mark_sequence = frame.sequence;
        if frame.symbol == [0; 16] {
            owner.marks.clear();
            owner.unprocessed_marks.clear();
            return Vec::new();
        }
        let previous = match owner.marks.get(&frame.symbol) {
            Some((prev, received)) if now.saturating_duration_since(*received) < ttl => prev.price_ticks,
            _ => None,
        };
        owner.marks.insert(frame.symbol, (frame, now));
        let ready = frame.epoch == owner.epoch && owner.complete.as_ref().is_some_and(|(started, _, _)|
            now.saturating_duration_since(*started) < ttl);
        if !ready {
            owner.unprocessed_marks.insert(frame.symbol);
            return Vec::new();
        }
        let previous = if owner.unprocessed_marks.remove(&frame.symbol) { None } else { previous };
        frame.price_ticks.map_or_else(Vec::new, |mark|
            owner.isolated.crossed(frame.symbol, previous, mark))
    }

    pub fn fresh(&self, now: Instant, ttl: Duration) -> bool {
        self.owners.iter().all(|owner| owner.complete.as_ref().is_some_and(|(at, _, _)|
            now.saturating_duration_since(*at) < ttl))
    }

    pub fn ready(&self, now: Instant, ttl: Duration) -> Option<(Vec<Pair>, impl Iterator<Item = &AccountFrame>)> {
        if !self.fresh(now, ttl) { return None; }
        let sweeps: Vec<_> = self.owners.iter().filter_map(|owner|
            owner.complete.as_ref().map(|(_, accounts, index)| (accounts, index))).collect();
        let pairs = propose(&sweeps);
        let sources = sweeps.into_iter().flat_map(|(accounts, index)|
            index.sources.iter().filter_map(|uid| accounts.get(uid)));
        Some((pairs, sources))
    }
}

#[cfg(test)]
mod tests {
    use super::*;


    fn frame(owner: u16, epoch: u64, sequence: u64, user_id: i64) -> AccountFrame {
        AccountFrame {
            owner, owner_epoch: epoch, sequence, user_id, trading_account_no: 0,
            account_version: 1, cash_atoms: 100, positions: vec![],
        }
    }

    #[test]
    fn only_complete_recent_owner_sweeps_are_usable_for_adl() {
        let now = Instant::now();
        let ttl = Duration::from_secs(1);
        let mut roster = Roster::new(2);
        roster.account(frame(0, 1, 1, 2), now);
        roster.complete(Sweep { owner: 0, epoch: 1, first: 1, end: 2 }, now);
        assert!(roster.ready(now, ttl).is_none());

        roster.account(frame(1, 1, 2, 3), now);
        roster.complete(Sweep { owner: 1, epoch: 1, first: 1, end: 3 }, now);
        assert!(roster.ready(now, ttl).is_none());

        roster.complete(Sweep { owner: 1, epoch: 1, first: 4, end: 4 }, now);
        assert!(roster.ready(now, ttl).is_some());
        assert_eq!(roster.owners[0].complete.as_ref().unwrap().1.len(), 1);
        assert_eq!(roster.owners[1].complete.as_ref().unwrap().1.len(), 0);
        assert!(roster.ready(now + ttl, ttl).is_none());

        roster.account(frame(0, 2, 1, 4), now);
        assert!(roster.ready(now, ttl).is_none());
        roster.complete(Sweep { owner: 0, epoch: 1, first: 3, end: 3 }, now);
        assert!(roster.ready(now, ttl).is_none());
        roster.complete(Sweep { owner: 0, epoch: 2, first: 2, end: 2 }, now);
        assert!(roster.ready(now, ttl).is_some());
        assert!(roster.owners[0].complete.as_ref().unwrap().1.is_empty());
    }
    #[test]
    fn slow_sweep_keeps_age_of_its_first_account() {
        let now = Instant::now();
        let ttl = Duration::from_millis(500);
        let mut roster = Roster::new(1);
        roster.account(frame(0, 1, 1, 2), now);
        roster.complete(Sweep { owner: 0, epoch: 1, first: 1, end: 2 }, now + ttl);
        assert!(roster.ready(now + ttl, ttl).is_none());
        roster.account(frame(0, 1, 3, 2), now + ttl);
        roster.complete(Sweep { owner: 0, epoch: 1, first: 3, end: 4 }, now + ttl);
        assert_eq!(roster.ready(now + ttl, ttl).unwrap().1.count(), 0);
    }

    #[test]
    fn an_expired_sweep_can_introduce_a_position_that_needs_rechecking() {
        use crate::{MarginMode, Position, PositionSide};
        let now = Instant::now();
        let ttl = Duration::from_millis(500);
        let later = now + ttl;
        let mut roster = Roster::new(1).with_isolated_marks();
        let symbol = [1; 16];
        roster.complete(Sweep { owner: 0, epoch: 1, first: 1, end: 1 }, now);
        let mark = MarkFrame { owner: 0, epoch: 1, sequence: 1, symbol, price_ticks: Some(85) };
        assert!(roster.isolated_crossings(mark, now, ttl).is_empty());
        let position = Position {
            symbol, mode: MarginMode::Isolated { collateral_atoms: 10 }, side: PositionSide::Long,
            qty_lots: 1, entry_ticks: 100, cost_atoms: Some(100), initial_margin_atoms: Some(10),
            notional_scale: 1_000_000, mark_ticks: Some(85), maintenance_atoms: 3,
            liquidation_remainder: None,
        };
        let mut slow = frame(0, 1, 2, 2);
        slow.positions.push(position);
        roster.account(slow, now);
        assert!(roster.isolated_crossings(MarkFrame { sequence: 2, ..mark }, later - Duration::from_millis(1), ttl).is_empty());
        assert!(roster.complete(Sweep { owner: 0, epoch: 1, first: 2, end: 3 }, later).is_empty());
        let mut next = frame(0, 1, 4, 2);
        next.positions.push(position);
        roster.account(next, later);
        let recovered = roster.complete(Sweep { owner: 0, epoch: 1, first: 4, end: 5 }, later);
        assert_eq!(recovered[&symbol].1, vec![2]);
    }

    #[test]
    fn mark_recovery_rechecks_the_same_price_and_old_quotes_do_not_replace_it() {
        use crate::{MarginMode, Position, PositionSide};
        let now = Instant::now();
        let ttl = Duration::from_millis(500);
        let mut roster = Roster::new(1).with_isolated_marks();
        let symbol = [1; 16];
        let mut account = frame(0, 2, 1, 2);
        account.positions.push(Position {
            symbol, mode: MarginMode::Isolated { collateral_atoms: 10 }, side: PositionSide::Long,
            qty_lots: 1, entry_ticks: 100, cost_atoms: Some(100), initial_margin_atoms: Some(10),
            notional_scale: 1_000_000, mark_ticks: Some(100), maintenance_atoms: 3,
            liquidation_remainder: None,
        });
        roster.account(account, now);
        roster.complete(Sweep { owner: 0, epoch: 2, first: 1, end: 2 }, now);
        let quote = |epoch, sequence, price_ticks| MarkFrame { owner: 0, epoch, sequence, symbol, price_ticks };
        assert!(roster.isolated_crossings(quote(1, 100, Some(90)), now, ttl).is_empty());
        assert_eq!(roster.isolated_crossings(quote(2, 1, Some(90)), now, ttl), vec![2]);
        assert!(roster.isolated_crossings(quote(2, 2, Some(90)), now, ttl).is_empty());
        assert!(roster.isolated_crossings(quote(2, 3, None), now, ttl).is_empty());
        assert!(roster.isolated_crossings(quote(2, 2, Some(90)), now, ttl).is_empty());
        assert_eq!(roster.isolated_crossings(quote(2, 4, Some(90)), now, ttl), vec![2]);
        assert!(roster.isolated_crossings(MarkFrame { symbol: [0; 16], ..quote(2, 5, None) }, now, ttl).is_empty());
        assert!(roster.isolated_crossings(quote(2, 4, Some(90)), now, ttl).is_empty());
        assert_eq!(roster.isolated_crossings(quote(2, 6, Some(90)), now, ttl), vec![2]);
        let mut second = frame(0, 2, 3, 4);
        let original = &roster.owners[0].complete.as_ref().unwrap().1[&2].positions[0];
        second.positions.push(Position { mark_ticks: None, ..*original });
        roster.account(second, now);
        let arrivals = roster.complete(Sweep { owner: 0, epoch: 2, first: 3, end: 4 }, now);
        assert_eq!(arrivals[&symbol].1, vec![4]);
        assert!(roster.isolated_crossings(quote(2, 7, Some(80)), now + ttl, ttl).is_empty());
        let mut unchanged = frame(0, 2, 5, 4);
        unchanged.positions.push(*roster.owners[0].complete.as_ref().unwrap().1[&4].positions.first().unwrap());
        roster.account(unchanged, now + ttl);
        let resumed = roster.complete(Sweep { owner: 0, epoch: 2, first: 5, end: 6 }, now + ttl);
        assert_eq!(resumed[&symbol].1, vec![4]);
    }

}
