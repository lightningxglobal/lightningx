use anyhow::{Context, Result, ensure};
use external_data::Market;
use lightning_domain::{money::AmountAtoms, symbol_rules::SymbolRules};
use serde::Deserialize;
use std::collections::HashSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub auth_mode: market_maker_bot::AuthMode,
    pub external_data_url: String,
    pub gateway_url: String,
    pub poll_ms: u64,
    pub max_age_ms: u64,
    pub pairs: Vec<Pair>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pair {
    pub external: Market,
    pub symbol: String,
    pub step_ticks: i64,
    #[serde(default = "default_levels")]
    pub levels_per_side: u32,
    #[serde(default)]
    pub quote_interval_ms: u64,
    #[serde(deserialize_with = "parse_quantity")]
    pub quantity: AmountAtoms,
}

fn default_levels() -> u32 {
    20
}

fn parse_quantity<'de, D: serde::Deserializer<'de>>(d: D) -> Result<AmountAtoms, D::Error> {
    AmountAtoms::from_decimal_str(&String::deserialize(d)?).map_err(serde::de::Error::custom)
}

impl Config {
    pub fn parse(text: &str) -> Result<Self> {
        let cfg: Self = serde_json::from_str(text)?;
        ensure!(
            cfg.poll_ms > 0 && cfg.poll_ms <= cfg.max_age_ms,
            "expected 0 < poll_ms <= max_age_ms"
        );
        let gateway = reqwest::Url::parse(&cfg.gateway_url)?;
        ensure!(
            matches!(gateway.scheme(), "http" | "https")
                && gateway.path() == "/"
                && gateway.query().is_none()
                && gateway.fragment().is_none(),
            "expected gateway HTTP origin"
        );
        ensure!(!cfg.pairs.is_empty(), "no pairs configured");
        let mut symbols = HashSet::new();
        for p in &cfg.pairs {
            ensure!(symbols.insert(&p.symbol), "duplicate target {}", p.symbol);
            ensure!(
                !p.external.symbol.trim().is_empty()
                    && !p.external.exchange.trim().is_empty()
                    && Market::from_proto(p.external.to_proto()).is_some(),
                "invalid source for {}",
                p.symbol
            );
            let rules = SymbolRules::try_for_symbol(&p.symbol)
                .with_context(|| format!("unknown symbol {}", p.symbol))?;
            ensure!(
                p.levels_per_side > 0,
                "levels_per_side must be positive for {}",
                p.symbol
            );
            ensure!(
                p.step_ticks > 0
                    && p.step_ticks
                        <= i64::MAX / rules.price_tick_atoms / i64::from(p.levels_per_side),
                "invalid step_ticks for {}",
                p.symbol
            );
            rules
                .quantity_atoms_to_lots(p.quantity)
                .map_err(anyhow::Error::msg)
                .with_context(|| format!("invalid quantity for {}", p.symbol))?;
        }
        Ok(cfg)
    }
}

#[cfg(test)]
pub fn example() -> Config {
    Config::parse(include_str!("../example.json")).unwrap()
}

#[test]
fn invalid_settings_fail_before_trading() {
    let sample = include_str!("../example.json");
    for (from, to) in [
        ("ETH_USDT", "BTC_USDT"),
        ("BTC_USDT", "UNKNOWN"),
        ("0.001", "0.00000001"),
        ("step_ticks\": 1", "step_ticks\": 0"),
        ("levels_per_side\": 20", "levels_per_side\": 0"),
        ("poll_ms\": 25", "poll_ms\": 0"),
    ] {
        assert!(Config::parse(&sample.replace(from, to)).is_err());
    }
}
