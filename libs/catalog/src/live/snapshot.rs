use crate::{
    Asset, Catalog, CatalogEvent, CatalogEventType as Kind, Instrument, catalog_event::Payload,
    validate,
};
use anyhow::{Context, Result, bail, ensure};
use std::collections::HashMap;

/// Immutable and internally consistent. Build indexes only on the background path.
pub struct Snapshot {
    data: Catalog,
    asset_ids: Vec<Option<usize>>,
    instrument_ids: Vec<Option<usize>>,
    codes: HashMap<String, usize>,
    symbols: HashMap<String, usize>,
    routes: HashMap<u32, Vec<usize>>,
}

fn insert(index: &mut Vec<Option<usize>>, id: u32, pos: usize) -> Result<()> {
    ensure!((1..=65535).contains(&id), "ID outside u16 range");
    let slot = id as usize;
    if index.len() <= slot {
        index.resize(slot + 1, None);
    }
    ensure!(index[slot].replace(pos).is_none(), "duplicate ID");
    Ok(())
}

impl Snapshot {
    pub fn new(data: Catalog) -> Result<Self> {
        ensure!(data.version > 0, "invalid version");
        let (mut codes, mut symbols) = (HashMap::new(), HashMap::new());
        let (mut asset_ids, mut instrument_ids) = (Vec::new(), Vec::new());
        let mut routes: HashMap<u32, Vec<usize>> = HashMap::new();
        for (pos, a) in data.assets.iter().enumerate() {
            validate::asset(a)?;
            insert(&mut asset_ids, a.asset_id, pos)?;
            ensure!(
                codes.insert(a.code.clone(), pos).is_none(),
                "duplicate asset code"
            );
        }
        for (pos, i) in data.instruments.iter().enumerate() {
            insert(&mut instrument_ids, i.instrument_id, pos)?;
            ensure!(
                symbols.insert(i.symbol.clone(), pos).is_none(),
                "duplicate symbol"
            );
            ensure!(
                i.current_revision > 0
                    && matches!(
                        (i.lifecycle.as_str(), i.trading_mode.as_str()),
                        ("PRELISTED" | "DELISTED", "HALTED")
                            | ("LISTED", "OPEN" | "CLOSE_ONLY" | "HALTED")
                    ),
                "invalid revision or state"
            );
            validate::definition_with(i, |id| {
                let a = &data.assets[(*asset_ids.get(id as usize)?)?];
                (a.active || i.lifecycle != "LISTED").then_some(a)
            })?;
            if i.rules.is_some()
                || i.lifecycle == "LISTED"
                || i.funding.is_some()
                || !i.risk_tiers.is_empty()
            {
                validate::rules(i)?;
            }
            if let Some(route) = i.matcher_instance_id {
                routes.entry(route).or_default().push(pos);
            }
        }
        Ok(Self {
            data,
            asset_ids,
            instrument_ids,
            codes,
            symbols,
            routes,
        })
    }

    pub fn catalog(&self) -> &Catalog {
        &self.data
    }
    pub fn version(&self) -> u64 {
        self.data.version
    }
    pub fn asset(&self, id: u16) -> Option<&Asset> {
        self.data.assets.get((*self.asset_ids.get(id as usize)?)?)
    }
    pub fn instrument(&self, id: u16) -> Option<&Instrument> {
        self.data
            .instruments
            .get((*self.instrument_ids.get(id as usize)?)?)
    }
    pub fn asset_by_code(&self, code: &str) -> Option<&Asset> {
        self.data.assets.get(*self.codes.get(code)?)
    }
    pub fn instrument_by_symbol(&self, symbol: &str) -> Option<&Instrument> {
        self.data.instruments.get(*self.symbols.get(symbol)?)
    }
    pub fn assets(&self) -> &[Asset] {
        &self.data.assets
    }
    pub fn instruments(&self) -> &[Instrument] {
        &self.data.instruments
    }
    pub fn listed_instruments(&self) -> impl Iterator<Item = &Instrument> {
        self.instruments()
            .iter()
            .filter(|i| i.lifecycle == "LISTED")
    }
    pub fn instruments_for_matcher(&self, id: u16) -> impl Iterator<Item = &Instrument> {
        self.routes
            .get(&u32::from(id))
            .into_iter()
            .flatten()
            .map(|&pos| &self.data.instruments[pos])
    }

    pub(crate) fn advance(&self, event: &CatalogEvent) -> Result<Self> {
        ensure!(
            self.version().checked_add(1) == Some(event.version),
            "non-contiguous catalog version"
        );
        let kind = Kind::try_from(event.event_type).context("unknown event type")?;
        let mut data = self.data.clone();
        data.version = event.version;
        match event.payload.as_ref().context("empty catalog event")? {
            Payload::Asset(a) => {
                let old = self.asset_ids.get(a.asset_id as usize).copied().flatten();
                match (kind, old) {
                    (Kind::AssetCreated, None) => data.assets.push(a.clone()),
                    (Kind::AssetUpdated | Kind::AssetDisabled, Some(pos)) => {
                        let prev = &data.assets[pos];
                        ensure!(
                            prev.code == a.code
                                && prev.scale == a.scale
                                && (kind != Kind::AssetDisabled || !a.active),
                            "invalid asset change"
                        );
                        data.assets[pos] = a.clone();
                    }
                    _ => bail!("unexpected asset event"),
                }
            }
            Payload::Instrument(i) => {
                let valid = match kind {
                    Kind::InstrumentCreated => {
                        i.lifecycle == "PRELISTED" && i.current_revision == 1
                    }
                    Kind::InstrumentListed | Kind::InstrumentResumed => {
                        i.lifecycle == "LISTED" && i.trading_mode == "OPEN"
                    }
                    Kind::InstrumentHalted => i.lifecycle == "LISTED" && i.trading_mode == "HALTED",
                    Kind::InstrumentCloseOnly => {
                        i.lifecycle == "LISTED" && i.trading_mode == "CLOSE_ONLY"
                    }
                    Kind::InstrumentDelisted => i.lifecycle == "DELISTED",
                    Kind::InstrumentUpdated
                    | Kind::RulesUpdated
                    | Kind::RiskTiersUpdated
                    | Kind::FundingUpdated => true,
                    _ => false,
                };
                ensure!(valid, "unexpected instrument event");
                if kind == Kind::InstrumentCreated {
                    data.instruments.push(i.clone());
                } else {
                    let pos = self
                        .instrument_ids
                        .get(i.instrument_id as usize)
                        .copied()
                        .flatten()
                        .context("instrument missing")?;
                    let prev = &data.instruments[pos];
                    ensure!(
                        prev.symbol == i.symbol
                            && prev.current_revision.checked_add(1) == Some(i.current_revision),
                        "instrument revision mismatch"
                    );
                    data.instruments[pos] = i.clone();
                }
            }
        }
        Self::new(data)
    }
}
