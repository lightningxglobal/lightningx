use lightning_transport::wire::persist_event::pack_str;
use std::collections::HashMap;

pub struct InstrumentCatalog {
    pub(crate) trading_version: Option<u64>,
    by_id: HashMap<u16, [u8; 16]>,
    by_symbol: HashMap<[u8; 16], u16>,
}

impl InstrumentCatalog {
    pub fn approved(snapshot: &lightning_catalog::Snapshot) -> anyhow::Result<Self> {
        let mut catalog = Self::from_entries(
            snapshot
                .listed_instruments()
                .map(|i| (i.instrument_id as u16, &i.symbol)),
        )?;
        catalog.trading_version = Some(snapshot.version());
        Ok(catalog)
    }

    pub fn from_entries(
        entries: impl IntoIterator<Item = (u16, impl AsRef<str>)>,
    ) -> anyhow::Result<Self> {
        let mut by_id = HashMap::new();
        let mut by_symbol = HashMap::new();
        for (id, symbol) in entries {
            let symbol = symbol.as_ref();
            anyhow::ensure!(
                id != 0
                    && !symbol.is_empty()
                    && symbol.len() <= 16
                    && !symbol.as_bytes().contains(&0),
                "invalid instrument catalog entry"
            );
            let packed = pack_str(symbol);
            anyhow::ensure!(
                by_id.insert(id, packed).is_none() && by_symbol.insert(packed, id).is_none(),
                "instrument catalog contains a duplicate id or symbol"
            );
        }
        anyhow::ensure!(!by_id.is_empty(), "instrument catalog is empty");
        Ok(Self {
            by_id,
            by_symbol,
            trading_version: None,
        })
    }

    pub fn id(&self, symbol: &[u8; 16]) -> Option<u16> {
        self.by_symbol.get(symbol).copied()
    }

    pub fn symbol(&self, id: u16) -> Option<[u8; 16]> {
        self.by_id.get(&id).copied()
    }

    pub fn instruments(&self) -> impl Iterator<Item = (u16, [u8; 16])> + '_ {
        self.by_id.iter().map(|(&id, &symbol)| (id, symbol))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_bijective_or_unrepresentable_catalogs() {
        assert!(InstrumentCatalog::from_entries([(1, "BTC_USDT"), (1, "ETH_USDT")]).is_err());
        assert!(InstrumentCatalog::from_entries([(1, "BTC_USDT"), (2, "BTC_USDT")]).is_err());
        assert!(InstrumentCatalog::from_entries([(0, "BTC_USDT")]).is_err());
        assert!(InstrumentCatalog::from_entries([(1, "BTC_USDT\0")]).is_err());
        assert!(InstrumentCatalog::from_entries([(1, "12345678901234567")]).is_err());
    }
}

/// Only the approved rules may be used with the loaded account baseline.
/// A risk change pauses the affected collateral pool until a compatible
/// version is installed. Isolated positions do not share cross collateral.
#[derive(Default, PartialEq, Eq)]
pub struct RiskPolicy {
    eligible: HashMap<[u8; 16], bool>,
}

impl RiskPolicy {
    pub fn compile(
        approved: &lightning_catalog::Snapshot,
        next: &lightning_catalog::Snapshot,
    ) -> Self {
        let eligible = next
            .listed_instruments()
            .filter_map(|i| {
                let old = approved.instrument(i.instrument_id as u16)?;
                if !lightning_catalog::trading_compatible(old, i) {
                    return None;
                }
                Some((pack_str(&i.symbol), i.rules.as_ref()?.adl_enabled))
            })
            .collect();
        Self { eligible }
    }

    pub fn allows(&self, positions: &[crate::Position], symbol: &[u8; 16], adl: bool) -> bool {
        self.allows_mode(positions, symbol, None, adl)
    }

    pub fn allows_mode(&self, positions: &[crate::Position], symbol: &[u8; 16],
        mode: Option<lightning_model::MarginKind>, adl: bool) -> bool {
        let Some(enabled) = self.eligible.get(symbol) else {
            return false;
        };
        if adl && !enabled {
            return false;
        }
        match positions
            .iter()
            .find(|p| &p.symbol == symbol && mode.is_none_or(|kind| p.mode.kind() == Some(kind)))
            .map(|p| p.mode)
        {
            Some(crate::MarginMode::Isolated { .. }) => true,
            Some(crate::MarginMode::Cross) => positions.iter().all(|p| {
                p.mode != crate::MarginMode::Cross || self.eligible.contains_key(&p.symbol)
            }),
            _ => false,
        }
    }
}

#[cfg(test)]
#[test]
fn a_staged_cross_position_blocks_its_pool_but_not_independent_collateral() {
    use crate::{MarginMode, Position};
    let policy = RiskPolicy {
        eligible: HashMap::from([([1; 16], true), ([3; 16], false)]),
    };
    let position = |symbol, mode| Position {
        symbol: [symbol; 16],
        mode,
        side: lightning_domain::risk::PositionSide::Long,
        qty_lots: 10,
        entry_ticks: 100,
        cost_atoms: None,
        initial_margin_atoms: None,
        notional_scale: 100,
        mark_ticks: Some(99),
        maintenance_atoms: 5,
        liquidation_remainder: None,
        bankruptcy_ticks: None,
    };
    let positions = [
        position(1, MarginMode::Cross),
        position(2, MarginMode::Cross),
        position(
            3,
            MarginMode::Isolated {
                collateral_atoms: 1,
            },
        ),
    ];
    assert!(!policy.allows(&positions, &[1; 16], false));
    assert!(!policy.allows(&positions, &[1; 16], true));
    assert!(!policy.allows(&positions, &[2; 16], false));
    assert!(policy.allows(&positions, &[3; 16], false));
    assert!(!policy.allows(&positions, &[3; 16], true));
    assert!(policy.allows(&positions[..1], &[1; 16], true));
    use lightning_model::MarginKind::{Cross, Isolated};
    let isolated = position(1, MarginMode::Isolated { collateral_atoms: 1 });
    for legs in [[positions[0], isolated, positions[1]], [isolated, positions[0], positions[1]]] {
        assert!(!policy.allows_mode(&legs, &[1; 16], Some(Cross), true));
        assert!(policy.allows_mode(&legs, &[1; 16], Some(Isolated), true));
    }
}
