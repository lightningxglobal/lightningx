use lightning_transport::wire::persist_event::pack_str;
use serde::Deserialize;
use std::{collections::HashMap, time::Duration};

pub const CATALOG_URL_ENV: &str = "LIQUIDATOR_INSTRUMENT_CATALOG_URL";
pub const MARK_CATALOG_URL_ENV: &str = "MARK_INSTRUMENT_CATALOG_URL";

#[derive(Deserialize)]
struct InstrumentEntry {
    instrument_id: u16,
    symbol: String,
}

pub struct InstrumentCatalog {
    by_id: HashMap<u16, [u8; 16]>,
    by_symbol: HashMap<[u8; 16], u16>,
}

impl InstrumentCatalog {
    pub async fn load(url: &str) -> anyhow::Result<Self> {
        let entries = reqwest::Client::builder()
            .timeout(Duration::from_secs(3))
            .build()?
            .get(url).send().await?.error_for_status()?
            .json::<Vec<InstrumentEntry>>().await?;
        Self::from_entries(entries.into_iter().map(|entry| (entry.instrument_id, entry.symbol)))
    }

    pub fn from_entries(
        entries: impl IntoIterator<Item = (u16, impl AsRef<str>)>,
    ) -> anyhow::Result<Self> {
        let mut by_id = HashMap::new();
        let mut by_symbol = HashMap::new();
        for (id, symbol) in entries {
            let symbol = symbol.as_ref();
            anyhow::ensure!(id != 0 && !symbol.is_empty() && symbol.len() <= 16
                && !symbol.as_bytes().contains(&0), "invalid instrument catalog entry");
            let packed = pack_str(symbol);
            anyhow::ensure!(by_id.insert(id, packed).is_none() && by_symbol.insert(packed, id).is_none(),
                "instrument catalog contains a duplicate id or symbol");
        }
        anyhow::ensure!(!by_id.is_empty(), "instrument catalog is empty");
        Ok(Self { by_id, by_symbol })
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
