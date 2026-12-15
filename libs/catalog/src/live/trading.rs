//! Exact integer units shared by order entry, valuation and settlement.
use crate::Rules;
use anyhow::{Context, Result, ensure};
use lightning_domain::money::{AMOUNT_SCALE, AmountAtoms};
use lightning_domain::symbol_rules::SymbolRules;

#[derive(serde::Deserialize)]
pub struct TradingConfig {
    pub catalog: super::CatalogConfig,
    pub catalog_worker_capacity: usize,
    pub trading_catalog_version: u64,
}

impl TradingConfig {
    pub async fn approved(&self) -> Result<super::Snapshot> {
        self.catalog.validate()?;
        ensure!(
            self.trading_catalog_version > 0,
            "pin the approved trading_catalog_version"
        );
        ensure!(
            self.catalog_worker_capacity > 0,
            "empty catalog worker queue"
        );
        super::CatalogClient::download_version(&self.catalog, self.trading_catalog_version).await
    }
}

pub fn trading_rules(
    approved: &super::Snapshot,
) -> Result<std::collections::BTreeMap<String, SymbolRules>> {
    approved
        .listed_instruments()
        .map(|i| {
            lightning_domain::symbol_rules::validate_symbol(&i.symbol)
                .map_err(|_| anyhow::anyhow!("unsupported order symbol {}", i.symbol))?;
            let r = i.rules.as_ref().context("missing listed rules")?;
            let grid = TradingGrid::compile(r).with_context(|| i.symbol.clone())?;
            let rules = grid.symbol_rules(r).with_context(|| i.symbol.clone())?;
            Ok((i.symbol.clone(), rules))
        })
        .collect()
}

// Only admission limits can change independently of the rules used by fills.
// Compare the rest exhaustively, including newly added financial fields.
pub fn trading_compatible(old: &crate::Instrument, next: &crate::Instrument) -> bool {
    if old.lifecycle != "LISTED"
        || next.lifecycle != "LISTED"
        || old.instrument_id != next.instrument_id
        || old.symbol != next.symbol
        || old.matcher_instance_id != next.matcher_instance_id
        || old.risk_tiers != next.risk_tiers
        || old.underlying_asset_id != next.underlying_asset_id
        || old.quote_asset_id != next.quote_asset_id
        || old.price_scale != next.price_scale
        || old.qty_scale != next.qty_scale
    {
        return false;
    }
    let (Some(mut base), Some(r)) = (old.rules.clone(), next.rules.as_ref()) else {
        return false;
    };
    base.min_price.clone_from(&r.min_price);
    base.max_price.clone_from(&r.max_price);
    base.limit_min_qty.clone_from(&r.limit_min_qty);
    base.limit_max_qty.clone_from(&r.limit_max_qty);
    base.market_min_qty.clone_from(&r.market_min_qty);
    base.market_max_qty.clone_from(&r.market_max_qty);
    base == *r
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LotRange {
    step: i64,
    min: i64,
    max: i64,
}

impl LotRange {
    fn new(lot: i64, step: i64, min: &str, max: Option<&str>) -> Result<Self> {
        let min = atoms(min)?;
        let max = max.map(atoms).transpose()?;
        ensure!(min > 0 && min % step == 0, "invalid minimum quantity");
        ensure!(
            max.is_none_or(|n| n >= min && n % step == 0),
            "invalid maximum quantity"
        );
        Ok(Self {
            step: step / lot,
            min: min / lot,
            max: max.unwrap_or(i64::MAX) / lot,
        })
    }

    pub fn allows(&self, lots: i64) -> bool {
        lots >= self.min && lots <= self.max && lots % self.step == 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TradingGrid {
    pub tick_atoms: i64,
    pub lot_atoms: i64,
    pub notional_scale: i64,
    pub limit: LotRange,
    pub market: LotRange,
    pub fees_e6: Option<(i64, i64)>,
}

fn atoms(decimal: &str) -> Result<i64> {
    Ok(AmountAtoms::from_decimal_str(decimal)?.atoms())
}

fn fee_e6(bps: &str) -> Result<i64> {
    let units = atoms(bps)?;
    // One basis point equals 100 millionths.
    ensure!(units % 1_000_000 == 0, "inexact fee in millionths");
    Ok(units / 1_000_000)
}

impl TradingGrid {
    /// A missing financial term is never filled from another instrument.
    pub fn symbol_rules(&self, r: &Rules) -> Result<SymbolRules> {
        let cap = |text: Option<&str>| -> Result<i64> {
            let Some(value) = text else { return Ok(0) };
            let value = atoms(value)?;
            ensure!(
                value > 0 && value % self.lot_atoms == 0,
                "inexact quantity cap"
            );
            Ok(value / self.lot_atoms)
        };
        let leverage = u8::try_from(r.default_leverage.context("missing default leverage")?)?;
        ensure!(leverage > 0, "zero leverage");
        Ok(SymbolRules {
            price_tick: AmountAtoms::from_atoms(self.tick_atoms).to_f64(),
            quantity_step: AmountAtoms::from_atoms(self.lot_atoms).to_f64(),
            price_tick_atoms: self.tick_atoms,
            quantity_step_atoms: self.lot_atoms,
            min_notional: AmountAtoms::from_atoms(
                r.min_notional
                    .as_deref()
                    .map(atoms)
                    .transpose()?
                    .unwrap_or(0),
            )
            .to_f64(),
            notional_scale: self.notional_scale,
            default_leverage: leverage,
            maintenance_rate_bps: i64::from(
                r.maintenance_rate_bps.context("missing maintenance rate")?,
            ),
            margin_call_rate_bps: i64::from(
                r.margin_call_rate_bps.context("missing margin call rate")?,
            ),
            price_band_bps: r.limit_price_band_bps.context("missing price band")?,
            max_position_lots: cap(r.max_position_qty.as_deref())?,
            max_symbol_oi_lots: cap(r.max_open_interest.as_deref())?,
        })
    }

    /// Decode stored positions independently of fees and order limits.
    pub fn position_units(r: &Rules) -> Result<(i64, i64)> {
        let (tick, lot, _, _) = Self::increments(r)?;
        Ok((tick, lot))
    }

    fn increments(r: &Rules) -> Result<(i64, i64, i64, i64)> {
        let tick_atoms = atoms(&r.tick_size)?;
        let limit = atoms(&r.limit_qty_step)?;
        let market = atoms(&r.market_qty_step)?;
        ensure!(
            tick_atoms > 0 && limit > 0 && market > 0,
            "nonpositive grid"
        );
        let (mut lot_atoms, mut rest) = (limit, market);
        while rest != 0 {
            (lot_atoms, rest) = (rest, lot_atoms % rest);
        }
        Ok((tick_atoms, lot_atoms, limit, market))
    }

    /// Compile only on the control path. A book has one lot unit even when
    /// market and limit orders have different quantity increments.
    pub fn compile(r: &Rules) -> Result<Self> {
        let (tick_atoms, lot_atoms, limit, market) = Self::increments(r)?;
        // Ledger notional is ticks * lots * 1e6 / scale, in settlement atoms.
        let numerator = i128::from(AMOUNT_SCALE) * 1_000_000;
        let product = i128::from(tick_atoms) * i128::from(lot_atoms);
        ensure!(numerator % product == 0, "inexact ledger notional scale");
        let fees_e6 = match (&r.maker_fee_bps, &r.taker_fee_bps) {
            (Some(maker), Some(taker)) => Some((fee_e6(maker)?, fee_e6(taker)?)),
            (None, None) => None,
            _ => anyhow::bail!("both maker and taker rates required"),
        };
        Ok(Self {
            tick_atoms,
            lot_atoms,
            notional_scale: i64::try_from(numerator / product)?,
            limit: LotRange::new(
                lot_atoms,
                limit,
                &r.limit_min_qty,
                r.limit_max_qty.as_deref(),
            )?,
            market: LotRange::new(
                lot_atoms,
                market,
                &r.market_min_qty,
                r.market_max_qty.as_deref(),
            )?,
            fees_e6,
        })
    }
}

/// Convert a validated Catalog schedule into inclusive (notional atoms, leverage)
/// limits. The current engine has one maintenance rate per instrument and
/// no deduction. Never silently flatten a different maintenance curve.
pub fn leverage_tiers(instrument: &crate::Instrument) -> Result<Vec<(i64, u8)>> {
    let mut limits = Vec::new();
    if instrument.risk_tiers.is_empty() {
        return Ok(limits);
    }
    let rules = instrument
        .rules
        .as_ref()
        .context("missing instrument rules")?;
    let maintenance = i64::from(rules.maintenance_rate_bps.context("missing base rate")?) * 10_000;
    for tier in &instrument.risk_tiers {
        let leverage = u8::try_from(tier.max_leverage)?;
        ensure!(
            leverage > 0 && tier.max_leverage <= rules.max_leverage.unwrap_or(u32::MAX),
            "invalid tier leverage"
        );
        ensure!(
            atoms(&tier.initial_margin_rate)?.checked_mul(i64::from(leverage))
                == Some(AMOUNT_SCALE),
            "initial margin rate incompatible with tier leverage"
        );
        ensure!(
            atoms(&tier.maintenance_margin_rate)? == maintenance
                && atoms(&tier.maintenance_margin_deduction)? == 0,
            "unsupported tiered maintenance margin or deduction"
        );
        limits.push((atoms(&tier.max_notional)?, leverage));
    }
    // The legacy lookup defaults to 1x outside its table. No exposure
    // above the last explicit Catalog limit is eligible, even at 1x.
    limits.push((i64::MAX, 0));
    Ok(limits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rules;

    fn rules(tick: &str, step: &str) -> Rules {
        Rules {
            tick_size: tick.into(),
            min_price: tick.into(),
            limit_qty_step: step.into(),
            limit_min_qty: step.into(),
            market_qty_step: step.into(),
            market_min_qty: step.into(),
            maker_fee_bps: Some("-0.25".into()),
            taker_fee_bps: Some("2.75".into()),
            ..Default::default()
        }
    }

    #[test]
    fn compiled_grids_match_ledger_units_without_symbol_defaults() {
        for (tick, step, scale) in [
            ("0.01", "0.000001", 1_000_000),
            ("0.01", "0.0001", 10_000),
            ("0.001", "0.001", 10_000),
            ("0.25", "0.002", 20),
        ] {
            let grid = TradingGrid::compile(&rules(tick, step)).unwrap();
            assert_eq!(grid.notional_scale, scale);
            let amount =
                lightning_domain::risk::calc::checked_notional_atoms(400, 500, grid.notional_scale)
                    .unwrap();
            assert_eq!(
                amount as i128,
                400 * 500 * i128::from(grid.tick_atoms) * i128::from(grid.lot_atoms) / 100_000_000
            );
            assert_eq!(grid.fees_e6, Some((-25, 275)));
        }
    }

    #[test]
    fn economic_terms_require_explicit_margin_policy_and_exact_caps() {
        let mut r = rules("0.25", "0.002");
        r.default_leverage = Some(7);
        r.limit_price_band_bps = Some(300);
        let grid = TradingGrid::compile(&r).unwrap();
        assert!(grid.symbol_rules(&r).is_err());
        r.maintenance_rate_bps = Some(35);
        r.margin_call_rate_bps = Some(60);
        r.max_position_qty = Some("1.2".into());
        let terms = grid.symbol_rules(&r).unwrap();
        assert_eq!(terms.max_position_lots, 600);
        assert_eq!(terms.maintenance_rate_bps, 35);
        assert_eq!(terms.default_leverage, 7);
        assert_eq!(terms.price_tick_atoms, 25_000_000);
        r.max_position_qty = Some("1.201".into());
        assert!(grid.symbol_rules(&r).is_err());
    }

    #[test]
    fn distinct_order_steps_use_a_common_exact_lot() {
        let mut r = rules("0.01", "0.002");
        r.market_qty_step = "0.003".into();
        r.market_min_qty = "0.006".into();
        r.market_max_qty = Some("0.012".into());
        let grid = TradingGrid::compile(&r).unwrap();
        assert_eq!(grid.lot_atoms, 100_000);
        assert!(grid.limit.allows(2));
        assert!(!grid.limit.allows(3));
        assert!(grid.market.allows(9));
        assert!(!grid.market.allows(3));
        assert!(!grid.market.allows(8));
        assert!(!grid.market.allows(15));
    }

    #[test]
    fn inexact_scales_and_sub_millionth_fees_do_not_round() {
        assert!(TradingGrid::compile(&rules("0.03", "0.001")).is_err());
        let mut r = rules("0.01", "0.0001");
        r.maker_fee_bps = Some("-0.001".into());
        assert!(TradingGrid::compile(&r).is_err());
    }
}

#[cfg(test)]
#[test]
fn approved_tiers_include_the_boundary_and_refuse_inexact_margin_models() {
    use crate::{Instrument, RiskTier};
    use lightning_domain::risk::calc::max_leverage_for_notional;
    let mut i = Instrument {
        rules: Some(Rules {
            maintenance_rate_bps: Some(50),
            ..Default::default()
        }),
        risk_tiers: vec![
            RiskTier {
                tier: 1,
                max_notional: "100.00000001".into(),
                max_leverage: 10,
                initial_margin_rate: "0.10".into(),
                maintenance_margin_rate: "0.005".into(),
                maintenance_margin_deduction: "0".into(),
            },
            RiskTier {
                tier: 2,
                max_notional: "200".into(),
                max_leverage: 5,
                initial_margin_rate: "0.2".into(),
                maintenance_margin_rate: "0.005".into(),
                maintenance_margin_deduction: "0".into(),
            },
        ],
        ..Default::default()
    };
    let tiers = leverage_tiers(&i).unwrap();
    assert_eq!(max_leverage_for_notional(10_000_000_001, &tiers), 10);
    assert_eq!(max_leverage_for_notional(10_000_000_002, &tiers), 5);
    assert_eq!(max_leverage_for_notional(20_000_000_000, &tiers), 5);
    assert_eq!(max_leverage_for_notional(20_000_000_001, &tiers), 0);
    i.risk_tiers[0].initial_margin_rate = "0.12".into();
    assert!(leverage_tiers(&i).is_err());
    i.risk_tiers[0].initial_margin_rate = "0.1".into();
    i.risk_tiers[1].maintenance_margin_rate = "0.01".into();
    assert!(leverage_tiers(&i).is_err());
    i.risk_tiers[1].maintenance_margin_rate = "0.005".into();
    i.risk_tiers[1].maintenance_margin_deduction = "0.01".into();
    assert!(leverage_tiers(&i).is_err());
    i.risk_tiers.clear();
    assert!(leverage_tiers(&i).unwrap().is_empty());
}
