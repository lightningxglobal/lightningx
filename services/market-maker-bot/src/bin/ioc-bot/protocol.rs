use anyhow::{Context, Result, bail, ensure};
use lightning_model::OrderStatus;
use lightning_transport::wire::ws_sbe;
use serde_json::{Value, json};

#[derive(Default)]
pub struct Gate {
    pub market: crate::catalog::Market,
    pending: Option<String>,
    sell: bool,
}

impl Gate {
    pub fn place(&mut self, depth: &[u8], id: &str, symbol: &str, qty: &str) -> Option<Value> {
        if self.pending.is_some() || ws_sbe::decode_broadcast_symbol(depth)? != symbol {
            return None;
        }
        let price =
            ws_sbe::decode_best_price(depth, !self.sell).filter(|p| p.is_finite() && *p > 0.0)?;
        use lightning_domain::money::AmountAtoms;
        let grid = self.market.grid()?;
        let price = AmountAtoms::from_f64_round(price).ok()?;
        if !grid.allows(
            price.atoms(),
            AmountAtoms::from_decimal_str(qty).ok()?.atoms(),
        ) {
            return None;
        }
        let side = if self.sell { "sell" } else { "buy" };
        self.pending = Some(id.to_owned());
        Some(json!({"type":"place_orders","batch_id":id,"orders":[{
            "client_order_id":id,"margin_mode":"cross","symbol":symbol,"side":side,"order_type":"limit",
            "time_in_force":"ioc","price":price.to_decimal_string(),"qty":qty
        }]}))
    }

    pub fn receive(&mut self, frame: &[u8]) -> Result<()> {
        match ws_sbe::decode_msg_type(frame) {
            Some(ws_sbe::ERROR_MSG | ws_sbe::AUTH_ERROR | ws_sbe::ORDER_REJECTED) => {
                bail!("gateway error or rejection")
            }
            Some(ws_sbe::ORDERS_PLACED) => {
                // One 25-byte header and one 24-byte result. ACK never releases the gate.
                ensure!(frame.len() == 49, "invalid single-order ACK");
                ensure!(frame[41] != OrderStatus::Rejected.code(), "IOC rejected");
            }
            Some(ws_sbe::ORDER_UPDATE) => {
                let event = ws_sbe::decode_order_update(frame).context("invalid ORDER_UPDATE")?;
                let Some(id) = self.pending.as_deref() else {
                    return Ok(());
                };
                if event.client_order_id.as_ref().map(|c| c.as_str()) != Some(id) {
                    return Ok(());
                }
                if matches!(event.status, OrderStatus::Filled | OrderStatus::Canceled) {
                    tracing::info!(
                        id,
                        order_id = event.order_id,
                        filled = event.filled_qty,
                        status = ?event.status,
                        "IOC finished"
                    );
                    self.pending = None;
                    self.sell = !self.sell;
                } else if event.status.is_terminal() {
                    bail!("IOC {id} ended with {:?}", event.status);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_model::ClientOrderId;

    fn update(client: &str, status: OrderStatus) -> Vec<u8> {
        ws_sbe::encode_order_update(&ws_sbe::WsOrderUpdate {
            margin_mode: Some(lightning_model::MarginKind::Cross),
            order_id: 42,
            client_order_id: Some(ClientOrderId::parse(client).unwrap()),
            status,
            reason: None,
            filled_qty: 0.001,
            last_fill_price: 100.0,
            ts_ms: 0,
            trade_id: 1,
        })
    }

    #[test]
    fn partial_fill_waits_for_current_cancel() {
        let mut gate = Gate {
            market: crate::catalog::test_market(),
            ..Default::default()
        };
        let depth = ws_sbe::encode_depth(1, "BTC_USDT", &[(99., 1.)], &[(4683002.0 * 0.01, 1.)]);
        let id = "0000000000000001";
        let first = gate.place(&depth, id, "BTC_USDT", "2").unwrap();
        assert_eq!(first["orders"][0]["price"], "46830.02");
        assert_eq!(first["orders"][0]["time_in_force"], "ioc");
        let mut ack = vec![0; 49];
        ack[0] = ws_sbe::ORDERS_PLACED;
        ack[1..17].copy_from_slice(id.as_bytes());
        ack[17] = 1;
        ack[41] = OrderStatus::Canceled.code();
        gate.receive(&ack).unwrap();
        ack[41] = OrderStatus::Rejected.code();
        assert!(gate.receive(&ack).is_err());
        gate.receive(&update("other", OrderStatus::Canceled))
            .unwrap();
        gate.receive(&update(id, OrderStatus::PartiallyFilled))
            .unwrap();
        assert!(gate.place(&depth, "next", "BTC_USDT", "2").is_none());
        gate.receive(&update(id, OrderStatus::Canceled)).unwrap();
        let second = gate.place(&depth, "next", "BTC_USDT", "2").unwrap();
        assert_eq!(second["orders"][0]["price"], "99");
        gate.receive(&update(id, OrderStatus::Canceled)).unwrap();
        assert!(gate.place(&depth, "third", "BTC_USDT", "2").is_none());
    }

    #[test]
    fn filled_or_zero_fill_cancel_releases_exactly_one_order() {
        let depth = ws_sbe::encode_depth(1, "BTC_USDT", &[(99., 1.)], &[(100., 1.)]);
        let mut gate = Gate {
            market: crate::catalog::test_market(),
            ..Default::default()
        };
        let id = "0000000000000001";
        gate.place(&depth, id, "BTC_USDT", "0.001").unwrap();
        let mut ack = vec![0; 49];
        ack[0] = ws_sbe::ORDERS_PLACED;
        ack[1..17].copy_from_slice(id.as_bytes());
        ack[17] = 1;
        ack[41] = OrderStatus::Filled.code();
        gate.receive(&ack).unwrap();
        assert!(gate.place(&depth, "b", "BTC_USDT", "0.001").is_none());

        let filled = update(id, OrderStatus::Filled);
        gate.receive(&filled).unwrap();
        let sell = gate.place(&depth, "b", "BTC_USDT", "0.001").unwrap();
        assert_eq!(sell["orders"][0]["side"], "sell");
        gate.receive(&filled).unwrap();
        assert!(gate.place(&depth, "c", "BTC_USDT", "0.001").is_none());

        let mut canceled =
            ws_sbe::decode_order_update(&update("b", OrderStatus::Canceled)).unwrap();
        canceled.filled_qty = 0.0;
        canceled.last_fill_price = 0.0;
        canceled.trade_id = 0;
        gate.receive(&ws_sbe::encode_order_update(&canceled))
            .unwrap();
        let buy = gate.place(&depth, "c", "BTC_USDT", "0.001").unwrap();
        assert_eq!(buy["orders"][0]["side"], "buy");
    }

    #[test]
    fn empty_ask_skips_and_rejection_stops() {
        let mut gate = Gate {
            market: crate::catalog::test_market(),
            ..Default::default()
        };
        assert!(
            gate.place(
                &ws_sbe::encode_depth(1, "BTC_USDT", &[], &[]),
                "a",
                "BTC_USDT",
                "2"
            )
            .is_none()
        );
        let depth = ws_sbe::encode_depth(1, "BTC_USDT", &[], &[(4683002.0 * 0.01, 1.)]);
        gate.place(&depth, "a", "BTC_USDT", "2").unwrap();
        assert!(gate.receive(&update("a", OrderStatus::Rejected)).is_err());
    }
}

#[test]
fn missing_rules_do_not_start_an_ioc() {
    let depth = ws_sbe::encode_depth(1, "BTC_USDT", &[], &[(50000., 1.)]);
    let mut gate = Gate::default();
    assert!(gate.place(&depth, "a", "BTC_USDT", "0.001").is_none());
    assert!(gate.pending.is_none());
}
