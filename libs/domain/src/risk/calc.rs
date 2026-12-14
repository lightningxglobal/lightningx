use super::types::PositionSide;

/// Money flows through the risk engine in ATOMS (1e-8 USDT) — the same
/// unit as the ledger, the persist frames and schema 022 (decision
/// S2.2). `notional_scale` keeps its historical meaning ("divide
/// ticks×lots to get cents"), so landing in atoms multiplies by the
/// 1e6 atoms-per-cent factor; intermediates are i128, making overflow
/// arithmetically impossible for any representable position
/// (max |ticks×lots×1e6| ≪ i128::MAX).
const ATOMS_PER_CENT: i128 = 1_000_000;

pub fn calc_notional_atoms(price_ticks: i64, qty_lots: i64, notional_scale: i64) -> i64 {
    ((price_ticks as i128 * qty_lots as i128 * ATOMS_PER_CENT) / notional_scale as i128) as i64
}

/// Exact notional using the exchange's fixed-point tick and lot conversion.
pub fn checked_notional_atoms(price_ticks: i64, qty_lots: i64, notional_scale: i64) -> Option<i64> {
    if price_ticks <= 0 || qty_lots <= 0 || notional_scale <= 0 {
        return None;
    }
    let atoms = i128::from(price_ticks).checked_mul(i128::from(qty_lots))?
        .checked_mul(ATOMS_PER_CENT)? / i128::from(notional_scale);
    i64::try_from(atoms).ok()
}

/// Tick at which the target cross leg makes the entire cross account break even.
/// Other-leg PnL and cash, less isolated collateral, are already in equity_outside.
pub fn cross_bankruptcy_ticks(
    side: PositionSide,
    cost_atoms: i64,
    qty_lots: i64,
    notional_scale: i64,
    equity_outside: i128,
) -> Option<i64> {
    if cost_atoms <= 0 || qty_lots <= 0 || notional_scale <= 0 {
        return None;
    }
    let cost = i128::from(cost_atoms);
    let target = match side {
        PositionSide::Long => cost.checked_sub(equity_outside)?,
        PositionSide::Short => cost.checked_add(equity_outside)?,
    };
    if target < 0 {
        return None;
    }
    let scale = i128::from(notional_scale);
    let coefficient = i128::from(qty_lots).checked_mul(ATOMS_PER_CENT)?;
    let price = match side {
        PositionSide::Long => {
            let scaled = target.checked_mul(scale)?;
            scaled / coefficient + i128::from(scaled % coefficient != 0)
        }
        PositionSide::Short => target.checked_add(1)?.checked_mul(scale)?.checked_sub(1)? / coefficient,
    };
    let price = i64::try_from(price).ok()?;
    checked_notional_atoms(price, qty_lots, notional_scale)?;
    Some(price)
}

pub fn calc_initial_margin_atoms(notional_atoms: i64, leverage: u8) -> i64 {
    if leverage == 0 || notional_atoms <= 0 {
        return 0;
    }
    let leverage = leverage as i128;
    ((notional_atoms as i128 + leverage - 1) / leverage) as i64
}

pub fn calc_maintenance_margin_atoms(notional_atoms: i64, rate_bps: i64) -> i64 {
    ((notional_atoms as i128 * rate_bps as i128) / 10_000) as i64
}

pub fn calc_liquidation_price_ticks(
    entry_ticks: i64,
    leverage: u8,
    maintenance_rate_bps: i64,
    side: PositionSide,
) -> i64 {
    if leverage == 0 {
        return 0;
    }
    let lev = leverage as i128;
    let entry = entry_ticks as i128;
    let rate = maintenance_rate_bps as i128;
    let denom = lev * 10_000;
    match side {
        PositionSide::Long => {
            let numer = entry * (lev * 10_000 - 10_000 + rate);
            (numer / denom) as i64
        }
        PositionSide::Short => {
            let numer = entry * (lev * 10_000 + 10_000 - rate);
            (numer / denom) as i64
        }
    }
}

pub fn calc_bankruptcy_price_ticks(entry_ticks: i64, leverage: u8, side: PositionSide) -> i64 {
    let lev = leverage as i128;
    let entry = entry_ticks as i128;
    match side {
        PositionSide::Long => ((entry * (lev - 1)) / lev) as i64,
        PositionSide::Short => ((entry * (lev + 1)) / lev) as i64,
    }
}

pub fn calc_unrealized_pnl_atoms(
    side: PositionSide,
    qty_lots: i64,
    entry_price_ticks: i64,
    mark_price_ticks: i64,
    notional_scale: i64,
) -> i64 {
    let diff = match side {
        PositionSide::Long => mark_price_ticks - entry_price_ticks,
        PositionSide::Short => entry_price_ticks - mark_price_ticks,
    };
    ((diff as i128 * qty_lots as i128 * ATOMS_PER_CENT) / notional_scale as i128) as i64
}

/// Value an open position against the exact cost carried by the ledger.
pub fn pnl_from_cost_atoms(
    side: PositionSide,
    qty_lots: i64,
    cost_atoms: i64,
    mark_ticks: i64,
    notional_scale: i64,
) -> i64 {
    let marked = calc_notional_atoms(mark_ticks, qty_lots, notional_scale);
    match side {
        PositionSide::Long => marked - cost_atoms,
        PositionSide::Short => cost_atoms - marked,
    }
}

#[derive(Clone, Copy)]
pub struct AdlCloseInput {
    pub side: PositionSide,
    pub position_lots: i64,
    pub cost_atoms: i64,
    pub initial_margin_atoms: i64,
    pub close_lots: i64,
    pub price_ticks: i64,
    pub notional_scale: i64,
    pub cash_atoms: i64,
    pub used_margin_atoms: i64,
    pub isolated: bool,
    /// Collateral that stays protected after closing a bankrupt account's final cross leg.
    pub protected_cash_on_final_cross: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct AdlCloseAmounts {
    pub cost_reduction_atoms: i64,
    pub margin_release_atoms: i64,
    pub realized_pnl_atoms: i64,
    pub cash_delta_atoms: i64,
    pub insurance_delta_atoms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct SettlementPlan {
    pub price_ticks: i64,
    pub bankrupt: AdlCloseAmounts,
    pub counterparty: AdlCloseAmounts,
}

/// Prepare the exact accounting changes for a single ADL leg without updating an account.
pub fn adl_close_amounts(input: AdlCloseInput) -> Option<AdlCloseAmounts> {
    if input.close_lots <= 0 || input.close_lots > input.position_lots
        || input.price_ticks <= 0 || input.notional_scale <= 0 || input.cost_atoms < 0
        || !(0..=input.used_margin_atoms).contains(&input.initial_margin_atoms)
        || input.protected_cash_on_final_cross.is_some_and(|protected| protected < 0)
    {
        return None;
    }
    let lots = i128::from(input.close_lots);
    let position_lots = i128::from(input.position_lots);
    let cost = i128::from(input.cost_atoms) * lots / position_lots;
    let collateral = i128::from(input.initial_margin_atoms);
    let mut released = collateral * lots / position_lots;
    let notional = i128::from(checked_notional_atoms(input.price_ticks, input.close_lots, input.notional_scale)?);
    let realized = match input.side {
        PositionSide::Long => notional - cost,
        PositionSide::Short => cost - notional,
    };
    let insurance = if input.isolated {
        // A partial close can use the remaining collateral on this leg.
        released += (-realized - released).clamp(0, collateral - released);
        (released + realized).min(0)
    } else if input.close_lots == input.position_lots {
        input.protected_cash_on_final_cross.map_or(0, |protected|
            (i128::from(input.cash_atoms) + realized - i128::from(protected)).min(0))
    } else {
        0
    };
    let cash_delta = i64::try_from(realized - insurance).ok()?;
    input.cash_atoms.checked_add(cash_delta)?;
    Some(AdlCloseAmounts {
        cost_reduction_atoms: i64::try_from(cost).ok()?,
        margin_release_atoms: i64::try_from(released).ok()?,
        realized_pnl_atoms: i64::try_from(realized).ok()?,
        cash_delta_atoms: cash_delta,
        insurance_delta_atoms: i64::try_from(insurance).ok()?,
    })
}

#[cfg(test)]
mod adl_amount_tests {
    #[test]
    fn cross_bankruptcy_tick_inverts_the_integer_notional() {
        use super::{cross_bankruptcy_ticks, PositionSide};
        assert_eq!(cross_bankruptcy_ticks(PositionSide::Short, 11, 1, 2_000_000, -10), Some(3));
        assert_eq!(cross_bankruptcy_ticks(PositionSide::Short, 11, 1, 1_000_000, -12), None);
        assert_eq!(cross_bankruptcy_ticks(PositionSide::Long, 11, 3, 1_000_000, 1), Some(4));
    }
    use super::*;

    #[test]
    fn adl_apportions_cost_and_margin_and_only_pays_the_eligible_deficit() {
        let cross = AdlCloseInput {
            side: PositionSide::Long, position_lots: 3, cost_atoms: 301,
            initial_margin_atoms: 31, close_lots: 2, price_ticks: 90, notional_scale: 1_000_000,
            cash_atoms: 2, used_margin_atoms: 41, isolated: false, protected_cash_on_final_cross: Some(10),
        };
        assert_eq!(adl_close_amounts(cross), Some(AdlCloseAmounts {
            cost_reduction_atoms: 200, margin_release_atoms: 20, realized_pnl_atoms: -20,
            cash_delta_atoms: -20, insurance_delta_atoms: 0,
        }));
        let full = AdlCloseInput { close_lots: 3, ..cross };
        assert_eq!(adl_close_amounts(full), Some(AdlCloseAmounts {
            cost_reduction_atoms: 301, margin_release_atoms: 31, realized_pnl_atoms: -31,
            cash_delta_atoms: 8, insurance_delta_atoms: -39,
        }));
        assert_eq!(adl_close_amounts(AdlCloseInput { protected_cash_on_final_cross: None, ..full })
            .unwrap().insurance_delta_atoms, 0);

        let isolated = AdlCloseInput {
            position_lots: 4, cost_atoms: 400, initial_margin_atoms: 20, close_lots: 1, price_ticks: 75,
            cash_atoms: 1_000, isolated: true, protected_cash_on_final_cross: None, ..cross
        };
        assert_eq!(adl_close_amounts(isolated), Some(AdlCloseAmounts {
            cost_reduction_atoms: 100, margin_release_atoms: 20, realized_pnl_atoms: -25,
            cash_delta_atoms: -20, insurance_delta_atoms: -5,
        }));
        assert!(adl_close_amounts(AdlCloseInput { price_ticks: i64::MAX, notional_scale: 1, ..isolated }).is_none());
    }

    #[test]
    fn adl_plan_matches_oms_preview_when_margin_times_lots_exceeds_i64() {
        use crate::risk::RiskEngine;
        use lightning_model::Side;

        let engine = RiskEngine::new();
        let user = 7;
        let symbol = [1; 16];
        let input = AdlCloseInput {
            side: PositionSide::Long, position_lots: 100_000_000, cost_atoms: 100_000_000_000,
            initial_margin_atoms: 1_000_000_000_000, close_lots: 10_000_000,
            price_ticks: 1_000, notional_scale: 1_000_000, cash_atoms: 5_000_000_000_000,
            used_margin_atoms: 1_000_000_000_000, isolated: false, protected_cash_on_final_cross: None,
        };
        engine.initialize_account(user, input.cash_atoms);
        engine.on_fill(user, symbol, Side::Buy, input.price_ticks, input.position_lots,
            input.initial_margin_atoms, input.notional_scale, 10, 50, 0);
        let planned = adl_close_amounts(input).unwrap();
        assert_eq!(planned.margin_release_atoms, 100_000_000_000);
        let preview = engine.preview_adl_close(user, symbol, input.side, input.close_lots,
            input.price_ticks, false, input.notional_scale, 50).unwrap();
        assert_eq!(input.used_margin_atoms - preview.used_margin_atoms, planned.margin_release_atoms);
        assert_eq!(preview.cash_atoms - input.cash_atoms, planned.cash_delta_atoms);
    }
}

/// S7.1 — fee on a fill: notional × rate_e6 / 1_000_000, atoms (D6: the
/// rate is in millionths). A negative rate (maker rebate) yields a
/// negative fee (a credit). i128 throughout, truncated toward zero.
pub fn fee_atoms_e6(notional_atoms: i64, rate_e6: i64) -> i64 {
    ((notional_atoms as i128 * rate_e6 as i128) / lightning_model::FEE_RATE_SCALE as i128) as i64
}

/// S6.1 — tiered liquidation: liquidate `tranche_bps` of the position
/// per round instead of the whole book at once; each partial close
/// resets the account to Normal and the next risk tick re-evaluates, so
/// rounds converge naturally. A残 tail smaller than 20% of the original
/// is folded into the tranche (a dust position isn't worth a round).
/// tranche_bps = 10_000 → full liquidation (the pre-S6 behavior).
pub fn liquidation_tranche_lots(position_lots: i64, tranche_bps: i64) -> i64 {
    if tranche_bps >= 10_000 || position_lots <= 0 {
        return position_lots;
    }
    let tranche = ((position_lots as i128 * tranche_bps as i128) / 10_000) as i64;
    let tranche = tranche.max(1);
    let remainder = position_lots - tranche;
    if remainder * 5 < position_lots {
        position_lots // fold the dust tail into this round
    } else {
        tranche
    }
}

/// S6.3 — leverage risk tiers: the bigger the position's notional, the
/// less leverage it may use. Returns the max leverage permitted at
/// `notional_atoms`. Tiers ascend; the first bound that fits wins.
/// Format mirrors RISK_TIERS env: "bound_usdt:lev,bound:lev,:lev"
/// (empty bound = catch-all).
pub fn max_leverage_for_notional(notional_atoms: i64, tiers: &[(i64, u8)]) -> u8 {
    for &(bound_atoms, lev) in tiers {
        if bound_atoms == i64::MAX || notional_atoms <= bound_atoms {
            return lev;
        }
    }
    1 // empty/misconfigured table: most conservative
}

/// Parse "1000000:20,5000000:10,:5" (bounds in whole USDT) into atoms
/// tiers. Unparseable entries are logged and skipped; an empty result means
/// "no tiering" and callers should treat it as disabled. An unset or empty
/// value is that default, not a misconfiguration.
pub fn parse_risk_tiers(spec: &str) -> Vec<(i64, u8)> {
    if spec.trim().is_empty() {
        tracing::info!("RISK_TIERS unset: no leverage tiers");
        return Vec::new();
    }
    let tiers: Vec<(i64, u8)> = spec
        .split(',')
        .filter_map(|part| {
            let Some((bound, lev)) = part.split_once(':') else {
                // B6: log each malformed entry so operators notice misconfiguration.
                tracing::error!("RISK_TIERS: invalid entry (missing ':'): {:?}", part);
                return None;
            };
            let Ok(lev) = lev.trim().parse::<u8>() else {
                tracing::error!("RISK_TIERS: invalid leverage in entry {:?}", part);
                return None;
            };
            let bound_atoms = if bound.trim().is_empty() {
                i64::MAX
            } else {
                let Ok(usdt) = bound.trim().parse::<i64>() else {
                    tracing::error!("RISK_TIERS: invalid bound in entry {:?}", part);
                    return None;
                };
                let Some(atoms) = usdt.checked_mul(100_000_000) else {
                    tracing::error!("RISK_TIERS: bound overflow in entry {:?}", part);
                    return None;
                };
                atoms
            };
            Some((bound_atoms, lev))
        })
        .collect();
    // B6: if every entry failed to parse, leverage limits are silently disabled.
    if tiers.is_empty() && !spec.trim().is_empty() {
        tracing::warn!(
            "leverage limits disabled -- all RISK_TIERS entries failed to parse (spec={:?})",
            spec
        );
    }
    tiers
}

#[cfg(test)]
mod tests {
    use super::super::types::PositionSide;
    use super::*;

    // BTC_USDT: price_tick=0.01, qty_step=0.000001
    // notional_scale = 1_000_000
    // price = $50,000 → price_ticks = 5_000_000 (50000 / 0.01)
    // qty = 0.001 BTC → qty_lots = 1000 (0.001 / 0.000001)
    // notional = $50 → notional_atoms = 5_000_000_000 (50 USDT × 1e8)
    const BTC_SCALE: i64 = 1_000_000;
    const A: i64 = 1_000_000; // atoms per cent, for readable expectations

    #[test]
    fn notional_btc_50k_001btc() {
        // price = 50000, price_ticks = 50000 / 0.01 = 5_000_000
        // qty = 0.001, qty_lots = 0.001 / 0.000001 = 1000
        // notional = price_ticks * qty_lots / scale = 5_000_000 * 1000 / 1_000_000 = 5000 cents = $50
        let price_ticks = 5_000_000i64;
        let qty_lots = 1000i64;
        let notional = calc_notional_atoms(price_ticks, qty_lots, BTC_SCALE);
        assert_eq!(notional, 5000 * A); // $50 in atoms
    }

    #[test]
    fn initial_margin_10x() {
        // notional $50, leverage 10 → initial margin $5
        let margin = calc_initial_margin_atoms(5000 * A, 10);
        assert_eq!(margin, 500 * A);
    }

    #[test]
    fn maintenance_margin_50bps() {
        // notional $50, rate 50bps → mm = $0.25
        let mm = calc_maintenance_margin_atoms(5000 * A, 50);
        assert_eq!(mm, 25 * A);
    }

    #[test]
    fn liquidation_price_long_10x_50bps() {
        // entry = $50,000, leverage = 10, rate = 50bps
        // liq = entry * (10 * 10000 - 10000 + 50) / (10 * 10000)
        //     = entry * (100000 - 10000 + 50) / 100000
        //     = entry * 90050 / 100000
        //     = 50000 * 90050 / 100000 = 45025
        let price_ticks = 5_000_000i64;
        let liq = calc_liquidation_price_ticks(price_ticks, 10, 50, PositionSide::Long);
        // 5_000_000 * 90050 / 100000 = 4_502_500
        assert_eq!(liq, 4_502_500);
    }

    #[test]
    fn liquidation_price_short_10x_50bps() {
        // short: entry * (10 * 10000 + 10000 - 50) / (10 * 10000)
        //      = entry * (100000 + 10000 - 50) / 100000
        //      = entry * 109950 / 100000
        //      = 50000 * 109950 / 100000 = 54975
        let price_ticks = 5_000_000i64;
        let liq = calc_liquidation_price_ticks(price_ticks, 10, 50, PositionSide::Short);
        // 5_000_000 * 109950 / 100000 = 5_497_500
        assert_eq!(liq, 5_497_500);
    }

    #[test]
    fn bankruptcy_price_long_10x() {
        // long: entry * (10-1) / 10 = 50000 * 9/10 = 45000
        let price_ticks = 5_000_000i64;
        let bk = calc_bankruptcy_price_ticks(price_ticks, 10, PositionSide::Long);
        // 5_000_000 * 9 / 10 = 4_500_000
        assert_eq!(bk, 4_500_000);
    }

    #[test]
    fn bankruptcy_price_short_10x() {
        // short: entry * (10+1) / 10 = 50000 * 11/10 = 55000
        let price_ticks = 5_000_000i64;
        let bk = calc_bankruptcy_price_ticks(price_ticks, 10, PositionSide::Short);
        // 5_000_000 * 11 / 10 = 5_500_000
        assert_eq!(bk, 5_500_000);
    }

    #[test]
    fn unrealized_pnl_long_positive() {
        // long, entry=$50000, mark=$51000, qty=0.001 BTC
        // pnl = (51000 - 50000) * 1000 / 1_000_000 = 1_000_000 / 1_000_000 = 1000000/1000000
        // entry_ticks=5_000_000, mark_ticks=5_100_000, qty_lots=1000
        // diff = 100_000, pnl = 100_000 * 1000 / 1_000_000 = 100 cents = $1
        let pnl =
            calc_unrealized_pnl_atoms(PositionSide::Long, 1000, 5_000_000, 5_100_000, BTC_SCALE);
        assert_eq!(pnl, 100 * A); // $1
    }

    #[test]
    fn unrealized_pnl_long_negative() {
        // mark < entry → negative pnl
        let pnl =
            calc_unrealized_pnl_atoms(PositionSide::Long, 1000, 5_100_000, 5_000_000, BTC_SCALE);
        assert_eq!(pnl, -100 * A);
    }

    #[test]
    fn leverage_1_initial_margin_equals_notional() {
        let notional = calc_notional_atoms(5_000_000, 1000, BTC_SCALE);
        let margin = calc_initial_margin_atoms(notional, 1);
        assert_eq!(margin, notional);
    }

    #[test]
    fn initial_margin_rounds_up_instead_of_under_reserving() {
        assert_eq!(calc_initial_margin_atoms(101, 10), 11);
        assert_eq!(calc_initial_margin_atoms(100, 10), 10);
        assert_eq!(calc_initial_margin_atoms(-1, 10), 0);
    }

    #[test]
    fn tiny_position_no_overflow() {
        // 1 lot at $50000 → notional 5 cents = 5_000_000 atoms; at 10x the
        // margin is 500_000 atoms — atoms preserve the sub-cent precision
        // cents used to round away.
        let notional = calc_notional_atoms(5_000_000, 1, BTC_SCALE);
        assert_eq!(notional, 5 * A);
        let margin = calc_initial_margin_atoms(notional, 10);
        assert_eq!(margin, 500_000);
    }

    #[test]
    fn fee_basic_and_rebate() {
        // 5000 USDT notional = 5e11 atoms; 5 bps (500 e6) taker = 2.5 USDT = 2.5e8.
        assert_eq!(fee_atoms_e6(500_000_000_000, 500), 250_000_000);
        // Maker rebate (-1 bp) is a credit (negative fee).
        assert_eq!(fee_atoms_e6(500_000_000_000, -100), -50_000_000);
        assert_eq!(fee_atoms_e6(500_000_000_000, 0), 0);
    }

    /// A bps rate × 100 charges what the bps formula charged, truncated
    /// toward zero for rebates too.
    #[test]
    fn fee_e6_matches_bps_and_truncates_toward_zero() {
        assert_eq!(fee_atoms_e6(1_000_000_000, 150), 150_000);
        for bps in [-2i64, 1, 5] {
            for n in [1i64, 999_999, 123_456_789_000] {
                let by_bps = ((n as i128 * bps as i128) / 10_000) as i64;
                assert_eq!(fee_atoms_e6(n, bps * 100), by_bps, "n={n} bps={bps}");
            }
        }
        assert_eq!(fee_atoms_e6(999_999, -1), 0);
        assert_eq!(fee_atoms_e6(1_999_999, -1), -1);
    }

    #[test]
    fn tranche_folds_dust_and_full_at_10000() {
        // 50% of 100k = 50k; remainder 50k ≥ 20% → partial.
        assert_eq!(liquidation_tranche_lots(100_000, 5_000), 50_000);
        // 90% tranche leaves 10% < 20% → fold to full.
        assert_eq!(liquidation_tranche_lots(100_000, 9_000), 100_000);
        // Default/disabled = full.
        assert_eq!(liquidation_tranche_lots(100_000, 10_000), 100_000);
        // Tiny positions never produce a 0-lot order.
        assert_eq!(liquidation_tranche_lots(1, 5_000), 1);
    }

    #[test]
    fn risk_tiers_parse_and_select() {
        let tiers = parse_risk_tiers("1000000:20,5000000:10,:5");
        assert_eq!(tiers.len(), 3);
        let a = 100_000_000i64; // atoms per USDT
        assert_eq!(max_leverage_for_notional(500_000 * a, &tiers), 20);
        assert_eq!(
            max_leverage_for_notional(1_000_000 * a, &tiers),
            20,
            "boundary inclusive"
        );
        assert_eq!(max_leverage_for_notional(3_000_000 * a, &tiers), 10);
        assert_eq!(max_leverage_for_notional(50_000_000 * a, &tiers), 5);
        // Garbage entries skipped; empty disables (callers' contract).
        assert!(parse_risk_tiers("nonsense").is_empty());
        assert_eq!(max_leverage_for_notional(1, &[]), 1);
    }

    /// S2 boundary guard: a position big enough to overflow naive i64
    /// math (1000 BTC at $100k) — i128 intermediates make it exact.
    #[test]
    fn huge_position_no_overflow() {
        let price_ticks = 10_000_000i64; // $100,000
        let qty_lots = 1_000_000_000i64; // 1000 BTC
        // naive i64: ticks*lots*1e6 = 1e22 — would wrap. i128: exact.
        let notional = calc_notional_atoms(price_ticks, qty_lots, BTC_SCALE);
        assert_eq!(notional, 10_000_000_000_000_000); // 100M USDT in atoms
    }

    /// B6: a fully malformed RISK_TIERS string must produce an empty Vec
    /// (no panic, no partially-valid state).
    #[test]
    fn parse_risk_tiers_malformed_returns_empty() {
        let tiers = parse_risk_tiers("nonsense,alsobad,12345");
        assert!(
            tiers.is_empty(),
            "B6: all malformed entries must yield an empty tier list, got: {:?}",
            tiers
        );
    }
}
