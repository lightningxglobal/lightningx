//! The primary stamps refusals before replication. Replay never consults the
//! current directory and the standby cannot apply a change ahead of the primary.
use anyhow::{Context, Result, ensure};
use lightning_catalog::{CatalogClient, CatalogConfig, CatalogEvent, Snapshot, TradingConfig};
use lightning_domain::symbol_rules::SymbolRules;
use lightning_transport::NewOrderRequest;
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU8, AtomicU64, Ordering},
    },
};

const OPEN: u8 = 0;
const CLOSE_ONLY: u8 = 1;
const HALTED: u8 = 2;
const BLOCKED: u8 = 3;
// Invalid wire TIF, preserving the original two bits. An old decoder also
// rejects it, but reports a different reason. Do not mix protocols in a pair.
const REJECTED: u8 = 0x80;
const TIF: usize = std::mem::offset_of!(NewOrderRequest, time_in_force);
const REDUCE: usize = std::mem::offset_of!(NewOrderRequest, reduce_only);

#[inline]
pub fn denied(tif: u8) -> bool {
    tif & !3 == REJECTED
}

#[derive(Default)]
pub struct Gate {
    pub approved: u64,
    config: Option<Arc<CatalogConfig>>,
    mode: AtomicU8,
    version: AtomicU64,
}

impl Gate {
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    pub fn covers(&self, approved: u64, version: u64) -> bool {
        self.approved == approved && self.version() >= version
    }

    // Called only on a non-serving promotion, never in the order loop.
    pub fn check_promotion(&self) -> Result<()> {
        if let Some(cfg) = &self.config {
            let head = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(CatalogClient::head_version(cfg))?;
            ensure!(
                self.version() >= head,
                "catalog behind authority at promotion"
            );
        }
        Ok(())
    }

    #[inline]
    fn mark(mode: u8, tif: &mut u8, forced: bool, reducing: bool) {
        let allowed = match mode {
            CLOSE_ONLY => forced || reducing,
            HALTED => forced,
            _ => false,
        };
        if *tif <= 3 && !allowed {
            *tif |= REJECTED;
        }
    }

    #[inline]
    pub fn mark_raw(&self, body: &mut [u8; 64]) {
        let mode = self.mode.load(Ordering::Acquire);
        if mode == OPEN {
            return;
        }
        const PRICE: usize = std::mem::offset_of!(NewOrderRequest, price_ticks);
        let forced = NewOrderRequest::body_is_liquidation_ioc(body);
        let reducing =
            body[REDUCE] == 1 && i64::from_le_bytes(body[PRICE..PRICE + 8].try_into().unwrap()) > 0;
        Self::mark(mode, &mut body[TIF], forced, reducing);
    }

    #[inline]
    pub fn mark_order(&self, req: &mut NewOrderRequest) {
        let mode = self.mode.load(Ordering::Acquire);
        if mode == OPEN {
            return;
        }
        let reducing = req.reduce_only == 1 && req.price_ticks > 0;
        let forced = req.is_liquidation_ioc();
        Self::mark(mode, &mut req.time_in_force, forced, reducing);
    }
}

pub async fn start(
    symbols: &[String],
) -> Result<(Option<CatalogClient>, HashMap<String, Arc<Gate>>)> {
    let Some(path) = std::env::var_os("CATALOG_CONFIG") else {
        ensure!(
            std::env::var("TEST_STATIC_TRADING_RULES").as_deref() == Ok("1"),
            "matcher requires CATALOG_CONFIG"
        );
        return Ok((
            None,
            symbols
                .iter()
                .map(|s| (s.clone(), Arc::default()))
                .collect(),
        ));
    };
    let config: TradingConfig = serde_json::from_slice(&std::fs::read(path)?)?;
    let approved = config.approved().await?;
    let rules = lightning_catalog::trading_rules(&approved)?;
    let source = Arc::new(config.catalog.clone());
    let mut gates = HashMap::new();
    for symbol in symbols {
        ensure!(
            rules.contains_key(symbol),
            "unapproved matcher symbol {symbol}"
        );
        gates.insert(
            symbol.clone(),
            Arc::new(Gate {
                approved: approved.version(),
                config: Some(source.clone()),
                ..Default::default()
            }),
        );
    }
    let updates = gates.clone();
    let apply = move |snapshot: &Snapshot| {
        for (symbol, gate) in &updates {
            let mode = match snapshot.instrument_by_symbol(symbol) {
                Some(i)
                    if approved
                        .instrument_by_symbol(symbol)
                        .is_some_and(|old| lightning_catalog::trading_compatible(old, i)) =>
                {
                    match i.trading_mode.as_str() {
                        "OPEN" => OPEN,
                        "CLOSE_ONLY" => CLOSE_ONLY,
                        "HALTED" => HALTED,
                        _ => BLOCKED,
                    }
                }
                _ => BLOCKED,
            };
            gate.mode.store(mode, Ordering::Release);
            gate.version.store(snapshot.version(), Ordering::Release);
        }
    };
    let (client, ()) = CatalogClient::start_with(config.catalog, 0, move |initial| {
        apply(initial);
        Ok((
            move |snapshot: &Snapshot, _: &CatalogEvent| {
                apply(snapshot);
                Ok(true)
            },
            (),
        ))
    })
    .await?;
    let head = CatalogClient::head_version(&source).await?;
    ensure!(
        gates.values().all(|g| g.version() >= head),
        "catalog behind authority at startup"
    );
    SymbolRules::install_trading_rules(rules).context("install matcher units")?;
    Ok((Some(client), gates))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_primary_records_decision_and_preserves_original_tif() {
        let gate = Gate::default();
        let mut body = [0; 64];
        body[TIF] = 1;
        gate.mark_raw(&mut body);
        assert_eq!(body[TIF], 1);
        gate.mode.store(CLOSE_ONLY, Ordering::Release);
        body[std::mem::offset_of!(NewOrderRequest, price_ticks)] = 1;
        body[REDUCE] = 1;
        gate.mark_raw(&mut body);
        assert_eq!(body[TIF], 1);
        body[REDUCE] = 0;
        gate.mark_raw(&mut body);
        assert_eq!(body[TIF], REJECTED | 1);
        gate.mode.store(OPEN, Ordering::Release);
        assert!(denied(body[TIF]));
        assert_eq!(body[TIF] & !REJECTED, 1);
        assert!(!denied(255));
        gate.mode.store(HALTED, Ordering::Release);
        body[TIF] = 2;
        body[REDUCE] = 1;
        gate.mark_raw(&mut body);
        assert_eq!(body[TIF], REJECTED | 2);
    }

    #[test]
    fn ordinary_and_managed_inputs_record_the_same_restriction() {
        let gate = Gate::default();
        let mut req = NewOrderRequest {
            client_order_id: 1,
            participant_id: 4,
            price_ticks: 0,
            quantity_lots: 1,
            side: 0,
            time_in_force: 1,
            response_stream_id: 2,
            reduce_only: 1,
            _pad: [0; 9],
            symbol: [0; 16],
        };
        gate.mode.store(CLOSE_ONLY, Ordering::Release);
        let mut forced = req.with_forced_liquidation();
        gate.mark_order(&mut forced);
        assert_eq!(forced.time_in_force, 1);
        for (mode, order, reject) in [
            (HALTED, forced, false),
            (HALTED, req, true),
            (
                HALTED,
                NewOrderRequest {
                    time_in_force: 0,
                    ..forced
                },
                true,
            ),
            (BLOCKED, forced, true),
        ] {
            gate.mode.store(mode, Ordering::Release);
            let mut order = order;
            let mut bytes = [0; 72];
            lightning_transport::wire::sbe::encode_new_order(&order, &mut bytes).unwrap();
            let mut raw: [u8; 64] = bytes[8..].try_into().unwrap();
            gate.mark_raw(&mut raw);
            gate.mark_order(&mut order);
            assert_eq!(raw[TIF], order.time_in_force);
            assert_eq!(denied(raw[TIF]), reject);
        }
        gate.mode.store(CLOSE_ONLY, Ordering::Release);
        let mut wire = [0; 72];
        lightning_transport::wire::sbe::encode_new_order(&req, &mut wire).unwrap();
        let mut body: [u8; 64] = wire[8..].try_into().unwrap();
        gate.mark_raw(&mut body);
        gate.mark_order(&mut req);
        assert_eq!(body[TIF], req.time_in_force);
        assert!(denied(req.time_in_force));
        assert_eq!(
            crate::matching::decode_new_order(&req),
            Err(lightning_model::OrderReason::InstrumentNotTrading)
        );
    }

    #[test]
    fn lagging_standby_cannot_cover_the_cut() {
        let gate = Gate::default();
        gate.version.store(8, Ordering::Release);
        assert!(!gate.covers(0, 9));
        assert!(!gate.covers(1, 8));
        assert!(gate.covers(0, 8));
    }
}
