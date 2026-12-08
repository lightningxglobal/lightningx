use crate::conn::read_actor::{ConnMarketInfo, ReadConn};
use crate::entry::order_input::{Amount, PlaceOrderInput};
use crate::entry::rest::AppState;
use axum::extract::{Request, State};
use axum::response::Response;
use dashmap::DashMap as ActorConnMap;
use dashmap::DashMap;
use fastwebsockets::{Frame, OpCode, upgrade};
use lightning_domain::counter_shard::owner_shard_for_user_id;
use lightning_domain::money::AccountBalance;
use lightning_domain::user::user_service;
use lightning_matching_core::engine::MatchingEngine;
use lightning_matching_core::order::{Order, Side};
use lightning_model::OrderStatus;
use lightning_model::{ClientOrderId, OrderReason};
use lightning_storage::pg::account_repository::AccountRepository;
use lightning_transport::aeron::counter_forward::{
    CounterForwardCancel, CounterForwardMsg, CounterForwardNewOrder, CounterForwardOrderMeta,
};
use lightning_transport::gateway_link::ws_reply::WsReplySender;
use lightning_transport::wire::ws_sbe;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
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
    use super::{ClientMsg, build_depth_json, market_price_band_from_levels};
    use lightning_matching_core::engine::{MatchingEngine, PoolConfig};
    use lightning_matching_core::order::{Order, Side, TimeInForce};
    use serde_json::Value;
    use std::sync::Mutex;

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

    fn empty_engine() -> Mutex<MatchingEngine> {
        Mutex::new(MatchingEngine::new(PoolConfig::default()).unwrap())
    }

    #[test]
    fn parse_place_order_fast_handles_pressure_shape() {
        use crate::entry::order_input::Amount;
        use lightning_domain::money::AmountAtoms;
        let msg = ClientMsg::parse(
            r#"{"type":"place_order","client_order_id":"p7-11","symbol":"BTC_USDT","side":"buy","order_type":"limit","price":"5000.0","qty":"0.001"}"#,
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
    fn ws_json_numbers_parse_as_invalid_amounts() {
        use crate::entry::order_input::Amount;
        for text in [
            r#"{"type":"place_order","client_order_id":"a","symbol":"BTC_USDT","side":"buy","price":5000.0,"qty":"1"}"#,
            r#"{"type":"place_order","client_order_id":7,"symbol":"BTC_USDT","side":"buy","price":5000,"qty":"1"}"#,
        ] {
            let Some(ClientMsg::PlaceOrder(input)) = ClientMsg::parse(text) else {
                panic!("not a place order")
            };
            assert_eq!(input.price, Amount::Invalid, "{text}");
        }
        let Some(ClientMsg::PlaceOrder(input)) = ClientMsg::parse(
            r#"{"type":"place_order","client_order_id":7,"symbol":"BTC_USDT","side":"buy","price":"1","qty":1}"#,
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
        let text = r#"{"type":"place_order","client_order_id":"a","symbol":"BTC_USDT","side":"buy","order_type":"market","price": null,"qty":"1"}"#;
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

    #[test]
    fn build_depth_json_empty_book_has_empty_sides() {
        let engine = empty_engine();
        let v: Value = serde_json::from_str(&build_depth_json(&engine, "BTC_USDT")).unwrap();

        assert_eq!(v["type"], "depth");
        assert_eq!(v["symbol"], "BTC_USDT");
        assert!(v["bids"].as_array().unwrap().is_empty());
        assert!(v["asks"].as_array().unwrap().is_empty());
        assert!(v["ts"].as_u64().unwrap() > 0);
    }

    #[test]
    fn build_depth_json_includes_resting_orders() {
        let engine = empty_engine();
        {
            let mut eng = engine.lock().unwrap();
            // Resting bid at 100, resting ask at 101 — won't cross.
            eng.place_order(Order::new(1, Side::Buy, 100, 2, TimeInForce::GTC, 0))
                .unwrap();
            eng.place_order(Order::new(2, Side::Sell, 101, 3, TimeInForce::GTC, 0))
                .unwrap();
        }

        let v: Value = serde_json::from_str(&build_depth_json(&engine, "BTC_USDT")).unwrap();
        let bids = v["bids"].as_array().unwrap();
        let asks = v["asks"].as_array().unwrap();

        assert_eq!(bids.len(), 1);
        assert_eq!(asks.len(), 1);
        // Each level is serialized as a [price, qty] tuple.
        assert_eq!(bids[0][0].as_f64().unwrap(), 1.0);
        assert_eq!(bids[0][1].as_f64().unwrap(), 0.000002);
        assert_eq!(asks[0][0].as_f64().unwrap(), 1.01);
        assert_eq!(asks[0][1].as_f64().unwrap(), 0.000003);
    }

    #[test]
    fn build_depth_json_propagates_symbol_argument() {
        let engine = empty_engine();
        let v: Value = serde_json::from_str(&build_depth_json(&engine, "ETH_USDT")).unwrap();
        assert_eq!(v["symbol"], "ETH_USDT");
    }

    #[test]
    fn market_margin_band_covers_the_full_requested_quantity() {
        let asks = [(100, 2), (101, 3), (102, 5)];
        assert_eq!(market_price_band_from_levels(&asks, 1), Some((100, 100)));
        assert_eq!(market_price_band_from_levels(&asks, 5), Some((100, 101)));
        assert_eq!(market_price_band_from_levels(&asks, 11), None);
    }

    /// A binary order for an unlisted symbol still parses (no panic); the
    /// order handler then rejects the symbol.
    #[test]
    fn binary_order_for_an_unlisted_symbol_parses() {
        let bytes = lightning_transport::wire::ws_sbe::encode_client_place_order(
            9, "ZZZ_USDT", 1, 1, 100, 5,
        );
        match ClientMsg::parse_binary(&bytes) {
            Some(ClientMsg::PlaceOrder(input)) => assert_eq!(input.symbol, "ZZZ_USDT"),
            _ => panic!("not a place order"),
        }
    }

    /// Binary side / tif bytes are model codes. A zero byte still parses,
    /// so the handler can answer it with its reason; the u64 client order
    /// id becomes its decimal string, 0 none.
    #[test]
    fn binary_order_reads_model_codes() {
        use lightning_transport::wire::ws_sbe::encode_client_place_order;
        let parse = |bytes: &[u8]| match ClientMsg::parse_binary(bytes) {
            Some(ClientMsg::PlaceOrder(input)) => input,
            _ => panic!("not a place order"),
        };
        let input = parse(&encode_client_place_order(42, "BTC_USDT", 2, 3, 100, 5));
        assert_eq!(
            (input.side.as_str(), input.order_type.as_str()),
            ("sell", "fok")
        );
        assert_eq!(input.client_order_id.as_deref(), Some("42"));
        let input = parse(&encode_client_place_order(0, "BTC_USDT", 1, 1, 100, 5));
        assert_eq!(
            (
                input.side.as_str(),
                input.order_type.as_str(),
                input.client_order_id
            ),
            ("buy", "limit", None)
        );
        let input = parse(&encode_client_place_order(1, "BTC_USDT", 0, 0, 100, 5));
        assert_eq!((input.side.as_str(), input.order_type.as_str()), ("", ""));
        let market = parse(&encode_client_place_order(1, "BTC_USDT", 1, 2, 0, 5));
        assert_eq!(market.order_type, "market");
    }
}
