use crate::{Asset, Instrument};
use anyhow::{Context, Result, ensure};
use lightning_domain::money::AmountAtoms;

fn decimal(value: &str) -> Result<i64> {
    Ok(AmountAtoms::from_decimal_str(value)?.atoms())
}

fn grid(step: &str, min: &str, max: Option<&str>, scale: u32) -> Result<()> {
    ensure!(scale <= 8, "scale exceeds eight decimals");
    let step = decimal(step)?;
    let min = decimal(min)?;
    ensure!(
        step > 0 && step % 10_i64.pow(8 - scale) == 0,
        "invalid step or precision"
    );
    ensure!(
        min > 0 && min % step == 0,
        "invalid minimum or misaligned step"
    );
    if let Some(max) = max {
        let max = decimal(max)?;
        ensure!(
            max >= min && max % step == 0,
            "invalid maximum or misaligned step"
        );
    }
    Ok(())
}

fn code(s: &str, max: usize) -> bool {
    (1..=max).contains(&s.len())
        && s.bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
}

pub fn asset(a: &Asset) -> Result<()> {
    ensure!(
        code(&a.code, 10) && !a.name.trim().is_empty(),
        "invalid asset code or name"
    );
    ensure!(
        a.display_scale <= a.scale && a.scale <= 8,
        "invalid asset precision"
    );
    Ok(())
}

pub fn definition(i: &Instrument, assets: &[Asset]) -> Result<()> {
    definition_with(i, |id| assets.iter().find(|a| a.asset_id == id && a.active))
}

pub(crate) fn definition_with<'a>(
    i: &Instrument,
    find: impl Fn(u32) -> Option<&'a Asset>,
) -> Result<()> {
    ensure!(
        code(&i.symbol, 16) && !i.display_name.trim().is_empty(),
        "invalid symbol or display_name"
    );
    ensure!(
        i.product_type == "PERPETUAL"
            && i.payoff_type == "LINEAR"
            && i.qty_unit == "BASE_ASSET"
            && decimal(&i.multiplier)? == 100_000_000
            && i.multiplier_asset_id == i.underlying_asset_id,
        "only linear base-asset perpetuals supported"
    );
    ensure!(
        i.underlying_asset_id != i.quote_asset_id
            && i.quote_asset_id == i.settlement_asset_id
            && i.margin_asset_id == i.quote_asset_id,
        "invalid settlement or margin asset"
    );
    let base = find(i.underlying_asset_id).context("unknown or disabled underlying")?;
    ensure!(
        find(i.quote_asset_id).is_some_and(|a| a.code == "USDT"),
        "active USDT required"
    );
    ensure!(
        i.price_scale <= 8 && i.qty_scale <= base.scale,
        "invalid price or quantity scale"
    );
    ensure!(
        i.matcher_instance_id
            .is_none_or(|id| (1..=65535).contains(&id)),
        "invalid matcher_instance_id"
    );
    ensure!(
        i.expiry_time.is_none()
            && i.settlement_time.is_none()
            && i.last_trade_time.is_none()
            && i.settlement_rule_id.is_none(),
        "expiry fields are not supported"
    );
    Ok(())
}

pub fn rules(i: &Instrument) -> Result<()> {
    let r = i.rules.as_ref().context("rules required")?;
    grid(
        &r.tick_size,
        &r.min_price,
        r.max_price.as_deref(),
        i.price_scale,
    )?;
    grid(
        &r.limit_qty_step,
        &r.limit_min_qty,
        r.limit_max_qty.as_deref(),
        i.qty_scale,
    )?;
    grid(
        &r.market_qty_step,
        &r.market_min_qty,
        r.market_max_qty.as_deref(),
        i.qty_scale,
    )?;
    let min = r
        .min_notional
        .as_deref()
        .map(decimal)
        .transpose()?
        .unwrap_or(0);
    let max = r
        .max_notional
        .as_deref()
        .map(decimal)
        .transpose()?
        .unwrap_or(i64::MAX);
    ensure!(min >= 0 && max > 0 && max >= min, "invalid notional range");
    for cap in [&r.max_position_qty, &r.max_open_interest]
        .into_iter()
        .flatten()
    {
        ensure!(decimal(cap)? > 0, "quantity caps must be positive");
    }
    if let (Some(mm), Some(call)) = (r.maintenance_rate_bps, r.margin_call_rate_bps) {
        ensure!((1..=10_000).contains(&mm) && (mm..=10_000).contains(&call), "invalid margin rates");
    } else {
        ensure!(r.maintenance_rate_bps.is_none() && r.margin_call_rate_bps.is_none(), "incomplete margin rates");
    }
    let leverage = r.default_leverage.unwrap_or(1);
    ensure!(
        leverage > 0 && leverage <= r.max_leverage.unwrap_or(u32::MAX),
        "invalid leverage"
    );
    ensure!(
        !r.portfolio_margin_enabled,
        "portfolio margin is not supported"
    );
    for fee in [&r.taker_fee_bps, &r.liquidation_fee_bps]
        .into_iter()
        .flatten()
    {
        ensure!(decimal(fee)? >= 0, "invalid fee");
    }
    if let Some(fee) = &r.maker_fee_bps {
        decimal(fee)?;
    }
    let mut last = 0;
    for (index, t) in i.risk_tiers.iter().enumerate() {
        let cap = decimal(&t.max_notional)?;
        let im = decimal(&t.initial_margin_rate)?;
        let mm = decimal(&t.maintenance_margin_rate)?;
        ensure!(
            t.tier as usize == index + 1
                && cap > last
                && t.max_leverage > 0
                && mm > 0
                && mm <= im
                && im <= 100_000_000
                && decimal(&t.maintenance_margin_deduction)? >= 0,
            "invalid risk tier"
        );
        last = cap;
    }
    if let Some(f) = &i.funding {
        chrono::DateTime::parse_from_rfc3339(&f.funding_anchor_time)?;
        decimal(&f.interest_rate)?;
        ensure!(
            f.funding_interval_secs > 0
                && decimal(&f.funding_rate_floor)? <= decimal(&f.funding_rate_cap)?
                && decimal(&f.premium_clamp)? >= 0
                && decimal(&f.impact_notional)? > 0,
            "invalid funding parameters"
        );
    }
    Ok(())
}
