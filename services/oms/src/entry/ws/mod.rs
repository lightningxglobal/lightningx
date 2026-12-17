use crate::conn::read_actor::{ConnMarketInfo, ReadConn};
use crate::entry::order_input::{Amount, PlaceOrderInput};
use crate::entry::rest::AppState;
use axum::extract::{Request, State};
use axum::response::Response;
use dashmap::DashMap as ActorConnMap;
use fastwebsockets::{Frame, OpCode, upgrade};
use lightning_domain::counter_shard::owner_shard_for_user_id;
use lightning_domain::user::user_service;
use lightning_matching_core::order::Side;
use lightning_model::OrderStatus;
use lightning_model::{ClientOrderId, OrderReason};
use lightning_transport::aeron::counter_forward::{
    CounterForwardCancel, CounterForwardMsg, CounterForwardNewOrder, CounterForwardOrderMeta,
};
use lightning_transport::gateway_link::ws_reply::WsReplySender;
use lightning_transport::wire::ws_sbe;
use serde_json::Value;
use std::collections::HashSet;
#[cfg(test)]
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io as tio;
use tokio::sync::mpsc;

mod config;
mod depth;
mod message;
mod session;
mod trading;

use config::*;
pub use depth::*;
use message::*;
pub use session::*;
pub use trading::*;

#[cfg(test)]
mod tests {
    use super::ClientMsg;

    #[tokio::test]
    async fn inline_reply_waits_for_a_full_connection_queue() {
        use super::enqueue_inline_reply;
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        tx.try_send((vec![1], 0)).unwrap();

        let mut reply = std::pin::pin!(enqueue_inline_reply(&tx, vec![2]));
        assert!(futures::poll!(reply.as_mut()).is_pending());
        assert_eq!(rx.recv().await, Some((vec![1], 0)));
        assert!(reply.await);
        assert_eq!(rx.recv().await, Some((vec![2], 0)));

        drop(rx);
        assert!(!enqueue_inline_reply(&tx, vec![3]).await);
    }

    #[test]
    fn parse_place_order_fast_handles_pressure_shape() {
        use crate::entry::order_input::Amount;
        use lightning_domain::money::AmountAtoms;
        let msg = ClientMsg::parse(
            r#"{"type":"place_order","client_order_id":"p7-11","margin_mode":"cross","symbol":"BTC_USDT","side":"buy","order_type":"limit","price":"5000.0","qty":"0.001"}"#,
        )
        .unwrap();
        match msg {
            ClientMsg::PlaceOrder(input) => {
                assert_eq!(input.client_order_id.as_deref(), Some("p7-11"));
                assert_eq!(input.symbol, "BTC_USDT");
                assert_eq!(input.side, "buy");
                assert_eq!(input.order_type, "limit");
                assert_eq!(
                    input.price,
                    Amount::Value(AmountAtoms::from_atoms(500_000_000_000))
                );
                assert_eq!(input.qty, Amount::Value(AmountAtoms::from_atoms(100_000)));
            }
            _ => panic!("expected place_order"),
        }
    }

    /// Price and quantity are decimal strings only: a JSON number parses
    /// (fast path or full parser) to an invalid amount, rejected later.
    #[test]
    fn ws_uses_top_level_mode_and_escaped_reduce_only() {
        let Some(ClientMsg::PlaceOrder(input)) = ClientMsg::parse(
            r#"{"type":"place_order","symbol":"BTC_USDT","side":"sell","margin_mode":"cross","reduce\u005fonly":true}"#
        ) else { panic!() };
        assert!(input.reduce_only);
        let Some(ClientMsg::PlaceOrder(input)) = ClientMsg::parse(
            r#"{"type":"place_order","symbol":"BTC_USDT","side":"sell","meta":{"margin_mode":"cross"}}"#
        ) else { panic!() };
        assert_eq!(input.mode, Err(lightning_model::OrderReason::MarginModeRequired));
    }

    #[test]
    fn ws_json_numbers_parse_as_invalid_amounts() {
        use crate::entry::order_input::Amount;
        for text in [
            r#"{"type":"place_order","client_order_id":"a","margin_mode":"cross","symbol":"BTC_USDT","side":"buy","price":5000.0,"qty":"1"}"#,
            r#"{"type":"place_order","client_order_id":7,"margin_mode":"cross","symbol":"BTC_USDT","side":"buy","price":5000,"qty":"1"}"#,
        ] {
            let Some(ClientMsg::PlaceOrder(input)) = ClientMsg::parse(text) else {
                panic!("not a place order")
            };
            assert_eq!(input.price, Amount::Invalid, "{text}");
        }
        let Some(ClientMsg::PlaceOrder(input)) = ClientMsg::parse(
            r#"{"type":"place_order","client_order_id":7,"margin_mode":"cross","symbol":"BTC_USDT","side":"buy","price":"1","qty":1}"#,
        ) else {
            panic!("not a place order")
        };
        assert_eq!(
            (input.qty, input.client_order_id.as_deref()),
            (Amount::Invalid, Some(""))
        );
    }

    /// `"price": null` is an absent price on the fast path, as in the full
    /// JSON parser (a market order may send it).
    #[test]
    fn ws_json_null_price_is_absent() {
        use crate::entry::order_input::{Amount, PlaceOrderInput};
        let text = r#"{"type":"place_order","client_order_id":"a","margin_mode":"cross","symbol":"BTC_USDT","side":"buy","order_type":"market","price": null,"qty":"1"}"#;
        let Some(ClientMsg::PlaceOrder(input)) = ClientMsg::parse(text) else {
            panic!("not a place order")
        };
        assert_eq!(input.price, Amount::Absent);
        let full = PlaceOrderInput::from_json(&serde_json::from_str(text).unwrap());
        assert_eq!(full.price, input.price);
    }

    #[test]
    fn parse_cancel_order_fast_handles_pressure_shape() {
        let msg = ClientMsg::parse(r#"{"type":"cancel_order","order_id":12345}"#).unwrap();
        match msg {
            ClientMsg::CancelOrder { order_id } => assert_eq!(order_id, 12345),
            _ => panic!("expected cancel_order"),
        }
    }

    /// A binary order for an unlisted symbol still parses (no panic); the
    /// order handler then rejects the symbol.
    #[test]
    fn binary_order_for_an_unlisted_symbol_parses() {
        let bytes = lightning_transport::wire::ws_sbe::encode_client_place_order(
            9, "ZZZ_USDT", 1, 1, 100, 5, lightning_model::MarginKind::Cross, false);
        match ClientMsg::parse_binary(&bytes) {
            Some(ClientMsg::PlaceOrder(input)) => assert_eq!(input.symbol, "ZZZ_USDT"),
            _ => panic!("not a place order"),
        }
    }

    /// Binary side / tif bytes are model codes. A zero byte still parses,
    /// so the handler can answer it with its reason; the u64 client order
    /// id becomes its decimal string, 0 none.
    #[test]
    fn binary_order_distinguishes_isolated_close_and_rejects_legacy_frames() {
        use lightning_transport::wire::ws_sbe::encode_client_place_order;
        let mut bytes = encode_client_place_order(42, "BTC_USDT", 2, 1, 100, 5,
            lightning_model::MarginKind::Isolated, true);
        assert_eq!((bytes[0], bytes[19], bytes[20]), (53, 2, 1));
        let ClientMsg::PlaceOrder(input) = ClientMsg::parse_binary(&bytes).unwrap() else { panic!() };
        assert!(input.reduce_only);
        assert_eq!(input.mode, Ok(lightning_model::MarginKind::Isolated));
        bytes[20] = 2;
        let ClientMsg::PlaceOrder(input) = ClientMsg::parse_binary(&bytes).unwrap() else { panic!() };
        assert!(input.mode.is_err());
        bytes[0] = 50;
        assert!(ClientMsg::parse_binary(&bytes).is_none());
    }

    #[test]
    fn binary_order_reads_model_codes() {
        use lightning_transport::wire::ws_sbe::encode_client_place_order;
        let parse = |bytes: &[u8]| match ClientMsg::parse_binary(bytes) {
            Some(ClientMsg::PlaceOrder(input)) => input,
            _ => panic!("not a place order"),
        };
        let input = parse(&encode_client_place_order(42, "BTC_USDT", 2, 3, 100, 5, lightning_model::MarginKind::Cross, false));
        assert_eq!(
            (input.side.as_str(), input.order_type.as_str()),
            ("sell", "fok")
        );
        assert_eq!(input.client_order_id.as_deref(), Some("42"));
        let input = parse(&encode_client_place_order(0, "BTC_USDT", 1, 1, 100, 5, lightning_model::MarginKind::Cross, false));
        assert_eq!(
            (
                input.side.as_str(),
                input.order_type.as_str(),
                input.client_order_id
            ),
            ("buy", "limit", None)
        );
        let input = parse(&encode_client_place_order(1, "BTC_USDT", 0, 0, 100, 5, lightning_model::MarginKind::Cross, false));
        assert_eq!((input.side.as_str(), input.order_type.as_str()), ("", ""));
        let market = parse(&encode_client_place_order(1, "BTC_USDT", 1, 2, 0, 5, lightning_model::MarginKind::Cross, false));
        assert_eq!(market.order_type, "market");
    }
}
