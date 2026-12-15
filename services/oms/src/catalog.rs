//! The order worker installs a whole directory between commands, including
//! between batches. A cancel never goes through this new-order gate.
use anyhow::{Context, Result, ensure};
use arc_swap::ArcSwap;
use lightning_catalog::{
    CatalogClient, CatalogConfig, Handler, Snapshot, TradingGrid, Worker, WorkerGroup,
};
use lightning_domain::{money::AmountAtoms, symbol_rules::SymbolRules};
use lightning_model::OrderReason;
use std::collections::BTreeMap;
use std::{collections::HashMap, sync::Arc};

#[derive(Clone, Copy)]
struct Entry {
    grid: TradingGrid,
    close_only: bool,
    min_ticks: i64,
    max_ticks: i64,
}

pub(crate) struct Directory {
    version: u64,
    pending: Vec<String>,
    symbols: HashMap<String, u16>,
    slots: Vec<Option<usize>>,
    entries: Vec<Entry>,
}

impl Directory {
    fn compile(snapshot: &Snapshot, approved: &Snapshot) -> Result<Self> {
        let mut pending = Vec::new();
        let mut symbols = HashMap::new();
        let mut slots = Vec::new();
        let mut entries = Vec::new();
        for i in snapshot.instruments() {
            let id = i.instrument_id as u16;
            symbols.insert(i.symbol.clone(), id);
            if i.lifecycle != "LISTED" || i.trading_mode == "HALTED" {
                continue;
            }
            if !approved
                .instrument(id)
                .is_some_and(|old| compatible(old, i))
            {
                pending.push(i.symbol.clone());
                continue;
            }
            let rules = i.rules.as_ref().context("missing listed rules")?;
            let grid = TradingGrid::compile(rules).with_context(|| i.symbol.clone())?;
            let ticks = |text: &str| -> Result<i64> {
                let n = AmountAtoms::from_decimal_str(text)?.atoms();
                ensure!(n % grid.tick_atoms == 0, "misaligned price bound");
                Ok(n / grid.tick_atoms)
            };
            if id as usize >= slots.len() {
                slots.resize(id as usize + 1, None);
            }
            slots[id as usize] = Some(entries.len());
            entries.push(Entry {
                grid,
                close_only: i.trading_mode == "CLOSE_ONLY",
                min_ticks: ticks(&rules.min_price)?,
                max_ticks: rules
                    .max_price
                    .as_deref()
                    .map(ticks)
                    .transpose()?
                    .unwrap_or(i64::MAX),
            });
        }
        Ok(Self {
            version: snapshot.version(),
            pending,
            symbols,
            slots,
            entries,
        })
    }

    fn check(
        &self,
        symbol: &str,
        price: Option<i64>,
        lots: i64,
        reduce: bool,
    ) -> Result<(), OrderReason> {
        let id = *self.symbols.get(symbol).ok_or(OrderReason::InvalidSymbol)?;
        let index = self
            .slots
            .get(id as usize)
            .copied()
            .flatten()
            .ok_or(OrderReason::InstrumentNotTrading)?;
        let e = &self.entries[index];
        if e.close_only && (!reduce || price.is_none()) {
            return Err(OrderReason::InstrumentNotTrading);
        }
        let range = if let Some(ticks) = price {
            if !(e.min_ticks..=e.max_ticks).contains(&ticks) {
                return Err(OrderReason::InvalidPrice);
            }
            e.grid.limit
        } else {
            e.grid.market
        };
        if !range.allows(lots) {
            return Err(OrderReason::InvalidQuantity);
        }
        Ok(())
    }
}

// Only admission limits can change independently of the rules used by fills.
// Compare the rest exhaustively, including newly added financial fields.
fn compatible(old: &lightning_catalog::Instrument, next: &lightning_catalog::Instrument) -> bool {
    if old.lifecycle != "LISTED"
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

pub(crate) type OrderWorker = Worker<Arc<Directory>>;

#[derive(Clone, Default)]
pub(crate) enum View {
    #[default]
    Standalone,
    Shared(Arc<ArcSwap<Directory>>),
    Local(Arc<Directory>),
}

impl View {
    pub(crate) fn check(
        &self,
        symbol: &str,
        price: Option<i64>,
        lots: i64,
        reduce: bool,
    ) -> Result<(), OrderReason> {
        match self {
            Self::Standalone => Ok(()),
            Self::Shared(view) => view.load().check(symbol, price, lots, reduce),
            Self::Local(table) => table.check(symbol, price, lots, reduce),
        }
    }
}

fn directories(
    initial: &Snapshot,
    approved: Arc<Snapshot>,
    count: usize,
    capacity: usize,
) -> Result<(impl Handler + use<>, (View, Vec<OrderWorker>))> {
    let shared = Arc::new(ArcSwap::from_pointee(Directory::compile(
        initial, &approved,
    )?));
    let view = View::Shared(shared.clone());
    let (group, workers) = WorkerGroup::new(initial, count, capacity, move |snapshot, _| {
        // WorkerGroup serializes compilation on the SDK task. Compile each version once.
        if shared.load().version != snapshot.version() {
            shared.store(Arc::new(Directory::compile(snapshot, &approved)?));
        }
        Ok(shared.load_full())
    })?;
    Ok((group, (view, workers)))
}

#[derive(serde::Deserialize)]
struct Config {
    catalog: CatalogConfig,
    catalog_worker_capacity: usize,
    trading_catalog_version: u64,
}

/// The legacy desk uses a single table. Split OMS uses the approved
/// instrument ID as its array index and must never fall back to the desk.
pub(crate) enum LeverageLimits {
    Desk(Vec<(i64, u8)>),
    Catalog(Vec<Option<Box<[(i64, u8)]>>>),
}

impl LeverageLimits {
    pub(crate) fn load(approved: Option<&Snapshot>) -> Result<Self> {
        let Some(approved) = approved else {
            return Ok(Self::Desk(lightning_domain::risk::calc::parse_risk_tiers(
                &std::env::var("RISK_TIERS").unwrap_or_default(),
            )));
        };
        let mut tables = Vec::new();
        for i in approved.listed_instruments() {
            let n = i.instrument_id as usize;
            if n >= tables.len() {
                tables.resize_with(n + 1, || None);
            }
            tables[n] = Some(
                lightning_catalog::leverage_tiers(i)
                    .with_context(|| i.symbol.clone())?
                    .into_boxed_slice(),
            );
        }
        Ok(Self::Catalog(tables))
    }

    #[inline]
    pub(crate) fn check(
        &self,
        engine: &lightning_domain::risk::RiskEngine,
        user: i64,
        instrument: u16,
        notional: i64,
        rules: SymbolRules,
    ) -> Result<(), OrderReason> {
        let tiers = match self {
            Self::Desk(tiers) => tiers.as_slice(),
            Self::Catalog(tables) => tables
                .get(usize::from(instrument))
                .and_then(Option::as_deref)
                .ok_or(OrderReason::InvalidSymbol)?,
        };
        engine.check_leverage_tier(
            user,
            instrument,
            notional,
            rules.notional_scale,
            tiers,
            rules.default_leverage,
        )
    }
}

pub(crate) struct Orders {
    pub client: Arc<CatalogClient>,
    pub approved: Arc<Snapshot>,
    pub fees: HashMap<String, (i64, i64)>,
    pub view: View,
    pub workers: Vec<OrderWorker>,
}

pub(crate) struct Monitor {
    client: Arc<CatalogClient>,
    approved_version: u64,
    view: View,
}

impl Monitor {
    pub fn status(&self) -> serde_json::Value {
        let View::Shared(view) = &self.view else {
            unreachable!()
        };
        let latest = view.load();
        serde_json::json!({
            "sdk": self.client.status(),
            "trading_version": self.approved_version,
            "admission_version": latest.version,
            "pending_instruments": latest.pending,
        })
    }
}

impl Orders {
    pub fn monitor(&self) -> Monitor {
        Monitor {
            client: self.client.clone(),
            approved_version: self.approved.version(),
            view: self.view.clone(),
        }
    }

    pub async fn start(count: usize) -> Result<Option<Self>> {
        let Some(path) = std::env::var_os("CATALOG_CONFIG") else {
            return Ok(None);
        };
        let cfg: Config = serde_json::from_slice(&std::fs::read(path)?)?;
        ensure!(
            cfg.trading_catalog_version > 0,
            "pin the approved trading_catalog_version"
        );
        let approved = Arc::new(
            CatalogClient::download_version(&cfg.catalog, cfg.trading_catalog_version).await?,
        );
        let mut terms = BTreeMap::new();
        let mut fees = HashMap::new();
        for i in approved.listed_instruments() {
            lightning_domain::symbol_rules::validate_symbol(&i.symbol)
                .map_err(|_| anyhow::anyhow!("unsupported order symbol {}", i.symbol))?;
            let r = i.rules.as_ref().context("missing listed rules")?;
            let grid = TradingGrid::compile(r).with_context(|| i.symbol.clone())?;
            let rules = grid.symbol_rules(r).with_context(|| i.symbol.clone())?;
            terms.insert(i.symbol.clone(), rules);
            fees.insert(
                i.symbol.clone(),
                grid.fees_e6
                    .with_context(|| format!("missing fees for {}", i.symbol))?,
            );
        }
        let (client, (view, workers)) = CatalogClient::start_with(cfg.catalog, 0, |initial| {
            directories(
                initial,
                approved.clone(),
                count,
                cfg.catalog_worker_capacity,
            )
        })
        .await?;
        SymbolRules::install_trading_rules(terms)?;
        Ok(Some(Self {
            client: Arc::new(client),
            approved,
            fees,
            view,
            workers,
        }))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use lightning_catalog::{Asset, Catalog, Instrument, Rules};

    pub(crate) fn view(mode: &str) -> View {
        let initial = snapshot(1, mode);
        View::Local(Arc::new(Directory::compile(&initial, &initial).unwrap()))
    }

    fn snapshot(version: u64, mode: &str) -> Snapshot {
        Snapshot::new(Catalog {
            version,
            assets: ["BTC", "USDT"]
                .into_iter()
                .enumerate()
                .map(|(n, code)| Asset {
                    asset_id: n as u32 + 1,
                    name: code.into(),
                    code: code.into(),
                    active: true,
                    scale: 8,
                    ..Default::default()
                })
                .collect(),
            instruments: vec![Instrument {
                instrument_id: 65535,
                symbol: "BTC_USDT".into(),
                display_name: "BTC".into(),
                underlying_asset_id: 1,
                multiplier_asset_id: 1,
                quote_asset_id: 2,
                margin_asset_id: 2,
                settlement_asset_id: 2,
                multiplier: "1".into(),
                qty_unit: "BASE_ASSET".into(),
                price_scale: 2,
                qty_scale: 6,
                product_type: "PERPETUAL".into(),
                payoff_type: "LINEAR".into(),
                lifecycle: "LISTED".into(),
                trading_mode: mode.into(),
                current_revision: version as u32,
                rules: Some(Rules {
                    tick_size: "0.01".into(),
                    min_price: "1".into(),
                    limit_qty_step: "0.000001".into(),
                    limit_min_qty: "0.000002".into(),
                    market_qty_step: "0.000002".into(),
                    market_min_qty: "0.000004".into(),
                    ..Default::default()
                }),
                ..Default::default()
            }],
        })
        .unwrap()
    }

    #[test]
    fn order_gate_uses_one_version_for_the_whole_batch() {
        use lightning_catalog::{CatalogEvent, Handler};
        let initial = snapshot(1, "OPEN");
        let (mut group, (rest, mut views)) =
            directories(&initial, Arc::new(snapshot(1, "OPEN")), 2, 2).unwrap();
        let check = |w: &OrderWorker, reduce| w.current().check("BTC_USDT", Some(100), 2, reduce);
        assert!(check(&views[0], false).is_ok());
        assert_eq!(
            views[0].current().check("BTC_USDT", None, 3, false),
            Err(OrderReason::InvalidQuantity)
        );
        assert_eq!(
            views[0].current().check("BTC_USDT", Some(99), 2, false),
            Err(OrderReason::InvalidPrice)
        );
        assert_eq!(
            views[0].current().check("NO_SUCH", None, 2, false),
            Err(OrderReason::InvalidSymbol)
        );
        for (version, mode) in [(2, "CLOSE_ONLY"), (3, "HALTED"), (4, "OPEN")] {
            assert!(
                group
                    .try_deliver(&snapshot(version, mode), &CatalogEvent::default())
                    .unwrap()
            );
            assert_eq!(
                rest.check("BTC_USDT", Some(100), 2, false).is_ok(),
                mode == "OPEN"
            );
            assert!(views[0].poll());
            assert_eq!(check(&views[0], false).is_ok(), mode == "OPEN");
            assert_eq!(check(&views[0], true).is_ok(), mode != "HALTED");
            assert_eq!(
                views[0].current().check("BTC_USDT", None, 4, true).is_ok(),
                mode == "OPEN"
            );
            assert_eq!(group.applied_version(version), version - 1);
            assert!(views[1].poll());
            assert_eq!(group.applied_version(version), version);
        }
    }

    #[test]
    fn slow_worker_blocks_delivery_but_not_current_orders() {
        let initial = Arc::new(snapshot(1, "OPEN"));
        let (mut group, (rest, mut workers)) =
            directories(&initial, initial.clone(), 2, 1).unwrap();
        let event = lightning_catalog::CatalogEvent::default();
        assert!(group.try_deliver(&snapshot(2, "HALTED"), &event).unwrap());
        assert!(workers[0].poll());
        let resume = snapshot(3, "OPEN");
        assert!(!group.try_deliver(&resume, &event).unwrap());
        assert_eq!(
            rest.check("BTC_USDT", Some(100), 2, false),
            Err(OrderReason::InstrumentNotTrading)
        );
        assert!(
            workers[1]
                .current()
                .check("BTC_USDT", Some(100), 2, false)
                .is_ok()
        );
        assert!(workers[1].poll());
        assert!(group.try_deliver(&resume, &event).unwrap());
        for w in &mut workers {
            assert_eq!(w.version(), 2);
            assert!(w.poll());
            assert_eq!(w.version(), 3);
        }
        assert_eq!(group.applied_version(3), 3);
    }

    #[test]
    fn limits_go_live_but_resume_does_not_approve_new_fees() {
        let approved = snapshot(1, "OPEN");
        let mut catalog = snapshot(2, "OPEN").catalog().clone();
        catalog.instruments[0].rules.as_mut().unwrap().limit_max_qty = Some("0.000003".into());
        let dir = Directory::compile(&Snapshot::new(catalog.clone()).unwrap(), &approved).unwrap();
        assert!(dir.check("BTC_USDT", Some(100), 3, false).is_ok());
        assert_eq!(
            dir.check("BTC_USDT", Some(100), 4, false),
            Err(OrderReason::InvalidQuantity)
        );
        for (version, mode) in [(3, "HALTED"), (4, "OPEN")] {
            catalog.version = version;
            let i = &mut catalog.instruments[0];
            i.current_revision = version as u32;
            i.trading_mode = mode.into();
            let r = i.rules.as_mut().unwrap();
            r.maker_fee_bps = Some("1".into());
            r.taker_fee_bps = Some("2".into());
            let dir =
                Directory::compile(&Snapshot::new(catalog.clone()).unwrap(), &approved).unwrap();
            assert_eq!(
                dir.check("BTC_USDT", Some(100), 2, false),
                Err(OrderReason::InstrumentNotTrading)
            );
            if mode == "OPEN" {
                assert_eq!(dir.pending, ["BTC_USDT"]);
            }
        }
    }

    #[test]
    fn approved_risk_limits_are_selected_by_id_not_by_symbol_order() {
        let mut data = snapshot(1, "OPEN").catalog().clone();
        let i = &mut data.instruments[0];
        i.rules.as_mut().unwrap().maintenance_rate_bps = Some(50);
        i.rules.as_mut().unwrap().margin_call_rate_bps = Some(75);
        i.risk_tiers = vec![lightning_catalog::RiskTier {
            tier: 1,
            max_notional: "100".into(),
            max_leverage: 10,
            initial_margin_rate: "0.1".into(),
            maintenance_margin_rate: "0.005".into(),
            maintenance_margin_deduction: "0".into(),
        }];
        let mut second = i.clone();
        second.instrument_id = 1;
        second.symbol = "OTHER_USDT".into();
        second.risk_tiers[0].max_notional = "200".into();
        data.instruments.push(second);
        let snapshot = Snapshot::new(data).unwrap();
        let limits = LeverageLimits::load(Some(&snapshot)).unwrap();
        let engine = lightning_domain::risk::RiskEngine::new();
        let rules = SymbolRules::for_symbol("BTC_USDT");
        let check = |id| limits.check(&engine, 9, id, 10_000_000_001, rules);
        assert_eq!(check(65535), Err(OrderReason::PositionLimit));
        assert_eq!(check(1), Ok(()));
        assert_eq!(check(2), Err(OrderReason::InvalidSymbol));
    }
}
