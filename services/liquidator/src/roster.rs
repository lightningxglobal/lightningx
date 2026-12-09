use crate::adl::{AdlIndex, Pair, propose};
use crate::wire::{AccountFrame, Sweep};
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
        }
        self.epoch = epoch;
        self.sequence = sequence;
        true
    }
}

/// The latest complete, contiguous account sweep from every configured owner.
pub struct Roster {
    owners: Vec<Owner>,
}

impl Roster {
    pub fn new(count: u16) -> Self {
        Self { owners: (0..count).map(|_| Owner::default()).collect() }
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

    pub fn complete(&mut self, sweep: Sweep, now: Instant) {
        let Some(owner) = self.owners.get_mut(usize::from(sweep.owner)) else { return };
        if !owner.accept(sweep.epoch, sweep.end) {
            return;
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
            owner.complete = Some((first_received, accounts, index));
        } else {
            owner.complete = None;
            owner.pending.clear();
        }
        owner.pending_first = None;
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

}
