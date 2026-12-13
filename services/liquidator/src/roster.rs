use crate::adl::{AdlIndex, Pair, propose};
use crate::cross_index::CrossIndex;
use crate::isolated_index::IsolatedIndex;
use crate::{MarginMode, Position, needs_liquidation};
use lightning_domain::risk::{RiskStatus, assessment::AccountAssessment};
use crate::wire::{AccountFrame, MarkFrame, Sweep};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

type Accounts = BTreeMap<i64, AccountFrame>;
type Marks = BTreeMap<[u8; 16], (MarkFrame, Instant)>;

#[derive(Default)]
pub struct MarkEvaluation {
    pub isolated: Vec<i64>,
    pub cross: Vec<(i64, RiskStatus)>,
}

fn evaluate_cross(
    index: &mut CrossIndex, account: &AccountFrame, marks: &Marks, now: Instant, ttl: Duration,
) -> Option<RiskStatus> {
    index.update(account.user_id, account.cash_atoms, &account.positions, |symbol| {
        let &(mark, received) = marks.get(symbol)?;
        if mark.epoch != account.owner_epoch || now.saturating_duration_since(received) >= ttl {
            return None;
        }
        mark.price_ticks
    })
}

fn same_cross_inputs(a: &AccountFrame, b: &AccountFrame) -> bool {
    a.cash_atoms == b.cash_atoms && a.positions.len() == b.positions.len()
        && a.positions.iter().zip(&b.positions).all(|(a, b)| {
            a.symbol == b.symbol && a.mode == b.mode && a.side == b.side
                && a.qty_lots == b.qty_lots && a.notional_scale == b.notional_scale
                && a.cost_atoms == b.cost_atoms && a.entry_ticks == b.entry_ticks
                && a.maintenance_atoms == b.maintenance_atoms
        })
}

#[derive(Default)]
struct Owner {
    epoch: u64,
    sequence: u64,
    pending_first: Option<(u64, Instant)>,
    pending: Accounts,
    complete: Option<(Instant, Accounts, AdlIndex)>,
    isolated: IsolatedIndex,
    cross: CrossIndex,
    mark_epoch: u64,
    mark_sequence: u64,
    unprocessed_marks: std::collections::BTreeSet<[u8; 16]>,
    marks: Marks,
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
            self.cross = CrossIndex::default();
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
    index_mark_boundaries: bool,
    track_adl: bool,
    require_adl_plan: bool,
}

impl Roster {
    pub fn seed_feed_marks(
        &mut self, owner: u16, epoch: u64, prices: &BTreeMap<[u8; 16], i64>, at: Instant,
    ) {
        let Some(state) = self.owners.get_mut(usize::from(owner)) else { return };
        if epoch <= state.mark_epoch || epoch < state.epoch { return; }
        state.mark_epoch = epoch;
        state.mark_sequence = 0;
        state.unprocessed_marks.clear();
        state.marks = prices.iter().map(|(&symbol, &price)| {
            let mark = MarkFrame { owner, epoch, sequence: 0, symbol, price_ticks: Some(price) };
            (symbol, (mark, at))
        }).collect();
    }

    pub fn feed_frame(&self, owner: u16, symbol: [u8; 16], price_ticks: Option<i64>) -> Option<MarkFrame> {
        let state = self.owners.get(usize::from(owner))?;
        if state.epoch == 0 { return None; }
        Some(MarkFrame { owner, epoch: state.epoch, sequence: state.mark_sequence + 1, symbol, price_ticks })
    }

    pub fn refresh_feed_marks(&mut self, received: Instant) {
        for state in &mut self.owners {
            for (_, at) in state.marks.values_mut() {
                *at = received;
            }
        }
    }

    pub fn clear_feed_marks(&mut self) {
        for state in &mut self.owners {
            state.marks.clear();
            state.unprocessed_marks.clear();
        }
    }

    /// ADL's ranks must use the same direct quote set as liquidation, even
    /// if another owner's complete account sweep arrived before a price move.
    pub fn refresh_adl_marks(&mut self, prices: &BTreeMap<[u8; 16], i64>) {
        for state in &mut self.owners {
            let Some((_, accounts, index)) = state.complete.as_mut() else { continue };
            for account in accounts.values_mut() {
                if account.positions.iter().all(|p| p.mark_ticks == prices.get(&p.symbol).copied()) {
                    continue;
                }
                index.remove(account);
                for position in &mut account.positions {
                    position.mark_ticks = prices.get(&position.symbol).copied();
                }
                index.insert(account);
            }
        }
    }

    pub fn new(count: u16) -> Self {
        Self { owners: (0..count).map(|_| Owner::default()).collect(), index_mark_boundaries: false,
            track_adl: true, require_adl_plan: false }
    }

    pub fn with_mark_boundaries(mut self) -> Self {
        self.index_mark_boundaries = true;
        self
    }

    pub fn without_adl(mut self) -> Self {
        self.track_adl = false;
        self
    }

    pub fn with_adl_plans(mut self) -> Self {
        self.require_adl_plan = true;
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

    pub fn complete_with_feed(&mut self, sweep: Sweep, now: Instant, prices: &BTreeMap<[u8; 16], i64>)
        -> BTreeMap<[u8; 16], (MarkFrame, MarkEvaluation)> {
        if self.track_adl && let Some(owner) = self.owners.get_mut(usize::from(sweep.owner)) {
            for account in owner.pending.values_mut() {
                for position in &mut account.positions {
                    position.mark_ticks = prices.get(&position.symbol).copied();
                }
            }
        }
        self.complete(sweep, now)
    }

    pub fn complete(&mut self, sweep: Sweep, now: Instant) -> BTreeMap<[u8; 16], (MarkFrame, MarkEvaluation)> {
        let mut crossings = BTreeMap::<_, (MarkFrame, MarkEvaluation)>::new();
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
            if self.track_adl {
                index.update(&previous, &accounts);
            }
            if self.index_mark_boundaries {
                for (uid, previous) in &previous {
                    let current = accounts.get(uid);
                    if current.is_none() {
                        owner.cross.remove(*uid);
                    }
                    for position in &previous.positions {
                        if current.is_none_or(|a| !a.positions.iter().any(|p| p.symbol == position.symbol)) {
                            owner.isolated.remove(*uid, position);
                        }
                    }
                }
                for (uid, next) in &accounts {
                    if previous.get(uid).is_none_or(|old| !same_cross_inputs(old, next)) {
                        if now.saturating_duration_since(first_received) < Duration::from_millis(500) {
                            if let Some(status) = evaluate_cross(&mut owner.cross, next, &owner.marks, now, Duration::from_millis(500)) {
                                let quote = next.positions.iter().filter(|p| p.mode == crate::MarginMode::Cross)
                                    .filter_map(|p| owner.marks.get(&p.symbol))
                                    .max_by_key(|(_, received)| *received);
                                if let Some(&(mark, _)) = quote {
                                    crossings.entry(mark.symbol).or_insert_with(|| (mark, MarkEvaluation::default()))
                                        .1.cross.push((*uid, status));
                                }
                            }
                        } else {
                            // Rebuild holdings without authorizing any price boundaries
                            // from a snapshot that aged out before it was complete.
                            owner.cross.update(*uid, next.cash_atoms, &next.positions, |_| None);
                            owner.unprocessed_marks.extend(next.positions.iter().map(|p| p.symbol));
                        }
                    }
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
                                crossings.entry(position.symbol).or_insert_with(|| (mark, MarkEvaluation::default())).1.isolated.push(*uid);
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
                            let isolated = owner.isolated.crossed(symbol, None, price);
                            let cross = owner.cross.affected(symbol, price, true).into_iter().filter_map(|uid| {
                                evaluate_cross(&mut owner.cross, accounts.get(&uid)?, &owner.marks, now, Duration::from_millis(500))
                                    .map(|status| (uid, status))
                            }).collect::<Vec<_>>();
                            if !isolated.is_empty() || !cross.is_empty() {
                                let evaluated = &mut crossings.entry(symbol)
                                    .or_insert_with(|| (mark, MarkEvaluation::default())).1;
                                evaluated.isolated.extend(isolated);
                                evaluated.cross.extend(cross);
                                evaluated.cross.sort_unstable_by_key(|&(user_id, _)| user_id);
                                evaluated.cross.dedup_by_key(|(user_id, _)| *user_id);
                            }
                        }
                    }
                }
            }
            owner.complete = Some((first_received, accounts, index));
        } else {
            owner.complete = None;
            owner.isolated = IsolatedIndex::default();
            owner.cross = CrossIndex::default();
            owner.pending.clear();
        }
        owner.pending_first = None;
        crossings
    }

    pub fn evaluate_mark(&mut self, frame: MarkFrame, now: Instant, ttl: Duration) -> MarkEvaluation {
        let Some(owner) = self.owners.get_mut(usize::from(frame.owner)) else { return MarkEvaluation::default() };
        if frame.epoch < owner.epoch || frame.epoch < owner.mark_epoch {
            return MarkEvaluation::default();
        }
        if frame.epoch > owner.mark_epoch {
            owner.marks.clear();
            owner.unprocessed_marks.clear();
            owner.mark_epoch = frame.epoch;
            owner.mark_sequence = 0;
        }
        if frame.sequence <= owner.mark_sequence { return MarkEvaluation::default(); }
        if owner.mark_sequence != 0 && owner.mark_sequence.checked_add(1) != Some(frame.sequence) {
            owner.marks.clear();
            owner.unprocessed_marks.clear();
        }
        owner.mark_sequence = frame.sequence;
        if frame.symbol == [0; 16] {
            owner.marks.clear();
            owner.unprocessed_marks.clear();
            return MarkEvaluation::default();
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
            return MarkEvaluation::default();
        }
        let previous = if owner.unprocessed_marks.remove(&frame.symbol) { None } else { previous };
        let Some(mark) = frame.price_ticks else { return MarkEvaluation::default() };
        let Some((_, accounts, _)) = owner.complete.as_ref() else { return MarkEvaluation::default() };
        let cross = owner.cross.affected(frame.symbol, mark, previous.is_none()).into_iter().filter_map(|uid| {
            evaluate_cross(&mut owner.cross, accounts.get(&uid)?, &owner.marks, now, ttl)
                .map(|status| (uid, status))
        }).collect();
        MarkEvaluation { isolated: owner.isolated.crossed(frame.symbol, previous, mark), cross }
    }

    pub fn liquidate_on_mark(
        &mut self, frame: MarkFrame, now: Instant, ttl: Duration,
        visit: impl FnMut(&AccountFrame, &Position, RiskStatus),
    ) {
        let evaluated = self.evaluate_mark(frame, now, ttl);
        self.visit_liquidations(frame, &evaluated, visit);
    }

    pub fn visit_liquidations(
        &self, frame: MarkFrame, evaluated: &MarkEvaluation,
        mut visit: impl FnMut(&AccountFrame, &Position, RiskStatus),
    ) {
        let Some((_, accounts, _)) = self.owners.get(usize::from(frame.owner))
            .and_then(|owner| owner.complete.as_ref()) else { return };
        for &(uid, status) in &evaluated.cross {
            if !needs_liquidation(status) { continue; }
            let Some(account) = accounts.get(&uid) else { continue };
            for position in account.positions.iter().filter(|position| position.mode == MarginMode::Cross) {
                visit(account, position, status);
            }
        }
        for uid in &evaluated.isolated {
            let Some(account) = accounts.get(uid) else { continue };
            if account.positions.iter().any(|p| p.mode == MarginMode::Portfolio) { continue; }
            let Some(position) = account.positions.iter().find(|p| p.symbol == frame.symbol) else { continue };
            let MarginMode::Isolated { collateral_atoms } = position.mode else { continue };
            let marked = Position { mark_ticks: frame.price_ticks, ..*position };
            let Some(pnl) = marked.unrealized_pnl() else { continue };
            let status = AccountAssessment::new(0).add_isolated(collateral_atoms, pnl, position.maintenance_atoms);
            if needs_liquidation(status) {
                visit(account, position, status);
            }
        }
    }

    pub fn fresh(&self, now: Instant, ttl: Duration) -> bool {
        self.owners.iter().all(|owner| owner.complete.as_ref().is_some_and(|(at, _, _)|
            now.saturating_duration_since(*at) < ttl))
    }

    pub fn ready(&self, now: Instant, ttl: Duration) -> Option<(Vec<Pair>, impl Iterator<Item = &AccountFrame>)> {
        if !self.fresh(now, ttl) { return None; }
        let sweeps: Vec<_> = self.owners.iter().filter_map(|owner|
            owner.complete.as_ref().map(|(_, accounts, index)| (accounts, index))).collect();
        let pairs = propose(&sweeps, self.require_adl_plan);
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
            account_version: 1, cash_atoms: 100, used_margin_atoms: None, positions: vec![],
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
    fn account_arrival_reports_cross_breach_and_same_price_top_up() {
        use crate::{MarginMode, Position, PositionSide};
        let now = Instant::now();
        let ttl = Duration::from_millis(500);
        let mut roster = Roster::new(1).with_mark_boundaries();
        let symbol = [1; 16];
        let mark = |sequence, price_ticks| MarkFrame { owner: 0, epoch: 1, sequence, symbol, price_ticks: Some(price_ticks) };
        let position = Position {
            symbol, mode: MarginMode::Cross, side: PositionSide::Long,
            qty_lots: 1, entry_ticks: 100, cost_atoms: Some(100), initial_margin_atoms: Some(10),
            notional_scale: 1_000_000, mark_ticks: Some(100), maintenance_atoms: 10,
            liquidation_remainder: None, bankruptcy_ticks: None,
        };
        roster.complete(Sweep { owner: 0, epoch: 1, first: 1, end: 1 }, now);
        assert!(roster.evaluate_mark(mark(1, 100), now, ttl).cross.is_empty());
        let mut first = frame(0, 1, 2, 4);
        first.cash_atoms = 20;
        first.positions.push(position);
        roster.account(first, now);
        assert!(roster.evaluate_mark(mark(2, 85), now, ttl).cross.is_empty());
        let crossed = roster.complete(Sweep { owner: 0, epoch: 1, first: 2, end: 3 }, now);
        assert_eq!(crossed[&symbol].1.cross, vec![(4, RiskStatus::LiquidationPending)]);

        let mut second = frame(0, 1, 4, 4);
        second.cash_atoms = 35;
        second.positions.push(position);
        roster.account(second, now);
        let recovered = roster.complete(Sweep { owner: 0, epoch: 1, first: 4, end: 5 }, now);
        assert_eq!(recovered[&symbol].1.cross, vec![(4, RiskStatus::Normal)]);
    }

    #[test]
    fn mark_turns_only_triggered_scopes_into_liquidation_commands() {
        use crate::{MarginMode, Position, PositionSide, command::LiquidationCommand};
        let now = Instant::now();
        let btc = [1; 16];
        let eth = [2; 16];
        let long = |symbol, mode| Position {
            symbol, mode, side: PositionSide::Long, qty_lots: 1, entry_ticks: 100,
            cost_atoms: Some(100), initial_margin_atoms: Some(10), notional_scale: 1_000_000,
            mark_ticks: Some(100), maintenance_atoms: 4, liquidation_remainder: None, bankruptcy_ticks: None,
        };
        let mut roster = Roster::new(1).with_mark_boundaries();
        let mut first = frame(0, 1, 1, 2);
        first.positions.push(long(btc, MarginMode::Isolated { collateral_atoms: 6 }));
        let mut second = frame(0, 1, 2, 4);
        second.positions.push(long(btc, MarginMode::Isolated { collateral_atoms: 11 }));
        let mut cross = frame(0, 1, 3, 6);
        cross.cash_atoms = 16;
        cross.positions.extend([long(btc, MarginMode::Cross), long(eth, MarginMode::Cross)]);
        let mut portfolio = frame(0, 1, 4, 8);
        portfolio.positions.extend([long(btc, MarginMode::Isolated { collateral_atoms: 6 }),
            long(eth, MarginMode::Portfolio)]);
        for account in [first, second, cross, portfolio] { roster.account(account, now); }
        roster.complete(Sweep { owner: 0, epoch: 1, first: 1, end: 5 }, now);

        let evaluate = |roster: &mut Roster, sequence, symbol, price_ticks| {
            let frame = MarkFrame { owner: 0, epoch: 1, sequence, symbol, price_ticks };
            let mut output = Vec::new();
            roster.liquidate_on_mark(frame, now, Duration::from_millis(500), |account, position, status| {
                output.push((LiquidationCommand::new(account, position, 2), status));
            });
            output
        };
        assert!(evaluate(&mut roster, 1, btc, Some(100)).is_empty());
        let first_move = evaluate(&mut roster, 2, btc, Some(90));
        assert_eq!(first_move.iter().map(|(c, status)| (c.user_id, c.sequence, c.symbol, *status)).collect::<Vec<_>>(),
            [(4, 2, btc, RiskStatus::LiquidationPending), (2, 1, btc, RiskStatus::Bankruptcy)]);
        let recovery = evaluate(&mut roster, 3, eth, Some(100));
        assert_eq!(recovery.iter().map(|(c, status)| (c.user_id, c.sequence, c.symbol, *status)).collect::<Vec<_>>(),
            [(6, 3, btc, RiskStatus::LiquidationPending), (6, 3, eth, RiskStatus::LiquidationPending)]);
        assert!(evaluate(&mut roster, 2, btc, Some(50)).is_empty());
        // The missing quote could have disputed ETH. Revalidate the cross account
        // only after ETH is received again, even though its price is unchanged.
        let after_gap = evaluate(&mut roster, 5, btc, Some(75));
        assert!(after_gap.iter().all(|(command, _)| command.user_id != 6));
        assert_eq!(evaluate(&mut roster, 6, eth, Some(100)).len(), 2);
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
        let mut roster = Roster::new(1).with_mark_boundaries();
        let symbol = [1; 16];
        roster.complete(Sweep { owner: 0, epoch: 1, first: 1, end: 1 }, now);
        let mark = MarkFrame { owner: 0, epoch: 1, sequence: 1, symbol, price_ticks: Some(85) };
        assert!(roster.evaluate_mark(mark, now, ttl).isolated.is_empty());
        let position = Position {
            symbol, mode: MarginMode::Isolated { collateral_atoms: 10 }, side: PositionSide::Long,
            qty_lots: 1, entry_ticks: 100, cost_atoms: Some(100), initial_margin_atoms: Some(10),
            notional_scale: 1_000_000, mark_ticks: Some(85), maintenance_atoms: 3,
            liquidation_remainder: None, bankruptcy_ticks: None,
        };
        let mut slow = frame(0, 1, 2, 2);
        slow.positions.push(position);
        roster.account(slow, now);
        assert!(roster.evaluate_mark(MarkFrame { sequence: 2, ..mark }, later - Duration::from_millis(1), ttl).isolated.is_empty());
        assert!(roster.complete(Sweep { owner: 0, epoch: 1, first: 2, end: 3 }, later).is_empty());
        let mut next = frame(0, 1, 4, 2);
        next.positions.push(position);
        roster.account(next, later);
        let recovered = roster.complete(Sweep { owner: 0, epoch: 1, first: 4, end: 5 }, later);
        assert_eq!(recovered[&symbol].1.isolated, vec![2]);
    }

    #[test]
    fn mark_recovery_rechecks_the_same_price_and_old_quotes_do_not_replace_it() {
        use crate::{MarginMode, Position, PositionSide};
        let now = Instant::now();
        let ttl = Duration::from_millis(500);
        let mut roster = Roster::new(1).with_mark_boundaries();
        let symbol = [1; 16];
        let mut account = frame(0, 2, 1, 2);
        account.positions.push(Position {
            symbol, mode: MarginMode::Isolated { collateral_atoms: 10 }, side: PositionSide::Long,
            qty_lots: 1, entry_ticks: 100, cost_atoms: Some(100), initial_margin_atoms: Some(10),
            notional_scale: 1_000_000, mark_ticks: Some(100), maintenance_atoms: 3,
            liquidation_remainder: None, bankruptcy_ticks: None,
        });
        roster.account(account, now);
        roster.complete(Sweep { owner: 0, epoch: 2, first: 1, end: 2 }, now);
        let quote = |epoch, sequence, price_ticks| MarkFrame { owner: 0, epoch, sequence, symbol, price_ticks };
        assert!(roster.evaluate_mark(quote(1, 100, Some(90)), now, ttl).isolated.is_empty());
        assert_eq!(roster.evaluate_mark(quote(2, 1, Some(90)), now, ttl).isolated, vec![2]);
        assert!(roster.evaluate_mark(quote(2, 2, Some(90)), now, ttl).isolated.is_empty());
        assert!(roster.evaluate_mark(quote(2, 3, None), now, ttl).isolated.is_empty());
        assert!(roster.evaluate_mark(quote(2, 2, Some(90)), now, ttl).isolated.is_empty());
        assert_eq!(roster.evaluate_mark(quote(2, 4, Some(90)), now, ttl).isolated, vec![2]);
        assert!(roster.evaluate_mark(MarkFrame { symbol: [0; 16], ..quote(2, 5, None) }, now, ttl).isolated.is_empty());
        assert!(roster.evaluate_mark(quote(2, 4, Some(90)), now, ttl).isolated.is_empty());
        assert_eq!(roster.evaluate_mark(quote(2, 6, Some(90)), now, ttl).isolated, vec![2]);
        let mut second = frame(0, 2, 3, 4);
        let original = &roster.owners[0].complete.as_ref().unwrap().1[&2].positions[0];
        second.positions.push(Position { mark_ticks: None, ..*original });
        roster.account(second, now);
        let arrivals = roster.complete(Sweep { owner: 0, epoch: 2, first: 3, end: 4 }, now);
        assert_eq!(arrivals[&symbol].1.isolated, vec![4]);
        assert!(roster.evaluate_mark(quote(2, 7, Some(80)), now + ttl, ttl).isolated.is_empty());
        let mut unchanged = frame(0, 2, 5, 4);
        unchanged.positions.push(*roster.owners[0].complete.as_ref().unwrap().1[&4].positions.first().unwrap());
        roster.account(unchanged, now + ttl);
        let resumed = roster.complete(Sweep { owner: 0, epoch: 2, first: 5, end: 6 }, now + ttl);
        assert_eq!(resumed[&symbol].1.isolated, vec![4]);
    }

}
