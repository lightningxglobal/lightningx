//! Admission restrictions apply independently to every submission.
use anyhow::{Context, Result};
use arc_swap::ArcSwapOption;
use lightning_catalog::{CatalogClient, CatalogEvent, Snapshot, TradingConfig, trading_compatible};
use lightning_transport::wire::ws_sbe;
use std::{collections::HashMap, sync::Arc};

pub(super) type Admission = Arc<ArcSwapOption<Restrictions>>;

enum Mode {
    Halted,
    CloseOnly,
}

pub(super) struct Restrictions(HashMap<String, Mode>);

pub(super) async fn start() -> Result<(CatalogClient, Admission)> {
    let path = std::env::var_os("CATALOG_CONFIG").context("gateway requires CATALOG_CONFIG")?;
    let config: TradingConfig = serde_json::from_slice(&std::fs::read(path)?)?;
    let approved = config.approved().await?;
    CatalogClient::start_with(config.catalog, 0, move |initial| {
        let table = Arc::new(ArcSwapOption::from(Restrictions::compile(&approved, initial)));
        let updates = table.clone();
        Ok((move |next: &Snapshot, _: &CatalogEvent| {
            updates.store(Restrictions::compile(&approved, next));
            Ok(true)
        }, table))
    }).await
}

impl Restrictions {
    fn compile(approved: &Snapshot, next: &Snapshot) -> Option<Arc<Self>> {
        let mut modes = HashMap::new();
        for i in next.instruments() {
            let mode = if i.trading_mode == "HALTED" || !approved.instrument(i.instrument_id as u16)
                .is_some_and(|old| trading_compatible(old, i)) {
                Mode::Halted
            } else if i.trading_mode == "CLOSE_ONLY" {
                Mode::CloseOnly
            } else {
                continue;
            };
            modes.insert(i.symbol.clone(), mode);
        }
        for i in approved.listed_instruments() {
            if next.instrument(i.instrument_id as u16).is_none() {
                modes.insert(i.symbol.clone(), Mode::Halted);
            }
        }
        (!modes.is_empty()).then(|| Arc::new(Self(modes)))
    }

    pub(super) fn binary(&self, bytes: &[u8]) -> bool {
        matches!(ws_sbe::decode_client_place_order(bytes),
            Some((_, symbol, .., reduce)) if match self.0.get(ws_sbe::sym8_to_str(&symbol)) {
                Some(Mode::Halted) => true,
                Some(Mode::CloseOnly) => reduce != 1,
                None => false,
            })
    }

    pub(super) fn json(&self, bytes: &[u8], websocket: bool) -> bool {
        #[derive(serde::Deserialize)]
        struct Order<'a> {
            symbol: &'a str,
            r#type: Option<&'a str>,
            #[serde(default)]
            reduce_only: bool,
        }
        let Ok(order) = serde_json::from_slice::<Order>(bytes) else { return false };
        if websocket && order.r#type != Some("place_order") {
            return false;
        }
        match self.0.get(order.symbol) {
            Some(Mode::Halted) => true,
            Some(Mode::CloseOnly) => !order.reduce_only,
            None => false,
        }
    }
}

// Only decode the optional label on the local rejection path.
pub(super) fn rejection(bytes: &[u8], text: bool) -> Vec<u8> {
    use lightning_model::{ClientOrderId, OrderReason};
    let label = if text {
        serde_json::from_slice::<serde_json::Value>(bytes).ok()
            .and_then(|v| ClientOrderId::parse(v.get("client_order_id")?.as_str()?).ok())
    } else {
        ws_sbe::decode_client_place_order(bytes)
            .filter(|(id, ..)| *id != 0)
            .and_then(|(id, ..)| ClientOrderId::parse(&id.to_string()).ok())
    };
    ws_sbe::encode_order_rejected(OrderReason::InstrumentNotTrading, label.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restrictions_cover_repeated_labels_and_preserve_batches_cancels_and_reductions() {
        let gate = Restrictions(HashMap::from([("BTC_USDT".into(), Mode::Halted), ("ETH_USDT".into(), Mode::CloseOnly)]));
        let binary = |id| ws_sbe::encode_client_place_order(id, "BTC_USDT", 1, 1, 100, 1, lightning_model::MarginKind::Cross, false);
        assert!(gate.binary(&binary(0)));
        assert!(gate.binary(&binary(3)));
        for reply in [rejection(&binary(3), false), rejection(br#"{"client_order_id":"3"}"#, true)] {
            let (reason, label) = ws_sbe::decode_order_rejected(&reply).unwrap();
            assert_eq!(reason, lightning_model::OrderReason::InstrumentNotTrading);
            assert_eq!(label.unwrap().as_str(), "3");
        }
        assert!(!gate.binary(&ws_sbe::encode_client_cancel_order(7)));
        assert!(!gate.binary(&binary(0)[..10]));
        assert!(gate.json(br#"{"type":"place_order","symbol":"BTC_USDT"}"#, true));
        assert!(!gate.json(br#"{"type":"cancel_symbol","symbol":"BTC_USDT"}"#, true));
        assert!(!gate.json(br#"{"type":"place_orders","orders":[{"symbol":"BTC_USDT"}]}"#, true));
        assert!(gate.json(br#"{"type":"place_order","symbol":"BTC_USDT","client_order_id":"7"}"#, true));
        assert!(gate.json(br#"{"symbol":"BTC_USDT","client_order_id":"7"}"#, false));
        assert!(gate.json(br#"{"symbol":"BTC_USDT","reduce_only":true}"#, false));
        assert!(gate.json(br#"{"symbol":"ETH_USDT"}"#, false));
        assert!(!gate.json(br#"{"symbol":"ETH_USDT","reduce_only":true}"#, false));
        assert!(!gate.json(br#"{"symbol":"SOL_USDT"}"#, false));
        assert!(!gate.json(br#"{"type":"place_order","symbol":"ETH_USDT","reduce_only":true}"#, true));
        assert!(!gate.json(b"malformed", false));
    }
}
