//! Money is conserved when an ADL pair closes at one settlement price, and the cross-margin price
//! brings the bankrupt account to zero. Plain examples plus a small deterministic sweep.
use lightning_domain::risk::calc::{adl_close_amounts, cross_bankruptcy_ticks, AdlCloseAmounts, AdlCloseInput};
use lightning_domain::risk::PositionSide;

const SCALE: i64 = 1_000_000;

fn leg(side: PositionSide, lots: i64, cost: i64, margin: i64, close: i64, price: i64, cash: i64, used: i64, isolated: bool, protected: Option<i64>) -> AdlCloseInput {
    AdlCloseInput { side, position_lots: lots, cost_atoms: cost, initial_margin_atoms: margin, close_lots: close,
        price_ticks: price, notional_scale: SCALE, cash_atoms: cash, used_margin_atoms: used, isolated,
        protected_cash_on_final_cross: protected }
}

/// Value of the closed lots at the settlement price: what the account's equity held in them just before.
fn value_before(input: &AdlCloseInput, amounts: &AdlCloseAmounts) -> i128 {
    i128::from(amounts.realized_pnl_atoms) + i128::from(input.cash_atoms)
}

/// Equity after: the cash only, the closed lots hold nothing any more.
fn value_after(input: &AdlCloseInput, amounts: &AdlCloseAmounts) -> i128 {
    i128::from(input.cash_atoms) + i128::from(amounts.cash_delta_atoms)
}

/// Sum over both accounts and the insurance fund (a negative `insurance_delta_atoms` is the fund paying)
/// before and after the pair closes at the settlement price.
fn assert_conserved(bankrupt: &AdlCloseInput, counterparty: &AdlCloseInput) -> (AdlCloseAmounts, AdlCloseAmounts) {
    let b = adl_close_amounts(*bankrupt).expect("bankrupt leg");
    let c = adl_close_amounts(*counterparty).expect("counterparty leg");
    let before = value_before(bankrupt, &b) + value_before(counterparty, &c);
    let after = value_after(bankrupt, &b) + value_after(counterparty, &c) + i128::from(b.insurance_delta_atoms) + i128::from(c.insurance_delta_atoms);
    assert_eq!(before, after, "bankrupt {b:?} counterparty {c:?}");
    // Both legs close the same lots at the same price, so they trade the same notional:
    // long realized + cost = notional, short cost - realized = notional.
    let notional = |input: &AdlCloseInput, a: &AdlCloseAmounts| match input.side {
        PositionSide::Long => i128::from(a.realized_pnl_atoms) + i128::from(a.cost_reduction_atoms),
        PositionSide::Short => i128::from(a.cost_reduction_atoms) - i128::from(a.realized_pnl_atoms),
    };
    assert_eq!(notional(bankrupt, &b), notional(counterparty, &c), "the two legs trade different notional");
    assert!(b.margin_release_atoms <= bankrupt.used_margin_atoms && c.margin_release_atoms <= counterparty.used_margin_atoms);
    (b, c)
}

#[test]
fn a_cross_long_bankruptcy_against_a_short_counterparty_conserves_money() {
    // Bankrupt long, 1000 lots bought at 100, closed at 90 (a loss of 100 000 per 1000 lots at this scale).
    let bankrupt = leg(PositionSide::Long, 1000, 100_000_000, 10_000_000, 1000, 90_000, 4_000_000, 10_000_000, false, Some(0));
    let counterparty = leg(PositionSide::Short, 1000, 95_000_000, 9_500_000, 1000, 90_000, 50_000_000, 9_500_000, false, None);
    let (b, c) = assert_conserved(&bankrupt, &counterparty);
    assert!(b.insurance_delta_atoms < 0, "the fund covers what the bankrupt account cannot");
    assert_eq!(c.insurance_delta_atoms, 0);
}

#[test]
fn a_cross_short_bankruptcy_against_a_long_counterparty_conserves_money() {
    let bankrupt = leg(PositionSide::Short, 2000, 200_000_000, 20_000_000, 2000, 108_000, 3_000_000, 20_000_000, false, Some(0));
    let counterparty = leg(PositionSide::Long, 2000, 190_000_000, 19_000_000, 2000, 108_000, 80_000_000, 19_000_000, false, None);
    assert_conserved(&bankrupt, &counterparty);
}

#[test]
fn isolated_and_partial_closes_conserve_money() {
    let bankrupt = leg(PositionSide::Long, 3000, 300_000_000, 30_000_000, 1200, 91_000, 0, 30_000_000, true, None);
    let counterparty = leg(PositionSide::Short, 1500, 140_000_000, 14_000_000, 1200, 91_000, 20_000_000, 14_000_000, true, None);
    assert_conserved(&bankrupt, &counterparty);
    let partial_cross = leg(PositionSide::Long, 3000, 300_000_000, 30_000_000, 1200, 91_000, 5_000_000, 30_000_000, false, Some(0));
    assert_conserved(&partial_cross, &counterparty);
}

#[test]
fn a_sweep_of_pairs_conserves_money() {
    let mut state = 12345u64;
    let mut next = |n: u64| { state ^= state << 13; state ^= state >> 7; state ^= state << 17; state % n };
    let mut checked = 0;
    for _ in 0..4000 {
        let lots = 1 + next(5000) as i64;
        let close = 1 + next(lots as u64) as i64;
        let price = 50_000 + next(100_000) as i64;
        let (b_side, c_side) = if next(2) == 0 { (PositionSide::Long, PositionSide::Short) } else { (PositionSide::Short, PositionSide::Long) };
        let make = |side, isolated: bool, next: &mut dyn FnMut(u64) -> u64, protected: bool| {
            let position_lots = if side == b_side { lots } else { close + next(3000) as i64 };
            let entry = 50_000 + next(100_000) as i64;
            let cost = entry * position_lots; // scale 1e6 and 1e6 atoms per cent keep this exact enough for the sweep
            let used = cost / 10;
            leg(side, position_lots, cost, used, close, price, next(50_000_000) as i64, used, isolated, protected.then_some(0))
        };
        let isolated = next(2) == 0;
        let bankrupt = make(b_side, isolated, &mut next, true);
        let counterparty = make(c_side, next(2) == 0, &mut next, false);
        if adl_close_amounts(bankrupt).is_some() && adl_close_amounts(counterparty).is_some() {
            assert_conserved(&bankrupt, &counterparty);
            checked += 1;
        }
    }
    assert!(checked > 1000, "only {checked} valid pairs; the sweep does not cover enough");
}

#[test]
fn the_cross_bankruptcy_price_brings_the_whole_account_to_zero() {
    // Account cash 5 000 000; the target long (1000 lots, cost 100 000 000) and other legs worth -2 000 000 at the mark.
    // equity_outside = cash + other legs' PnL = 3 000 000.
    for (side, equity_outside) in [(PositionSide::Long, 3_000_000i128), (PositionSide::Short, 3_000_000), (PositionSide::Long, -1_000_000), (PositionSide::Short, 800_000)] {
        let (lots, cost) = (1000i64, 100_000_000i64);
        let price = cross_bankruptcy_ticks(side, cost, lots, SCALE, equity_outside).expect("a price exists");
        // Closing the target leg at that price realizes exactly what makes the account equity zero, within one tick.
        let notional = i128::from(lightning_domain::risk::calc::checked_notional_atoms(price, lots, SCALE).unwrap());
        let realized = match side { PositionSide::Long => notional - i128::from(cost), PositionSide::Short => i128::from(cost) - notional };
        let equity_after = equity_outside + realized;
        let one_tick = i128::from(lightning_domain::risk::calc::checked_notional_atoms(1, lots, SCALE).unwrap());
        assert!((0..=one_tick).contains(&equity_after), "{side:?} outside {equity_outside}: equity after {equity_after}, one tick {one_tick}");
    }
}
