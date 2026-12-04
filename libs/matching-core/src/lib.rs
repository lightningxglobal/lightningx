//! Matching engine, order book, and market data types.

pub mod matching;

pub use matching::engine;
pub use matching::error;
pub use matching::event;
pub use matching::list_pool;
pub use matching::market_data;
pub use matching::order;
pub use matching::orderbook;
pub use matching::orderbook_impl;
pub use matching::pools;
pub use matching::skiplist;
pub use matching::snapshot;
pub use matching::time_provider;
pub use matching::trade;

#[cfg(test)]
mod boundary_tests;

#[cfg(test)]
mod type_tests {
    use crate::order::{Order, Side, TimeInForce};
    use crate::snapshot::DepthSnapshot;

    #[test]
    fn test_order_creation() {
        let order = Order::new(1, Side::Buy, 50000, 10, TimeInForce::GTC, 0);
        assert_eq!(order.id, 1);
        assert_eq!(order.side, Side::Buy);
        assert_eq!(order.price_ticks, 50000);
        assert_eq!(order.quantity_lots, 10);
        assert_eq!(order.filled_lots, 0);
    }

    #[test]
    fn test_order_remaining() {
        let mut order = Order::new(1, Side::Buy, 50000, 10, TimeInForce::GTC, 0);
        assert_eq!(order.remaining_lots(), 10);
        order.filled_lots = 5;
        assert_eq!(order.remaining_lots(), 5);
    }

    #[test]
    fn test_order_is_filled() {
        let mut order = Order::new(1, Side::Buy, 50000, 10, TimeInForce::GTC, 0);
        assert!(!order.is_filled());
        order.filled_lots = 10;
        assert!(order.is_filled());
    }

    #[test]
    fn test_depth_snapshot_creation() {
        let snapshot = DepthSnapshot::new(1000000, 1);
        assert_eq!(snapshot.timestamp, 1000000);
        assert_eq!(snapshot.sequence, 1);
        assert_eq!(snapshot.num_bids, 0);
        assert_eq!(snapshot.num_asks, 0);
    }

    #[test]
    fn test_depth_snapshot_add_levels() {
        let mut snapshot = DepthSnapshot::new(1000000, 1);

        // Add bids
        for i in 0..3 {
            let _ = snapshot.add_bid(50000.0 - i as f64, 10.0 + i as f64);
        }
        assert_eq!(snapshot.num_bids, 3);

        // Add asks
        for i in 0..3 {
            let _ = snapshot.add_ask(50000.0 + i as f64, 10.0 + i as f64);
        }
        assert_eq!(snapshot.num_asks, 3);
    }
}
