use crate::adl::{AdlIndex, Pair, propose};
use crate::cross_index::CrossIndex;
use crate::isolated_index::IsolatedIndex;
use crate::{MarginMode, Position, needs_liquidation};
use lightning_domain::risk::{RiskStatus, assessment::AccountAssessment};
use crate::wire::{AccountFrame, MarkFrame};
use std::collections::BTreeMap;
use std::time::Instant;

type Accounts = BTreeMap<i64, AccountFrame>;
type Marks = BTreeMap<[u8; 16], (MarkFrame, Instant)>;

#[derive(Default)]
pub struct MarkEvaluation {
    pub isolated: Vec<i64>,
    pub cross: Vec<(i64, RiskStatus)>,
}

fn evaluate_cross(
    index: &mut CrossIndex, account: &AccountFrame, marks: &Marks,
) -> Option<RiskStatus> {
    index.update(account.user_id, account.cash_atoms, &account.positions, |symbol| {
        let &(mark, _) = marks.get(symbol)?;
        if mark.epoch != account.owner_epoch {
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
    complete: Option<(Instant, Accounts, AdlIndex)>,
    isolated: IsolatedIndex,
    cross: CrossIndex,
    mark_epoch: u64,
    mark_sequence: u64,
    unprocessed_marks: std::collections::BTreeSet<[u8; 16]>,
    marks: Marks,
}

/// The account state of every configured owner: loaded once from the database baseline, then
/// changed one account at a time as the OMS's events arrive.
pub struct Roster {
    owners: Vec<Owner>,
    index_mark_boundaries: bool,
    track_adl: bool,
    require_adl_plan: bool,
}

impl Roster {
    pub fn feed_frame(&self, owner: u16, symbol: [u8; 16], price_ticks: Option<i64>) -> Option<MarkFrame> {
        let state = self.owners.get(usize::from(owner))?;
        if state.epoch == 0 { return None; }
        Some(MarkFrame { owner, epoch: state.epoch, sequence: state.mark_sequence + 1, symbol, price_ticks })
    }

    /// ADL's ranks must use the same direct quote set as liquidation, even
    /// if another owner's complete account sweep arrived before a price move.
    pub fn refresh_adl_marks(&mut self, price: impl Fn(&[u8; 16]) -> Option<i64>) {
        for state in &mut self.owners {
            let Some((_, accounts, index)) = state.complete.as_mut() else { continue };
            for account in accounts.values_mut() {
                if account.positions.iter().all(|p| p.mark_ticks == price(&p.symbol)) {
                    continue;
                }
                index.remove(account);
                for position in &mut account.positions {
                    position.mark_ticks = price(&position.symbol);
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

    /// Install an owner's accounts from the database baseline. Nothing is judged here: the first
    /// quote of each symbol evaluates every holder, as after any gap in quotes.
    pub fn load(&mut self, owner: u16, epoch: u64, accounts: impl IntoIterator<Item = AccountFrame>, now: Instant) {
        let Some(state) = self.owners.get_mut(usize::from(owner)) else { return };
        let accounts: Accounts = accounts.into_iter().map(|account| (account.user_id, account)).collect();
        state.epoch = epoch;
        state.isolated = IsolatedIndex::default();
        state.cross = CrossIndex::default();
        state.unprocessed_marks.clear();
        let mut index = AdlIndex::default();
        if self.track_adl {
            index.update(&Accounts::new(), &accounts);
        }
        if self.index_mark_boundaries {
            for (uid, account) in &accounts {
                state.cross.update(*uid, account.cash_atoms, &account.positions, |_| None);
                for position in &account.positions {
                    state.isolated.replace(*uid, None, Some(position));
                }
                state.unprocessed_marks.extend(account.positions.iter().map(|p| p.symbol));
            }
        }
        state.complete = Some((now, accounts, index));
    }

    /// One account changed (its complete new state). Returns the price boundaries it crossed
    /// against the quotes already held, grouped by symbol like a mark evaluation.
    pub fn update(&mut self, frame: AccountFrame) -> BTreeMap<[u8; 16], (MarkFrame, MarkEvaluation)> {
        let mut crossings = BTreeMap::<_, (MarkFrame, MarkEvaluation)>::new();
        let Some(owner) = self.owners.get_mut(usize::from(frame.owner)) else { return crossings };
        let Some((_, accounts, index)) = owner.complete.as_mut() else { return crossings };
        let uid = frame.user_id;
        let previous = accounts.remove(&uid);
        if self.track_adl {
            if let Some(old) = &previous {
                index.remove(old);
            }
            index.insert(&frame);
        }
        if self.index_mark_boundaries {
            if let Some(old) = &previous {
                for position in &old.positions {
                    if !frame.positions.iter().any(|p| p.symbol == position.symbol && p.mode.kind() == position.mode.kind()) {
                        owner.isolated.remove(uid, position);
                    }
                }
            }
            if previous.as_ref().is_none_or(|old| !same_cross_inputs(old, &frame)) {
                if let Some(status) = evaluate_cross(&mut owner.cross, &frame, &owner.marks) {
                    let quote = frame.positions.iter().filter(|p| p.mode == crate::MarginMode::Cross)
                        .filter_map(|p| owner.marks.get(&p.symbol))
                        .max_by_key(|(_, received)| *received);
                    if let Some(&(mark, _)) = quote {
                        crossings.entry(mark.symbol).or_insert_with(|| (mark, MarkEvaluation::default()))
                            .1.cross.push((uid, status));
                    }
                }
            }
            for position in &frame.positions {
                let old = previous.as_ref().and_then(|a| a.positions.iter().find(|p| p.symbol == position.symbol && p.mode.kind() == position.mode.kind()));
                if !owner.isolated.replace(uid, old, Some(position)) {
                    continue;
                }
                if let Some(&(mark, _)) = owner.marks.get(&position.symbol) {
                    if !owner.unprocessed_marks.contains(&position.symbol)
                        && mark.epoch == owner.epoch
                        && mark.price_ticks.is_some_and(|price| IsolatedIndex::breached(position, price))
                    {
                        crossings.entry(position.symbol).or_insert_with(|| (mark, MarkEvaluation::default())).1.isolated.push(uid);
                    }
                }
            }
        }
        accounts.insert(uid, frame);
        crossings
    }

    pub fn evaluate_mark(&mut self, frame: MarkFrame, now: Instant) -> MarkEvaluation {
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
            Some((prev, _)) => prev.price_ticks,
            _ => None,
        };
        owner.marks.insert(frame.symbol, (frame, now));
        let ready = frame.epoch == owner.epoch && owner.complete.is_some();
        if !ready {
            owner.unprocessed_marks.insert(frame.symbol);
            return MarkEvaluation::default();
        }
        let previous = if owner.unprocessed_marks.remove(&frame.symbol) { None } else { previous };
        let Some(mark) = frame.price_ticks else { return MarkEvaluation::default() };
        let Some((_, accounts, _)) = owner.complete.as_ref() else { return MarkEvaluation::default() };
        let cross = owner.cross.affected(frame.symbol, mark, previous.is_none()).into_iter().filter_map(|uid| {
            evaluate_cross(&mut owner.cross, accounts.get(&uid)?, &owner.marks)
                .map(|status| (uid, status))
        }).collect();
        MarkEvaluation { isolated: owner.isolated.crossed(frame.symbol, previous, mark), cross }
    }

    pub fn liquidate_on_mark(
        &mut self, frame: MarkFrame, now: Instant,
        visit: impl FnMut(&AccountFrame, &Position, RiskStatus),
    ) {
        let evaluated = self.evaluate_mark(frame, now);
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
            let Some(position) = account.positions.iter().find(|p| p.symbol == frame.symbol && matches!(p.mode, MarginMode::Isolated { .. })) else { continue };
            let MarginMode::Isolated { collateral_atoms } = position.mode else { continue };
            let marked = Position { mark_ticks: frame.price_ticks, ..*position };
            let Some(pnl) = marked.unrealized_pnl() else { continue };
            let status = AccountAssessment::new(0).add_isolated(collateral_atoms, pnl, position.maintenance_atoms);
            if needs_liquidation(status) {
                visit(account, position, status);
            }
        }
    }

    /// Every owner's baseline is loaded.
    pub fn loaded(&self) -> bool {
        self.owners.iter().all(|owner| owner.complete.is_some())
    }

    pub fn ready(&self) -> Option<(Vec<Pair>, impl Iterator<Item = &AccountFrame>)> {
        if !self.loaded() { return None; }
        let sweeps: Vec<_> = self.owners.iter().filter_map(|owner|
            owner.complete.as_ref().map(|(_, accounts, index)| (accounts, index))).collect();
        let pairs = propose(&sweeps, self.require_adl_plan, true);
        let sources = sweeps.into_iter().flat_map(|(accounts, index)|
            index.sources.iter().filter_map(|uid| accounts.get(uid)));
        Some((pairs, sources))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MarginMode, Position, PositionSide};

    fn frame(owner: u16, user_id: i64) -> AccountFrame {
        AccountFrame {
            owner, owner_epoch: crate::baseline::BASELINE_EPOCH, sequence: 0, user_id, trading_account_no: 0,
            account_version: 1, cash_atoms: 100, used_margin_atoms: None, positions: vec![],
        }
    }

    fn mark(owner: u16, sequence: u64, symbol: [u8; 16], price_ticks: Option<i64>) -> MarkFrame {
        MarkFrame { owner, epoch: crate::baseline::BASELINE_EPOCH, sequence, symbol, price_ticks }
    }

    fn long(symbol: [u8; 16], mode: MarginMode, maintenance: i64) -> Position {
        Position {
            symbol, mode, side: PositionSide::Long, qty_lots: 1, entry_ticks: 100, cost_atoms: Some(100),
            initial_margin_atoms: Some(10), notional_scale: 1_000_000, mark_ticks: Some(100),
            maintenance_atoms: maintenance, liquidation_remainder: None, bankruptcy_ticks: None,
        }
    }

    #[test]
    fn adl_is_ready_only_once_every_owner_is_loaded_and_follows_updates() {
        let now = Instant::now();
        let mut roster = Roster::new(2);
        let with_remainder = |owner, user_id| {
            let mut account = frame(owner, user_id);
            account.positions.push(Position {
                liquidation_remainder: Some(lightning_domain::risk::LiquidationRemainder { order_id: 9, qty_lots: 1 }),
                ..long([1; 16], MarginMode::Cross, 10)
            });
            account
        };
        roster.load(0, crate::baseline::BASELINE_EPOCH, [with_remainder(0, 2)], now);
        assert!(roster.ready().is_none(), "owner 1 has no baseline yet");
        roster.load(1, crate::baseline::BASELINE_EPOCH, [], now);
        assert_eq!(roster.ready().unwrap().1.count(), 1, "the account with an unfilled IOC is an ADL source");

        roster.update(with_remainder(1, 3));
        assert_eq!(roster.ready().unwrap().1.count(), 2);
        let mut settled = frame(1, 3);
        settled.positions.push(long([1; 16], MarginMode::Cross, 10));
        roster.update(settled);
        assert_eq!(roster.ready().unwrap().1.count(), 1, "the remainder is gone, so is the source");
    }

    #[test]
    fn a_cross_account_already_underwater_at_start_is_found_by_the_first_quote() {
        let now = Instant::now();
        let mut roster = Roster::new(1).with_mark_boundaries();
        let symbol = [1; 16];
        let mut account = frame(0, 4);
        account.cash_atoms = 20;
        account.positions.push(long(symbol, MarginMode::Cross, 10));
        roster.load(0, crate::baseline::BASELINE_EPOCH, [account], now);
        let first = roster.feed_frame(0, symbol, Some(85)).unwrap();
        assert_eq!(roster.evaluate_mark(first, now).cross, vec![(4, RiskStatus::LiquidationPending)]);
    }

    #[test]
    fn account_update_reports_cross_breach_and_same_price_top_up() {
        let now = Instant::now();
        let mut roster = Roster::new(1).with_mark_boundaries();
        let symbol = [1; 16];
        roster.load(0, crate::baseline::BASELINE_EPOCH, [], now);
        assert!(roster.evaluate_mark(mark(0, 1, symbol, Some(100)), now).cross.is_empty());
        let account = |cash| {
            let mut account = frame(0, 4);
            account.cash_atoms = cash;
            account.positions.push(long(symbol, MarginMode::Cross, 10));
            account
        };
        roster.update(account(20));
        let moved = roster.evaluate_mark(mark(0, 2, symbol, Some(85)), now);
        assert_eq!(moved.cross, vec![(4, RiskStatus::LiquidationPending)]);

        let recovered = roster.update(account(35));
        assert_eq!(recovered[&symbol].1.cross, vec![(4, RiskStatus::Normal)]);
    }

    #[test]
    fn dual_margin_mark_targets_each_breached_leg() {
        let now = Instant::now();
        let btc = [1; 16];
        for (cash, collateral, cross, isolated) in [
            (100, 6, false, true), (31, 20, true, false), (17, 6, true, true),
        ] {
            let mut roster = Roster::new(1).with_mark_boundaries();
            let mut account = frame(0, 2);
            account.cash_atoms = cash;
            account.positions.extend([long(btc, MarginMode::Cross, 4),
                long(btc, MarginMode::Isolated { collateral_atoms: collateral }, 4)]);
            roster.load(0, crate::baseline::BASELINE_EPOCH, [account], now);
            let mut hits = Vec::new();
            for (sequence, price) in [(1, 100), (2, 90)] {
                roster.liquidate_on_mark(mark(0, sequence, btc, Some(price)), now,
                    |_, p, _| hits.push(p.mode == MarginMode::Cross));
            }
            assert_eq!(hits.contains(&true), cross);
            assert_eq!(hits.contains(&false), isolated);
            assert_eq!(hits.len(), cross as usize + isolated as usize);
        }
    }

    #[test]
    fn mark_turns_only_triggered_scopes_into_liquidation_commands() {
        use crate::command::LiquidationCommand;
        let now = Instant::now();
        let (btc, eth) = ([1; 16], [2; 16]);
        let mut roster = Roster::new(1).with_mark_boundaries();
        let mut first = frame(0, 2);
        first.positions.push(long(btc, MarginMode::Isolated { collateral_atoms: 6 }, 4));
        let mut second = frame(0, 4);
        second.positions.push(long(btc, MarginMode::Isolated { collateral_atoms: 11 }, 4));
        let mut cross = frame(0, 6);
        cross.cash_atoms = 16;
        cross.positions.extend([long(btc, MarginMode::Cross, 4), long(eth, MarginMode::Cross, 4)]);
        let mut portfolio = frame(0, 8);
        portfolio.positions.extend([long(btc, MarginMode::Isolated { collateral_atoms: 6 }, 4),
            long(eth, MarginMode::Portfolio, 4)]);
        roster.load(0, crate::baseline::BASELINE_EPOCH, [first, second, cross, portfolio], now);

        let evaluate = |roster: &mut Roster, sequence, symbol, price_ticks| {
            let mut output = Vec::new();
            roster.liquidate_on_mark(mark(0, sequence, symbol, price_ticks), now, |account, position, status| {
                output.push((LiquidationCommand::new(account, position, 2), status));
            });
            output
        };
        assert!(evaluate(&mut roster, 1, btc, Some(100)).is_empty());
        let first_move = evaluate(&mut roster, 2, btc, Some(90));
        let ids = |v: &[(LiquidationCommand, RiskStatus)]| v.iter().map(|(c, s)| (c.user_id, c.symbol, *s)).collect::<Vec<_>>();
        assert_eq!(ids(&first_move), [(4, btc, RiskStatus::LiquidationPending), (2, btc, RiskStatus::Bankruptcy)]);
        let recovery = evaluate(&mut roster, 3, eth, Some(100));
        assert_eq!(ids(&recovery), [(6, btc, RiskStatus::LiquidationPending), (6, eth, RiskStatus::LiquidationPending)]);
        assert!(evaluate(&mut roster, 2, btc, Some(50)).is_empty(), "an old sequence is ignored");
        let after_gap = evaluate(&mut roster, 5, btc, Some(75));
        assert!(after_gap.iter().all(|(command, _)| command.user_id != 6));
        assert_eq!(evaluate(&mut roster, 6, eth, Some(100)).len(), 2);
    }

    #[test]
    fn a_new_isolated_position_that_breaches_the_held_quote_is_reported_on_update() {
        let now = Instant::now();
        let mut roster = Roster::new(1).with_mark_boundaries();
        let symbol = [1; 16];
        roster.load(0, crate::baseline::BASELINE_EPOCH, [], now);
        assert!(roster.evaluate_mark(mark(0, 1, symbol, Some(85)), now).isolated.is_empty());
        let mut arrival = frame(0, 2);
        arrival.positions.push(Position { maintenance_atoms: 3, ..long(symbol, MarginMode::Isolated { collateral_atoms: 10 }, 3) });
        let crossed = roster.update(arrival);
        assert_eq!(crossed[&symbol].1.isolated, vec![2]);
    }

    #[test]
    fn mark_recovery_rechecks_the_same_price_and_old_quotes_do_not_replace_it() {
        let now = Instant::now();
        let mut roster = Roster::new(1).with_mark_boundaries();
        let symbol = [1; 16];
        let mut account = frame(0, 2);
        account.positions.push(long(symbol, MarginMode::Isolated { collateral_atoms: 10 }, 3));
        roster.load(0, crate::baseline::BASELINE_EPOCH, [account], now);
        let quote = |sequence, price_ticks| mark(0, sequence, symbol, price_ticks);
        assert_eq!(roster.evaluate_mark(quote(1, Some(90)), now).isolated, vec![2]);
        assert!(roster.evaluate_mark(quote(2, Some(90)), now).isolated.is_empty());
        assert!(roster.evaluate_mark(quote(3, None), now).isolated.is_empty());
        assert!(roster.evaluate_mark(quote(2, Some(90)), now).isolated.is_empty());
        assert_eq!(roster.evaluate_mark(quote(4, Some(90)), now).isolated, vec![2]);
        assert!(roster.evaluate_mark(MarkFrame { symbol: [0; 16], ..quote(5, None) }, now).isolated.is_empty());
        assert!(roster.evaluate_mark(quote(4, Some(90)), now).isolated.is_empty());
        assert_eq!(roster.evaluate_mark(quote(6, Some(90)), now).isolated, vec![2]);
    }
}
