//! Matching engine, order book, and market data types.

pub mod book;
pub mod engine;
pub mod error;
pub mod event;
pub mod market_data;
pub mod order;
pub mod recovery;
pub mod snapshot;
pub mod time_provider;
pub mod trade;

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
