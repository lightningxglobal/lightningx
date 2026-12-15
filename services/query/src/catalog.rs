use anyhow::{Context, Result};
use arc_swap::ArcSwap;
use lightning_catalog::{
    CatalogClient, CatalogEvent, Instrument, Snapshot, TradingConfig, TradingGrid,
};
use lightning_domain::money::AmountAtoms;
use std::{collections::HashMap, sync::Arc};

pub(super) type Positions = Arc<ArcSwap<PositionTable>>;

#[derive(Default)]
pub(super) struct PositionTable {
    pub version: u64,
    pub units: HashMap<i32, Units>,
}

pub(super) struct Units {
    pub symbol: String,
    tick: i64,
    lot: i64,
}

impl Units {
    pub fn price(&self, ticks: i64) -> Option<String> {
        Some(AmountAtoms::from_atoms(ticks.checked_mul(self.tick)?).to_decimal_string())
    }

    pub fn quantity(&self, lots: i64) -> Option<String> {
        Some(AmountAtoms::from_atoms(lots.checked_mul(self.lot)?).to_decimal_string())
    }
}

// Positions have no rule version. Never reinterpret old ticks on a grid change.
fn compatible_units(old: &Instrument, current: &Instrument) -> Option<Units> {
    if old.instrument_id != current.instrument_id || old.symbol != current.symbol {
        return None;
    }
    let a = TradingGrid::position_units(old.rules.as_ref()?).ok()?;
    let b = TradingGrid::position_units(current.rules.as_ref()?).ok()?;
    (a == b).then(|| Units {
        symbol: old.symbol.clone(),
        tick: a.0,
        lot: a.1,
    })
}

pub(super) async fn start() -> Result<(CatalogClient, Positions)> {
    let path =
        std::env::var_os("CATALOG_CONFIG").context("query-service requires CATALOG_CONFIG")?;
    let config: TradingConfig = serde_json::from_slice(&std::fs::read(path)?)?;
    let approved = config.approved().await?;
    let compile = move |snapshot: &Snapshot| PositionTable {
        version: snapshot.version(),
        units: approved
            .instruments()
            .iter()
            .filter_map(|old| {
                let current = snapshot.instrument(old.instrument_id as u16)?;
                Some((old.instrument_id as i32, compatible_units(old, current)?))
            })
            .collect(),
    };
    CatalogClient::start_with(config.catalog, 0, move |initial| {
        let table = Arc::new(ArcSwap::from_pointee(compile(initial)));
        let updates = table.clone();
        Ok((
            move |next: &Snapshot, _: &CatalogEvent| {
                updates.store(Arc::new(compile(next)));
                Ok(true)
            },
            table,
        ))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_catalog::Rules;

    #[test]
    fn use_approved_units_only_for_matching_identity_and_grid() {
        let mut item = Instrument {
            instrument_id: 71,
            symbol: "TEST_USDT".into(),
            lifecycle: "LISTED".into(),
            rules: Some(Rules {
                tick_size: "0.25".into(),
                min_price: "0.25".into(),
                limit_qty_step: "0.002".into(),
                limit_min_qty: "0.002".into(),
                market_qty_step: "0.003".into(),
                market_min_qty: "0.003".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let approved = item.clone();
        item.rules.as_mut().unwrap().maker_fee_bps = Some("0.001".into());
        item.rules.as_mut().unwrap().taker_fee_bps = Some("2".into());
        assert!(compatible_units(&approved, &item).is_some());
        item.lifecycle = "DELISTED".into();
        item.trading_mode = "HALTED".into();
        let units = compatible_units(&approved, &item).unwrap();
        assert_eq!(units.price(5).as_deref(), Some("1.25"));
        assert_eq!(units.quantity(7).as_deref(), Some("0.007"));
        assert_eq!(units.price(i64::MAX), None);
        item.instrument_id += 1;
        assert!(compatible_units(&approved, &item).is_none());
        item.instrument_id -= 1;
        item.symbol.push('X');
        assert!(compatible_units(&approved, &item).is_none());
        item.symbol.pop();
        item.rules.as_mut().unwrap().tick_size = "0.01".into();
        assert!(compatible_units(&approved, &item).is_none());
        item.rules = None;
        assert!(compatible_units(&approved, &item).is_none());
    }
}
