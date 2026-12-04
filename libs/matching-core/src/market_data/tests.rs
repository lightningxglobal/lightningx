use super::*;

// ===== 对齐和大小测试 =====

#[test]
fn test_trade_event_alignment() {
    assert_eq!(std::mem::align_of::<TradeEvent>(), 64);
}

#[test]
fn test_depth_snapshot_event_alignment() {
    assert_eq!(std::mem::align_of::<DepthSnapshotEvent>(), 64);
    assert!(std::mem::size_of::<DepthSnapshotEvent>() >= 704); // 至少704字节
}

#[test]
fn test_depth50_snapshot_event_alignment() {
    assert_eq!(std::mem::align_of::<Depth50SnapshotEvent>(), 64);
    assert!(std::mem::size_of::<Depth50SnapshotEvent>() >= 1728);
}

#[test]
fn test_level2_snapshot_event_alignment() {
    assert_eq!(std::mem::align_of::<Level2SnapshotEvent>(), 64);
    assert!(std::mem::size_of::<Level2SnapshotEvent>() >= 12928);
}

#[test]
fn test_market_data_config_alignment() {
    assert_eq!(std::mem::align_of::<MarketDataConfig>(), 64);
    assert!(std::mem::size_of::<MarketDataConfig>() >= 64);
}

#[test]
fn test_depth_snapshot_event_copy_and_plain() {
    let evt1 = DepthSnapshotEvent::new(1000, 1);
    let evt2 = evt1; // Copy should work
    assert_eq!(evt1.timestamp, evt2.timestamp);
}

#[test]
fn test_depth_snapshot_event_default() {
    let evt = DepthSnapshotEvent::default();
    assert_eq!(evt.timestamp, 0);
    assert_eq!(evt.sequence, 0);
    assert_eq!(evt.num_bids, 0);
    assert_eq!(evt.num_asks, 0);
}

#[test]
fn test_market_data_config_default() {
    let cfg = MarketDataConfig::default();
    assert_eq!(cfg.shallow_sample_interval_ns, 10_000_000); // 10ms
    assert_eq!(cfg.enable_depth_increments, false);
    assert_eq!(cfg.depth50_interval_ns, 50_000_000); // 50ms
    assert_eq!(cfg.level2_interval_ns, 100_000_000); // 100ms
}

#[test]
fn test_trade_event_size() {
    // Structure content is 65 bytes (8*8 fields + 1 byte Side)
    // With align(64), allocated size is 128 bytes (next multiple of 64)
    // This is expected behavior for cache-line aligned structures
    let size = std::mem::size_of::<TradeEvent>();
    println!("TradeEvent size: {}", size);
    assert!(
        size >= 64 && size <= 128,
        "TradeEvent size {} should be 64-128 bytes",
        size
    );
}

#[test]
fn test_bbo_snapshot_alignment() {
    assert_eq!(std::mem::align_of::<BBOSnapshot>(), 64);
}

#[test]
fn test_bbo_snapshot_size() {
    // 8 (timestamp) + 8 (sequence) + 8 (best_bid_price) + 8 (best_bid_qty)
    // + 8 (best_ask_price) + 8 (best_ask_qty) + 2 (bid_level_count) + 2 (ask_level_count)
    // + 12 (padding) = 64 bytes
    let size = std::mem::size_of::<BBOSnapshot>();
    println!("BBOSnapshot size: {}", size);
    assert_eq!(size, 64, "BBOSnapshot should be 64 bytes, got {}", size);
}

#[test]
fn test_level2_snapshot_alignment() {
    assert_eq!(std::mem::align_of::<Level2Snapshot>(), 64);
}

#[test]
fn test_level2_snapshot_size() {
    let size = std::mem::size_of::<Level2Snapshot>();
    println!("Level2Snapshot size: {}", size);
    // 8 (ts) + 8 (seq) + 10*16 (bids) + 10*16 (asks) + 2 (num_bids) + 2 (num_asks) + 12 (padding)
    // = 8 + 8 + 160 + 160 + 2 + 2 + 12 = 352
    assert!(
        size <= 384,
        "Level2Snapshot size {} should be reasonable",
        size
    );
}

#[test]
fn test_aggregate_trade_alignment() {
    assert_eq!(std::mem::align_of::<AggregateTrade>(), 64);
}

#[test]
fn test_aggregate_trade_size() {
    // 8 (start_time) + 8 (end_time) + 8 (sequence) + 8 (open) + 8 (close)
    // + 8 (high) + 8 (low) + 8 (volume) + 8 (quote_asset_volume) + 8 (trade_count)
    // = 80 bytes, with align(64) this becomes 128 bytes (next multiple)
    let size = std::mem::size_of::<AggregateTrade>();
    println!("AggregateTrade size: {}", size);
    assert!(
        size == 80 || size == 128,
        "AggregateTrade size {} should be 80 or 128 bytes",
        size
    );
}

#[test]
fn test_statistics_24h_alignment() {
    assert_eq!(std::mem::align_of::<Statistics24h>(), 64);
}

#[test]
fn test_statistics_24h_size() {
    let size = std::mem::size_of::<Statistics24h>();
    println!("Statistics24h size: {}", size);
    // 8*4 (timestamps) + 8*7 (f64 prices/volumes) + 8*3 (trade IDs) + 8 (count)
    // = 32 + 56 + 24 + 8 = 120
    assert!(
        size <= 192,
        "Statistics24h size {} should be reasonable",
        size
    );
}

// ===== TradeEvent 测试 =====

#[test]
fn test_trade_event_creation() {
    let event = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50000.0,
        10.5,
        Side::Buy,
        1001,
        2001,
    );

    assert_eq!(event.sequence, 1);
    assert_eq!(event.order_id, 100);
    assert_eq!(event.maker_order_id, 99);
    assert_eq!(event.timestamp, 1_000_000_000);
    assert_eq!(event.price, 50000.0);
    assert_eq!(event.quantity, 10.5);
    assert_eq!(event.side, Side::Buy);
    assert_eq!(event.taker_id, 1001);
    assert_eq!(event.maker_id, 2001);
}

#[test]
fn test_trade_event_default() {
    let event = TradeEvent::default();
    assert_eq!(event.sequence, 0);
    assert_eq!(event.order_id, 0);
    assert_eq!(event.price, 0.0);
}

// ===== BBOSnapshot 测试 =====

#[test]
fn test_bbo_snapshot_creation() {
    let snapshot = BBOSnapshot::new(1_000_000_000, 1, 50000.0, 10.0, 50001.0, 20.0, 5, 5);

    assert_eq!(snapshot.timestamp, 1_000_000_000);
    assert_eq!(snapshot.sequence, 1);
    assert_eq!(snapshot.best_bid_price, 50000.0);
    assert_eq!(snapshot.best_bid_qty, 10.0);
    assert_eq!(snapshot.best_ask_price, 50001.0);
    assert_eq!(snapshot.best_ask_qty, 20.0);
    assert_eq!(snapshot.bid_level_count, 5);
    assert_eq!(snapshot.ask_level_count, 5);
}

#[test]
fn test_bbo_snapshot_mid_price() {
    let snapshot = BBOSnapshot::new(1_000_000_000, 1, 50000.0, 10.0, 50002.0, 20.0, 5, 5);
    assert_eq!(snapshot.mid_price(), 50001.0);
}

#[test]
fn test_bbo_snapshot_spread() {
    let snapshot = BBOSnapshot::new(1_000_000_000, 1, 50000.0, 10.0, 50002.0, 20.0, 5, 5);
    assert_eq!(snapshot.spread(), 2.0);
}

#[test]
fn test_bbo_snapshot_default() {
    let snapshot = BBOSnapshot::default();
    assert_eq!(snapshot.timestamp, 0);
    assert_eq!(snapshot.sequence, 0);
    assert_eq!(snapshot.best_bid_price, 0.0);
}

// ===== PriceLevel 测试 =====

#[test]
fn test_price_level_creation() {
    let level = PriceLevel::new(50000.0, 10.0);
    assert_eq!(level.price, 50000.0);
    assert_eq!(level.quantity, 10.0);
}

#[test]
fn test_price_level_default() {
    let level = PriceLevel::default();
    assert_eq!(level.price, 0.0);
    assert_eq!(level.quantity, 0.0);
}

// ===== Level2Snapshot 测试 =====

#[test]
fn test_level2_snapshot_creation() {
    let snapshot = Level2Snapshot::new(1_000_000_000, 1);

    assert_eq!(snapshot.timestamp, 1_000_000_000);
    assert_eq!(snapshot.sequence, 1);
    assert_eq!(snapshot.num_bids, 0);
    assert_eq!(snapshot.num_asks, 0);
}

#[test]
fn test_level2_snapshot_add_bids() {
    let mut snapshot = Level2Snapshot::new(1_000_000_000, 1);

    // Add 3 bids in descending price order
    assert!(snapshot.add_bid(50000.0, 10.0));
    assert!(snapshot.add_bid(49999.0, 20.0));
    assert!(snapshot.add_bid(49998.0, 30.0));

    assert_eq!(snapshot.num_bids, 3);
    assert_eq!(snapshot.bids[0].price, 50000.0);
    assert_eq!(snapshot.bids[0].quantity, 10.0);
    assert_eq!(snapshot.bids[1].price, 49999.0);
    assert_eq!(snapshot.bids[1].quantity, 20.0);
}

#[test]
fn test_level2_snapshot_add_asks() {
    let mut snapshot = Level2Snapshot::new(1_000_000_000, 1);

    // Add 3 asks in ascending price order
    assert!(snapshot.add_ask(50001.0, 10.0));
    assert!(snapshot.add_ask(50002.0, 20.0));
    assert!(snapshot.add_ask(50003.0, 30.0));

    assert_eq!(snapshot.num_asks, 3);
    assert_eq!(snapshot.asks[0].price, 50001.0);
    assert_eq!(snapshot.asks[1].price, 50002.0);
}

#[test]
fn test_level2_snapshot_max_levels() {
    let mut snapshot = Level2Snapshot::new(1_000_000_000, 1);

    // Add 10 bids
    for i in 0..10 {
        assert!(snapshot.add_bid(50000.0 - i as f64, (i + 1) as f64 * 10.0));
    }

    // 11th bid should fail
    assert!(!snapshot.add_bid(49990.0, 110.0));
    assert_eq!(snapshot.num_bids, 10);
}

#[test]
fn test_level2_snapshot_best_bid() {
    let mut snapshot = Level2Snapshot::new(1_000_000_000, 1);
    assert!(snapshot.best_bid().is_none());

    snapshot.add_bid(50000.0, 10.0);
    let best = snapshot.best_bid().unwrap();
    assert_eq!(best.price, 50000.0);
    assert_eq!(best.quantity, 10.0);
}

#[test]
fn test_level2_snapshot_best_ask() {
    let mut snapshot = Level2Snapshot::new(1_000_000_000, 1);
    assert!(snapshot.best_ask().is_none());

    snapshot.add_ask(50001.0, 20.0);
    let best = snapshot.best_ask().unwrap();
    assert_eq!(best.price, 50001.0);
    assert_eq!(best.quantity, 20.0);
}

#[test]
fn test_level2_snapshot_clear() {
    let mut snapshot = Level2Snapshot::new(1_000_000_000, 1);
    snapshot.add_bid(50000.0, 10.0);
    snapshot.add_ask(50001.0, 20.0);

    assert_eq!(snapshot.num_bids, 1);
    assert_eq!(snapshot.num_asks, 1);

    snapshot.clear();
    assert_eq!(snapshot.num_bids, 0);
    assert_eq!(snapshot.num_asks, 0);
}

// ===== AggregateTrade 测试 =====

#[test]
fn test_aggregate_trade_creation() {
    let trade = AggregateTrade::new(1_000_000_000, 2_000_000_000, 1);

    assert_eq!(trade.start_time, 1_000_000_000);
    assert_eq!(trade.end_time, 2_000_000_000);
    assert_eq!(trade.sequence, 1);
    assert_eq!(trade.volume, 0.0);
    assert_eq!(trade.trade_count, 0);
}

#[test]
fn test_aggregate_trade_init_with_first_trade() {
    let mut trade = AggregateTrade::new(1_000_000_000, 2_000_000_000, 1);
    trade.init_with_first_trade(50000.0, 10.0);

    assert_eq!(trade.open, 50000.0);
    assert_eq!(trade.close, 50000.0);
    assert_eq!(trade.high, 50000.0);
    assert_eq!(trade.low, 50000.0);
    assert_eq!(trade.volume, 10.0);
    assert_eq!(trade.quote_asset_volume, 500000.0);
    assert_eq!(trade.trade_count, 1);
}

#[test]
fn test_aggregate_trade_update() {
    let mut trade = AggregateTrade::new(1_000_000_000, 2_000_000_000, 1);
    trade.init_with_first_trade(50000.0, 10.0);

    trade.update_with_trade(50100.0, 5.0);
    assert_eq!(trade.close, 50100.0);
    assert_eq!(trade.high, 50100.0);
    assert_eq!(trade.low, 50000.0);
    assert_eq!(trade.volume, 15.0);
    assert_eq!(trade.quote_asset_volume, 750500.0);
    assert_eq!(trade.trade_count, 2);

    trade.update_with_trade(49900.0, 8.0);
    assert_eq!(trade.close, 49900.0);
    assert_eq!(trade.high, 50100.0);
    assert_eq!(trade.low, 49900.0);
    assert_eq!(trade.volume, 23.0);
    assert_eq!(trade.trade_count, 3);
}

#[test]
fn test_aggregate_trade_vwap() {
    let mut trade = AggregateTrade::new(1_000_000_000, 2_000_000_000, 1);
    trade.init_with_first_trade(50000.0, 10.0);
    trade.update_with_trade(50200.0, 10.0);

    let vwap = trade.vwap();
    assert_eq!(vwap, 50100.0);
}

// ===== Statistics24h 测试 =====

#[test]
fn test_statistics_24h_creation() {
    let stats = Statistics24h::new(1_000_000_000);

    assert_eq!(stats.timestamp, 1_000_000_000);
    assert_eq!(stats.price_24h_high, 0.0);
    assert_eq!(stats.price_24h_low, 0.0);
    assert_eq!(stats.volume_24h, 0.0);
}

#[test]
fn test_statistics_24h_update_price_range() {
    let mut stats = Statistics24h::new(1_000_000_000);

    stats.update_price_range(50000.0);
    assert_eq!(stats.price_24h_high, 50000.0);
    assert_eq!(stats.price_24h_low, 50000.0);

    stats.update_price_range(51000.0);
    assert_eq!(stats.price_24h_high, 51000.0);
    assert_eq!(stats.price_24h_low, 50000.0);

    stats.update_price_range(49000.0);
    assert_eq!(stats.price_24h_high, 51000.0);
    assert_eq!(stats.price_24h_low, 49000.0);
}

#[test]
fn test_statistics_24h_calculate_weighted_avg_price() {
    let mut stats = Statistics24h::new(1_000_000_000);
    stats.volume_24h = 20.0;
    stats.quote_asset_volume_24h = 1_000_000.0;

    let wap = stats.calculate_weighted_avg_price();
    assert_eq!(wap, 50000.0);
}

#[test]
fn test_statistics_24h_default() {
    let stats = Statistics24h::default();
    assert_eq!(stats.timestamp, 0);
    assert_eq!(stats.trade_count, 0);
}

#[test]
fn test_reset_24h_statistics_clears_all_fields() {
    let mut engine = MarketDataEngine::new();

    // Add trades to accumulate statistics
    let event1 = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50000.0,
        10.0,
        Side::Buy,
        1001,
        2001,
    );
    engine.consume_trade_event(event1);

    let event2 = TradeEvent::new(
        2,
        101,
        100,
        2_000_000_000,
        50100.0,
        5.0,
        Side::Sell,
        1002,
        2002,
    );
    engine.consume_trade_event(event2);

    // Verify statistics are accumulated
    let stats = engine.get_24h_statistics();
    assert_eq!(stats.trade_count, 2);
    assert_eq!(stats.volume_24h, 15.0);
    assert!(stats.price_24h_high > 0.0);
    assert!(stats.price_24h_low > 0.0);

    // Reset statistics
    let reset_time = 3_000_000_000u64;
    engine.reset_24h_statistics(reset_time);

    // Verify all fields are reset
    let stats = engine.get_24h_statistics();
    assert_eq!(stats.timestamp, reset_time);
    assert_eq!(stats.open_time, reset_time);
    assert_eq!(stats.close_time, reset_time);
    assert_eq!(stats.trade_count, 0);
    assert_eq!(stats.volume_24h, 0.0);
    assert_eq!(stats.quote_asset_volume_24h, 0.0);
    assert_eq!(stats.price_24h_high, 0.0);
    assert_eq!(stats.price_24h_low, 0.0);
    assert_eq!(stats.price_change_percent, 0.0);
    assert_eq!(stats.first_trade_id, 0);
    assert_eq!(stats.last_trade_id, 0);
    assert_eq!(stats.bid_price, 0.0);
    assert_eq!(stats.ask_price, 0.0);
}

#[test]
fn test_reset_24h_statistics_allows_new_trades() {
    let mut engine = MarketDataEngine::new();

    // Add first trade
    let event1 = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50000.0,
        10.0,
        Side::Buy,
        1001,
        2001,
    );
    engine.consume_trade_event(event1);

    // Verify first trade is recorded
    let mut stats = engine.get_24h_statistics();
    assert_eq!(stats.trade_count, 1);
    assert_eq!(stats.first_trade_id, 100);
    assert_eq!(stats.volume_24h, 10.0);

    // Reset at new time
    let reset_time = 2_000_000_000u64;
    engine.reset_24h_statistics(reset_time);

    // Verify reset
    stats = engine.get_24h_statistics();
    assert_eq!(stats.trade_count, 0);
    assert_eq!(stats.first_trade_id, 0);

    // Add new trade after reset
    let event2 = TradeEvent::new(
        2,
        200,
        199,
        3_000_000_000,
        51000.0,
        5.0,
        Side::Sell,
        2001,
        3001,
    );
    engine.consume_trade_event(event2);

    // Verify new trade is correctly recorded
    stats = engine.get_24h_statistics();
    assert_eq!(stats.trade_count, 1);
    assert_eq!(stats.first_trade_id, 200);
    assert_eq!(stats.last_trade_id, 200);
    assert_eq!(stats.volume_24h, 5.0);
    assert_eq!(stats.price_24h_high, 51000.0);
    assert_eq!(stats.price_24h_low, 51000.0);
}

#[test]
fn test_reset_24h_statistics_preserves_bbo_and_level2() {
    let mut engine = MarketDataEngine::new();

    // Add trade
    let event = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50000.0,
        10.0,
        Side::Buy,
        1001,
        2001,
    );
    engine.consume_trade_event(event);

    // Verify BBO was updated
    let bbo_before = engine.get_bbo_snapshot();
    assert_eq!(bbo_before.best_ask_price, 50000.0);

    let reset_time = 2_000_000_000u64;
    engine.reset_24h_statistics(reset_time);

    // Verify BBO and Level2 are NOT reset (only 24h stats)
    let bbo_after = engine.get_bbo_snapshot();
    assert_eq!(bbo_after.best_ask_price, 50000.0);

    let l2 = engine.get_level2_snapshot();
    assert_eq!(l2.num_asks, 1);
}

// ===== 集成测试 =====

#[test]
fn test_snapshot_workflow() {
    // Create a BBO snapshot
    let bbo = BBOSnapshot::new(1_000_000_000, 1, 50000.0, 100.0, 50001.0, 100.0, 1, 1);
    assert_eq!(bbo.mid_price(), 50000.5);

    // Create a Level2 snapshot
    let mut l2 = Level2Snapshot::new(1_000_000_000, 1);
    l2.add_bid(50000.0, 100.0);
    l2.add_ask(50001.0, 100.0);

    assert_eq!(l2.best_bid().unwrap().price, 50000.0);
    assert_eq!(l2.best_ask().unwrap().price, 50001.0);

    // Create a trade event
    let trade_event = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50000.5,
        10.0,
        Side::Buy,
        1001,
        2001,
    );
    assert_eq!(trade_event.quantity, 10.0);
}

// ===== MarketDataEngine 测试 =====

#[test]
fn test_market_data_engine_creation() {
    let engine = MarketDataEngine::new();

    // Verify initial state
    let bbo = engine.get_bbo_snapshot();
    assert_eq!(bbo.timestamp, 0);
    assert_eq!(bbo.sequence, 0);

    let l2 = engine.get_level2_snapshot();
    assert_eq!(l2.timestamp, 0);
    assert_eq!(l2.sequence, 0);
    assert_eq!(l2.num_bids, 0);
    assert_eq!(l2.num_asks, 0);

    let stats = engine.get_24h_statistics();
    assert_eq!(stats.timestamp, 0);
    assert_eq!(stats.trade_count, 0);
    assert_eq!(stats.volume_24h, 0.0);
}

#[test]
fn test_market_data_engine_consume_single_event() {
    let mut engine = MarketDataEngine::new();

    let event = TradeEvent::new(
        1,             // sequence
        100,           // order_id
        99,            // maker_order_id
        1_000_000_000, // timestamp
        50000.0,       // price
        10.5,          // quantity
        Side::Buy,     // side
        1001,          // taker_id
        2001,          // maker_id
    );

    assert!(engine.consume_trade_event(event));

    // Verify snapshots updated
    let bbo = engine.get_bbo_snapshot();
    assert_eq!(bbo.timestamp, 1_000_000_000);
    assert_eq!(bbo.sequence, 1);

    let l2 = engine.get_level2_snapshot();
    assert_eq!(l2.timestamp, 1_000_000_000);
    assert_eq!(l2.sequence, 1);

    let stats = engine.get_24h_statistics();
    assert_eq!(stats.timestamp, 1_000_000_000);
    assert_eq!(stats.trade_count, 1);
    assert_eq!(stats.volume_24h, 10.5);
    assert_eq!(stats.quote_asset_volume_24h, 50000.0 * 10.5);
    assert_eq!(stats.first_trade_id, 100);
    assert_eq!(stats.last_trade_id, 100);
}

#[test]
fn test_market_data_engine_consume_multiple_events() {
    let mut engine = MarketDataEngine::new();

    // First event - buy at 50000
    let event1 = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50000.0,
        10.0,
        Side::Buy,
        1001,
        2001,
    );
    assert!(engine.consume_trade_event(event1));

    // Second event - sell at 50100
    let event2 = TradeEvent::new(
        2,
        101,
        100,
        2_000_000_000,
        50100.0,
        5.0,
        Side::Sell,
        1002,
        2002,
    );
    assert!(engine.consume_trade_event(event2));

    // Third event - buy at 50050
    let event3 = TradeEvent::new(
        3,
        102,
        101,
        3_000_000_000,
        50050.0,
        8.0,
        Side::Buy,
        1003,
        2003,
    );
    assert!(engine.consume_trade_event(event3));

    // Verify final state
    let bbo = engine.get_bbo_snapshot();
    assert_eq!(bbo.sequence, 3);
    assert_eq!(bbo.timestamp, 3_000_000_000);

    let stats = engine.get_24h_statistics();
    assert_eq!(stats.trade_count, 3);
    assert_eq!(stats.volume_24h, 10.0 + 5.0 + 8.0);
    assert_eq!(stats.first_trade_id, 100);
    assert_eq!(stats.last_trade_id, 102);

    // Verify price range tracking
    assert_eq!(stats.price_24h_high, 50100.0);
    assert_eq!(stats.price_24h_low, 50000.0);
}

#[test]
fn test_market_data_engine_buy_side_event() {
    let mut engine = MarketDataEngine::new();

    let event = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50000.0,
        10.0,
        Side::Buy,
        1001,
        2001,
    );

    engine.consume_trade_event(event);

    let stats = engine.get_24h_statistics();
    // Buy side trade updates ask_price
    assert_eq!(stats.ask_price, 50000.0);
}

#[test]
fn test_market_data_engine_statistics_accumulation() {
    let mut engine = MarketDataEngine::new();

    // Simulate a series of trades with different prices and quantities
    let trades = vec![
        (50000.0, 10.0, Side::Buy),
        (50100.0, 5.0, Side::Sell),
        (50050.0, 8.0, Side::Buy),
        (49950.0, 15.0, Side::Sell),
    ];

    let mut expected_volume = 0.0;
    let mut expected_quote_volume = 0.0;

    for (idx, (price, qty, side)) in trades.iter().enumerate() {
        let event = TradeEvent::new(
            (idx + 1) as u64,
            100 + idx as u64,
            99 + idx as u64,
            1_000_000_000 + (idx as u64 * 1_000_000),
            *price,
            *qty,
            *side,
            1001 + idx as u64,
            2001 + idx as u64,
        );
        engine.consume_trade_event(event);
        expected_volume += qty;
        expected_quote_volume += price * qty;
    }

    let stats = engine.get_24h_statistics();
    assert_eq!(stats.trade_count, 4);
    assert_eq!(stats.volume_24h, expected_volume);
    assert_eq!(stats.quote_asset_volume_24h, expected_quote_volume);
    assert_eq!(stats.price_24h_high, 50100.0);
    assert_eq!(stats.price_24h_low, 49950.0);
}

// ===== 聚合成交 (Aggregate Trade) 测试 - Task 2.4 =====

#[test]
fn test_aggregate_trade_window_contains_time() {
    let bucket = AggregateTradeWindow::new(BucketType::OneSecond, 1_000_000_000, 1);

    // 窗口: 1_000_000_000 to 2_000_000_000
    assert!(bucket.contains_time(1_000_000_000));
    assert!(bucket.contains_time(1_500_000_000));
    assert!(!bucket.contains_time(2_000_000_000));
    assert!(!bucket.contains_time(3_000_000_000));
}

#[test]
fn test_aggregate_trade_window_bucket_types() {
    let bucket_1s = AggregateTradeWindow::new(BucketType::OneSecond, 1_000_000_000, 1);
    assert_eq!(bucket_1s.end_time - bucket_1s.start_time, 1_000_000_000);

    let bucket_5s = AggregateTradeWindow::new(BucketType::FiveSeconds, 1_000_000_000, 1);
    assert_eq!(bucket_5s.end_time - bucket_5s.start_time, 5_000_000_000);

    let bucket_1m = AggregateTradeWindow::new(BucketType::OneMinute, 1_000_000_000, 1);
    assert_eq!(bucket_1m.end_time - bucket_1m.start_time, 60_000_000_000);
}

#[test]
fn test_aggregate_trade_window_init_and_update() {
    let mut bucket = AggregateTradeWindow::new(BucketType::OneSecond, 1_000_000_000, 1);
    assert!(!bucket.has_trades);

    // 初始化第一笔成交
    bucket.init_with_first_trade(100.0, 10.0);
    assert!(bucket.has_trades);
    assert_eq!(bucket.open, 100.0);
    assert_eq!(bucket.close, 100.0);
    assert_eq!(bucket.high, 100.0);
    assert_eq!(bucket.low, 100.0);
    assert_eq!(bucket.volume, 10.0);
    assert_eq!(bucket.quote_asset_volume, 1000.0);
    assert_eq!(bucket.trade_count, 1);

    // 更新第二笔成交
    bucket.update_with_trade(101.0, 5.0);
    assert_eq!(bucket.open, 100.0); // 开盘价不变
    assert_eq!(bucket.close, 101.0); // 收盘价更新
    assert_eq!(bucket.high, 101.0); // 最高价更新
    assert_eq!(bucket.low, 100.0); // 最低价不变
    assert_eq!(bucket.volume, 15.0);
    assert_eq!(bucket.quote_asset_volume, 1505.0);
    assert_eq!(bucket.trade_count, 2);

    // 更新第三笔成交
    bucket.update_with_trade(99.0, 8.0);
    assert_eq!(bucket.high, 101.0);
    assert_eq!(bucket.low, 99.0);
    assert_eq!(bucket.close, 99.0);
    assert_eq!(bucket.volume, 23.0);
    assert_eq!(bucket.trade_count, 3);
}

#[test]
fn test_aggregate_trade_window_to_aggregate_trade() {
    let mut bucket = AggregateTradeWindow::new(BucketType::OneSecond, 1_000_000_000, 5);
    bucket.init_with_first_trade(100.0, 10.0);
    bucket.update_with_trade(101.0, 5.0);

    let trade = bucket.to_aggregate_trade();
    assert_eq!(trade.start_time, 1_000_000_000);
    assert_eq!(trade.end_time, 2_000_000_000);
    assert_eq!(trade.sequence, 5);
    assert_eq!(trade.open, 100.0);
    assert_eq!(trade.close, 101.0);
    assert_eq!(trade.high, 101.0);
    assert_eq!(trade.low, 100.0);
    assert_eq!(trade.volume, 15.0);
    assert_eq!(trade.quote_asset_volume, 1505.0);
    assert_eq!(trade.trade_count, 2);
}

#[test]
fn test_market_data_engine_single_trade_updates_all_buckets() {
    let mut engine = MarketDataEngine::new();

    let event = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50000.0,
        10.0,
        Side::Buy,
        1001,
        2001,
    );
    engine.consume_trade_event(event);

    // 检查所有三个活跃桶都更新了
    let agg_1s = engine.get_current_1s_aggregate();
    let agg_5s = engine.get_current_5s_aggregate();
    let agg_1m = engine.get_current_1m_aggregate();

    // 1秒桶
    assert!(agg_1s.open == 50000.0);
    assert_eq!(agg_1s.volume, 10.0);
    assert_eq!(agg_1s.trade_count, 1);

    // 5秒桶
    assert_eq!(agg_5s.open, 50000.0);
    assert_eq!(agg_5s.volume, 10.0);
    assert_eq!(agg_5s.trade_count, 1);

    // 1分钟桶
    assert_eq!(agg_1m.open, 50000.0);
    assert_eq!(agg_1m.volume, 10.0);
    assert_eq!(agg_1m.trade_count, 1);
}

#[test]
fn test_market_data_engine_multiple_trades_within_bucket() {
    let mut engine = MarketDataEngine::new();

    // 三笔成交在同一秒内
    let trades = vec![
        (1_000_000_000, 100.0, 10.0),
        (1_300_000_000, 101.0, 5.0),
        (1_800_000_000, 100.5, 8.0),
    ];

    for (idx, (timestamp, price, qty)) in trades.iter().enumerate() {
        let event = TradeEvent::new(
            (idx + 1) as u64,
            100 + idx as u64,
            99 + idx as u64,
            *timestamp,
            *price,
            *qty,
            Side::Buy,
            1001 + idx as u64,
            2001 + idx as u64,
        );
        engine.consume_trade_event(event);
    }

    let agg_1s = engine.get_current_1s_aggregate();
    assert_eq!(agg_1s.open, 100.0);
    assert_eq!(agg_1s.close, 100.5);
    assert_eq!(agg_1s.high, 101.0);
    assert_eq!(agg_1s.low, 100.0);
    assert_eq!(agg_1s.volume, 23.0);
    assert_eq!(
        agg_1s.quote_asset_volume,
        100.0 * 10.0 + 101.0 * 5.0 + 100.5 * 8.0
    );
    assert_eq!(agg_1s.trade_count, 3);
}

#[test]
fn test_market_data_engine_bucket_expiration_1s() {
    let mut engine = MarketDataEngine::new();

    // 第一笔成交在1秒时
    let event1 = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        100.0,
        10.0,
        Side::Buy,
        1001,
        2001,
    );
    engine.consume_trade_event(event1);

    let agg_1s_before = engine.get_current_1s_aggregate();
    assert_eq!(agg_1s_before.volume, 10.0);
    assert_eq!(agg_1s_before.start_time, 1_000_000_000);

    // 第二笔成交超过1秒（在1.5秒）
    let event2 = TradeEvent::new(
        2,
        101,
        100,
        2_100_000_000, // 超过第一个1秒窗口的结束时间 (2_000_000_000)
        101.0,
        5.0,
        Side::Buy,
        1002,
        2002,
    );
    engine.consume_trade_event(event2);

    // 历史应该包含已完成的第一个桶
    let history = engine.get_1s_aggregate_history();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].volume, 10.0);
    assert_eq!(history[0].open, 100.0);

    // 当前活跃桶应该是新的
    let agg_1s_after = engine.get_current_1s_aggregate();
    assert_eq!(agg_1s_after.volume, 5.0);
    assert_eq!(agg_1s_after.start_time, 2_100_000_000);
    assert_eq!(agg_1s_after.open, 101.0);
}

#[test]
fn test_market_data_engine_rolling_window_history() {
    let mut engine = MarketDataEngine::new();

    // 创建12个连续的1秒桶（超过max_history=10）
    for i in 0..12 {
        let timestamp = 1_000_000_000 + (i as u64 * 1_000_000_000) + 100;
        let event = TradeEvent::new(
            (i + 1) as u64,
            100 + i as u64,
            99 + i as u64,
            timestamp,
            50000.0 + i as f64,
            10.0 + i as f64,
            Side::Buy,
            1001 + i as u64,
            2001 + i as u64,
        );
        engine.consume_trade_event(event);
    }

    // 历史应该只包含最近的10个（max_history=10）
    // 12个事件中，11个完成了桶（最后一个事件的桶是活跃的），
    // 其中前1个被丢弃，保留最后的10个
    let history = engine.get_1s_aggregate_history();
    assert_eq!(history.len(), 10);

    // 验证最早的桶（来自事件i=1，体积=11）
    assert_eq!(history[0].volume, 11.0); // 事件i=1
    // 验证最后的桶（来自事件i=10，体积=20）
    assert_eq!(history[9].volume, 20.0); // 事件i=10（最后一个完成的桶）
}

#[test]
fn test_market_data_engine_bucket_expiration_5s() {
    let mut engine = MarketDataEngine::new();

    // 第一笔成交在1秒
    let event1 = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        100.0,
        10.0,
        Side::Buy,
        1001,
        2001,
    );
    engine.consume_trade_event(event1);

    let agg_5s_before = engine.get_current_5s_aggregate();
    // 初始桶始于0，结束于5秒
    assert_eq!(agg_5s_before.end_time, 5_000_000_000);
    assert_eq!(agg_5s_before.volume, 10.0);

    // 第二笔成交在6秒（超过5秒窗口）
    let event2 = TradeEvent::new(
        2,
        101,
        100,
        6_100_000_000,
        101.0,
        5.0,
        Side::Buy,
        1002,
        2002,
    );
    engine.consume_trade_event(event2);

    // 历史应该包含已完成的5秒桶
    let history = engine.get_5s_aggregate_history();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].volume, 10.0);

    // 当前活跃桶应该是新的
    let agg_5s_after = engine.get_current_5s_aggregate();
    assert_eq!(agg_5s_after.start_time, 6_100_000_000);
    assert_eq!(agg_5s_after.end_time, 11_100_000_000);
    assert_eq!(agg_5s_after.volume, 5.0);
}

#[test]
fn test_market_data_engine_bucket_expiration_1m() {
    let mut engine = MarketDataEngine::new();

    // 第一笔成交在0秒
    let event1 = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        100.0,
        10.0,
        Side::Buy,
        1001,
        2001,
    );
    engine.consume_trade_event(event1);

    // 第二笔成交在61秒（超过1分钟窗口）
    let event2 = TradeEvent::new(
        2,
        101,
        100,
        61_000_000_000 + 100, // 61秒 + 100纳秒
        101.0,
        5.0,
        Side::Buy,
        1002,
        2002,
    );
    engine.consume_trade_event(event2);

    // 历史应该包含已完成的1分钟桶
    let history = engine.get_1m_aggregate_history();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].volume, 10.0);

    // 当前活跃桶应该是新的
    let agg_1m_after = engine.get_current_1m_aggregate();
    assert_eq!(agg_1m_after.volume, 5.0);
}

#[test]
fn test_market_data_engine_independent_bucket_types() {
    let mut engine = MarketDataEngine::new();

    // 在同一时间戳创建多个事件，不同的桶应该独立更新
    for i in 0..3 {
        let timestamp = 1_000_000_000 + (i as u64 * 200_000_000);
        let event = TradeEvent::new(
            (i + 1) as u64,
            100 + i as u64,
            99 + i as u64,
            timestamp,
            50000.0 + i as f64 * 100.0,
            10.0,
            Side::Buy,
            1001 + i as u64,
            2001 + i as u64,
        );
        engine.consume_trade_event(event);
    }

    // 所有成交都在同一1秒窗口内
    let agg_1s = engine.get_current_1s_aggregate();
    assert_eq!(agg_1s.trade_count, 3);

    // 所有成交都在同一5秒窗口内
    let agg_5s = engine.get_current_5s_aggregate();
    assert_eq!(agg_5s.trade_count, 3);

    // 所有成交都在同一1分钟窗口内
    let agg_1m = engine.get_current_1m_aggregate();
    assert_eq!(agg_1m.trade_count, 3);
}

// ===== Level2 更新逻辑测试 - Task 2.3 =====

#[test]
fn test_level2_initialization_empty_state() {
    let engine = MarketDataEngine::new();

    let l2 = engine.get_level2_snapshot();
    assert_eq!(l2.timestamp, 0);
    assert_eq!(l2.sequence, 0);
    assert_eq!(l2.num_bids, 0);
    assert_eq!(l2.num_asks, 0);
}

#[test]
fn test_level2_update_on_first_buy_trade() {
    let mut engine = MarketDataEngine::new();

    let event = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50000.0,
        10.0,
        Side::Buy,
        1001,
        2001,
    );
    engine.consume_trade_event(event);

    let l2 = engine.get_level2_snapshot();
    // 买方成交：添加卖档
    assert_eq!(l2.num_asks, 1);
    assert_eq!(l2.asks[0].price, 50000.0);
    assert_eq!(l2.asks[0].quantity, 10.0);
    assert_eq!(l2.num_bids, 0);
}

#[test]
fn test_level2_update_on_first_sell_trade() {
    let mut engine = MarketDataEngine::new();

    let event = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50000.0,
        10.0,
        Side::Sell,
        1001,
        2001,
    );
    engine.consume_trade_event(event);

    let l2 = engine.get_level2_snapshot();
    // 卖方成交：添加买档
    assert_eq!(l2.num_bids, 1);
    assert_eq!(l2.bids[0].price, 50000.0);
    assert_eq!(l2.bids[0].quantity, 10.0);
    assert_eq!(l2.num_asks, 0);
}

#[test]
fn test_level2_ask_quantity_reduction() {
    let mut engine = MarketDataEngine::new();

    // First trade at 50000 with qty 20
    let event1 = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50000.0,
        20.0,
        Side::Buy,
        1001,
        2001,
    );
    engine.consume_trade_event(event1);

    let l2_1 = engine.get_level2_snapshot();
    assert_eq!(l2_1.num_asks, 1);
    assert_eq!(l2_1.asks[0].quantity, 20.0);

    // Second trade at same price with qty 8
    let event2 = TradeEvent::new(
        2,
        101,
        100,
        2_000_000_000,
        50000.0,
        8.0,
        Side::Buy,
        1002,
        2002,
    );
    engine.consume_trade_event(event2);

    let l2_2 = engine.get_level2_snapshot();
    assert_eq!(l2_2.num_asks, 1);
    assert_eq!(l2_2.asks[0].price, 50000.0);
    assert_eq!(l2_2.asks[0].quantity, 12.0); // 20 - 8
}

#[test]
fn test_level2_bid_quantity_reduction() {
    let mut engine = MarketDataEngine::new();

    // First trade at 50000 with qty 20
    let event1 = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50000.0,
        20.0,
        Side::Sell,
        1001,
        2001,
    );
    engine.consume_trade_event(event1);

    let l2_1 = engine.get_level2_snapshot();
    assert_eq!(l2_1.num_bids, 1);
    assert_eq!(l2_1.bids[0].quantity, 20.0);

    // Second trade at same price with qty 8
    let event2 = TradeEvent::new(
        2,
        101,
        100,
        2_000_000_000,
        50000.0,
        8.0,
        Side::Sell,
        1002,
        2002,
    );
    engine.consume_trade_event(event2);

    let l2_2 = engine.get_level2_snapshot();
    assert_eq!(l2_2.num_bids, 1);
    assert_eq!(l2_2.bids[0].price, 50000.0);
    assert_eq!(l2_2.bids[0].quantity, 12.0); // 20 - 8
}

#[test]
fn test_level2_level_removal_when_quantity_depleted() {
    let mut engine = MarketDataEngine::new();

    // First trade at 50000 with qty 10
    let event1 = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50000.0,
        10.0,
        Side::Buy,
        1001,
        2001,
    );
    engine.consume_trade_event(event1);

    let l2_1 = engine.get_level2_snapshot();
    assert_eq!(l2_1.num_asks, 1);

    // Second trade at same price consuming all qty
    let event2 = TradeEvent::new(
        2,
        101,
        100,
        2_000_000_000,
        50000.0,
        10.0,
        Side::Buy,
        1002,
        2002,
    );
    engine.consume_trade_event(event2);

    let l2_2 = engine.get_level2_snapshot();
    // Level should be removed when quantity reaches 0
    assert_eq!(l2_2.num_asks, 0);
}

#[test]
fn test_level2_multiple_ask_levels_ascending_order() {
    let mut engine = MarketDataEngine::new();

    // Add ask levels at different prices
    let event1 = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50001.0,
        10.0,
        Side::Buy,
        1001,
        2001,
    );
    engine.consume_trade_event(event1);

    let event2 = TradeEvent::new(
        2,
        101,
        100,
        2_000_000_000,
        50000.0,
        20.0,
        Side::Buy,
        1002,
        2002,
    );
    engine.consume_trade_event(event2);

    let event3 = TradeEvent::new(
        3,
        102,
        101,
        3_000_000_000,
        50002.0,
        5.0,
        Side::Buy,
        1003,
        2003,
    );
    engine.consume_trade_event(event3);

    let l2 = engine.get_level2_snapshot();
    assert_eq!(l2.num_asks, 3);
    // Ask levels should be in ascending order
    assert_eq!(l2.asks[0].price, 50000.0);
    assert_eq!(l2.asks[0].quantity, 20.0);
    assert_eq!(l2.asks[1].price, 50001.0);
    assert_eq!(l2.asks[1].quantity, 10.0);
    assert_eq!(l2.asks[2].price, 50002.0);
    assert_eq!(l2.asks[2].quantity, 5.0);
}

#[test]
fn test_level2_multiple_bid_levels_descending_order() {
    let mut engine = MarketDataEngine::new();

    // Add bid levels at different prices
    let event1 = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        49999.0,
        10.0,
        Side::Sell,
        1001,
        2001,
    );
    engine.consume_trade_event(event1);

    let event2 = TradeEvent::new(
        2,
        101,
        100,
        2_000_000_000,
        50000.0,
        20.0,
        Side::Sell,
        1002,
        2002,
    );
    engine.consume_trade_event(event2);

    let event3 = TradeEvent::new(
        3,
        102,
        101,
        3_000_000_000,
        49998.0,
        5.0,
        Side::Sell,
        1003,
        2003,
    );
    engine.consume_trade_event(event3);

    let l2 = engine.get_level2_snapshot();
    assert_eq!(l2.num_bids, 3);
    // Bid levels should be in descending order
    assert_eq!(l2.bids[0].price, 50000.0);
    assert_eq!(l2.bids[0].quantity, 20.0);
    assert_eq!(l2.bids[1].price, 49999.0);
    assert_eq!(l2.bids[1].quantity, 10.0);
    assert_eq!(l2.bids[2].price, 49998.0);
    assert_eq!(l2.bids[2].quantity, 5.0);
}

#[test]
fn test_level2_max_10_levels() {
    let mut engine = MarketDataEngine::new();

    // Add 10 ask levels
    for i in 0..10 {
        let event = TradeEvent::new(
            (i + 1) as u64,
            100 + i as u64,
            99 + i as u64,
            1_000_000_000 + (i as u64 * 1_000_000),
            50000.0 + i as f64,
            10.0,
            Side::Buy,
            1001 + i as u64,
            2001 + i as u64,
        );
        engine.consume_trade_event(event);
    }

    let l2 = engine.get_level2_snapshot();
    assert_eq!(l2.num_asks, 10);

    // Try to add 11th level - should not be added
    let event11 = TradeEvent::new(
        11,
        110,
        109,
        11_000_000_000,
        50010.0,
        10.0,
        Side::Buy,
        1011,
        2011,
    );
    engine.consume_trade_event(event11);

    let l2_after = engine.get_level2_snapshot();
    // Should still be 10 levels
    assert_eq!(l2_after.num_asks, 10);
}

#[test]
fn test_level2_mixed_bid_ask_updates() {
    let mut engine = MarketDataEngine::new();

    // Sequence of trades: sell, buy, sell, buy
    let trades = vec![
        (50000.0, 10.0, Side::Sell),
        (50050.0, 5.0, Side::Buy),
        (50025.0, 8.0, Side::Sell),
        (50040.0, 3.0, Side::Buy),
    ];

    for (idx, (price, qty, side)) in trades.iter().enumerate() {
        let event = TradeEvent::new(
            (idx + 1) as u64,
            100 + idx as u64,
            99 + idx as u64,
            1_000_000_000 + (idx as u64 * 1_000_000),
            *price,
            *qty,
            *side,
            1001 + idx as u64,
            2001 + idx as u64,
        );
        engine.consume_trade_event(event);
    }

    let l2 = engine.get_level2_snapshot();
    // Should have 2 bid levels
    assert_eq!(l2.num_bids, 2);
    assert_eq!(l2.bids[0].price, 50025.0);
    assert_eq!(l2.bids[0].quantity, 8.0);
    assert_eq!(l2.bids[1].price, 50000.0);
    assert_eq!(l2.bids[1].quantity, 10.0);

    // Should have 2 ask levels
    assert_eq!(l2.num_asks, 2);
    assert_eq!(l2.asks[0].price, 50040.0);
    assert_eq!(l2.asks[0].quantity, 3.0);
    assert_eq!(l2.asks[1].price, 50050.0);
    assert_eq!(l2.asks[1].quantity, 5.0);
}

#[test]
fn test_level2_timestamp_and_sequence() {
    let mut engine = MarketDataEngine::new();

    let event = TradeEvent::new(
        5,
        100,
        99,
        2_000_000_000,
        50000.0,
        10.0,
        Side::Buy,
        1001,
        2001,
    );
    engine.consume_trade_event(event);

    let l2 = engine.get_level2_snapshot();
    assert_eq!(l2.timestamp, 2_000_000_000);
    assert_eq!(l2.sequence, 5);
}

#[test]
fn test_level2_complex_scenario() {
    let mut engine = MarketDataEngine::new();

    // Simulate a complex order flow
    // Sell orders at 50000, 50001, 50002 (bids)
    for i in 0..3 {
        let event = TradeEvent::new(
            (i + 1) as u64,
            100 + i as u64,
            99 + i as u64,
            1_000_000_000 + (i as u64 * 1_000_000),
            50000.0 + i as f64,
            (10.0 - i as f64).max(1.0),
            Side::Sell,
            1001 + i as u64,
            2001 + i as u64,
        );
        engine.consume_trade_event(event);
    }

    // Buy orders at 50050, 50051, 50052 (asks)
    for i in 0..3 {
        let event = TradeEvent::new(
            (4 + i) as u64,
            104 + i as u64,
            103 + i as u64,
            4_000_000_000 + (i as u64 * 1_000_000),
            50050.0 + i as f64,
            (5.0 + i as f64) as f64,
            Side::Buy,
            1004 + i as u64,
            2004 + i as u64,
        );
        engine.consume_trade_event(event);
    }

    let l2 = engine.get_level2_snapshot();

    // Verify bid levels (descending)
    assert_eq!(l2.num_bids, 3);
    assert_eq!(l2.bids[0].price, 50002.0);
    assert_eq!(l2.bids[1].price, 50001.0);
    assert_eq!(l2.bids[2].price, 50000.0);

    // Verify ask levels (ascending)
    assert_eq!(l2.num_asks, 3);
    assert_eq!(l2.asks[0].price, 50050.0);
    assert_eq!(l2.asks[1].price, 50051.0);
    assert_eq!(l2.asks[2].price, 50052.0);
}

#[test]
fn test_level2_level_removal_maintains_order() {
    let mut engine = MarketDataEngine::new();

    // Add 3 ask levels: 50000, 50001, 50002
    for i in 0..3 {
        let event = TradeEvent::new(
            (i + 1) as u64,
            100 + i as u64,
            99 + i as u64,
            1_000_000_000 + (i as u64 * 1_000_000),
            50000.0 + i as f64,
            10.0,
            Side::Buy,
            1001 + i as u64,
            2001 + i as u64,
        );
        engine.consume_trade_event(event);
    }

    let l2_1 = engine.get_level2_snapshot();
    assert_eq!(l2_1.num_asks, 3);
    assert_eq!(l2_1.asks[0].price, 50000.0);
    assert_eq!(l2_1.asks[1].price, 50001.0);
    assert_eq!(l2_1.asks[2].price, 50002.0);

    // Remove middle level (50001) by consuming all quantity
    let event = TradeEvent::new(
        4,
        104,
        103,
        4_000_000_000,
        50001.0,
        10.0,
        Side::Buy,
        1004,
        2004,
    );
    engine.consume_trade_event(event);

    let l2_2 = engine.get_level2_snapshot();
    assert_eq!(l2_2.num_asks, 2);
    // Remaining levels should be in order
    assert_eq!(l2_2.asks[0].price, 50000.0);
    assert_eq!(l2_2.asks[1].price, 50002.0);
}

#[test]
fn test_level2_snapshot_independence() {
    let mut engine = MarketDataEngine::new();

    let event1 = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50000.0,
        10.0,
        Side::Buy,
        1001,
        2001,
    );
    engine.consume_trade_event(event1);

    let l2_1 = engine.get_level2_snapshot();
    assert_eq!(l2_1.num_asks, 1);
    assert_eq!(l2_1.asks[0].quantity, 10.0);

    // Consume some quantity
    let event2 = TradeEvent::new(
        2,
        101,
        100,
        2_000_000_000,
        50000.0,
        3.0,
        Side::Buy,
        1002,
        2002,
    );
    engine.consume_trade_event(event2);

    let l2_2 = engine.get_level2_snapshot();
    assert_eq!(l2_2.num_asks, 1);
    assert_eq!(l2_2.asks[0].quantity, 7.0);

    // l2_1 should be independent (snap at event1 time)
    // But since we're returning a copy, it should reflect the state at that moment
    // This test verifies that snapshots are indeed independent copies
    assert_eq!(l2_1.asks[0].quantity, 10.0); // Original snapshot value unchanged
}

#[test]
fn test_level2_best_bid_ask() {
    let mut engine = MarketDataEngine::new();

    // Add bid
    let event1 = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50000.0,
        10.0,
        Side::Sell,
        1001,
        2001,
    );
    engine.consume_trade_event(event1);

    let l2_1 = engine.get_level2_snapshot();
    assert_eq!(l2_1.best_bid(), Some(PriceLevel::new(50000.0, 10.0)));

    // Add ask
    let event2 = TradeEvent::new(
        2,
        101,
        100,
        2_000_000_000,
        50050.0,
        20.0,
        Side::Buy,
        1002,
        2002,
    );
    engine.consume_trade_event(event2);

    let l2_2 = engine.get_level2_snapshot();
    assert_eq!(l2_2.best_bid(), Some(PriceLevel::new(50000.0, 10.0)));
    assert_eq!(l2_2.best_ask(), Some(PriceLevel::new(50050.0, 20.0)));
}

// ===== BBO 更新逻辑测试 - Task 2.2 =====

#[test]
fn test_bbo_initialization_empty_state() {
    let engine = MarketDataEngine::new();

    let bbo = engine.get_bbo_snapshot();
    assert_eq!(bbo.best_bid_price, 0.0);
    assert_eq!(bbo.best_bid_qty, 0.0);
    assert_eq!(bbo.best_ask_price, 0.0);
    assert_eq!(bbo.best_ask_qty, 0.0);
    assert_eq!(bbo.timestamp, 0);
    assert_eq!(bbo.sequence, 0);
}

#[test]
fn test_bbo_update_on_first_buy_trade() {
    let mut engine = MarketDataEngine::new();

    let event = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50000.0,
        10.0,
        Side::Buy,
        1001,
        2001,
    );

    engine.consume_trade_event(event);

    let bbo = engine.get_bbo_snapshot();
    // 首次买方成交：初始化ask
    assert_eq!(bbo.best_ask_price, 50000.0);
    assert_eq!(bbo.best_ask_qty, 10.0);
    assert_eq!(bbo.best_bid_price, 0.0); // bid still uninitialized
    assert_eq!(bbo.timestamp, 1_000_000_000);
    assert_eq!(bbo.sequence, 1);
}

#[test]
fn test_bbo_update_on_first_sell_trade() {
    let mut engine = MarketDataEngine::new();

    let event = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50000.0,
        10.0,
        Side::Sell,
        1001,
        2001,
    );

    engine.consume_trade_event(event);

    let bbo = engine.get_bbo_snapshot();
    // 首次卖方成交：初始化bid
    assert_eq!(bbo.best_bid_price, 50000.0);
    assert_eq!(bbo.best_bid_qty, 10.0);
    assert_eq!(bbo.best_ask_price, 0.0); // ask still uninitialized
    assert_eq!(bbo.timestamp, 1_000_000_000);
    assert_eq!(bbo.sequence, 1);
}

#[test]
fn test_bbo_ask_price_improvement_on_buy_trade() {
    let mut engine = MarketDataEngine::new();

    // First trade sets initial ask at 50100
    let event1 = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50100.0,
        10.0,
        Side::Buy,
        1001,
        2001,
    );
    engine.consume_trade_event(event1);

    let bbo1 = engine.get_bbo_snapshot();
    assert_eq!(bbo1.best_ask_price, 50100.0);
    assert_eq!(bbo1.best_ask_qty, 10.0);

    // Second trade at lower price: ask price improves (decreases)
    let event2 = TradeEvent::new(
        2,
        101,
        100,
        2_000_000_000,
        50050.0,
        5.0,
        Side::Buy,
        1002,
        2002,
    );
    engine.consume_trade_event(event2);

    let bbo2 = engine.get_bbo_snapshot();
    assert_eq!(bbo2.best_ask_price, 50050.0);
    assert_eq!(bbo2.best_ask_qty, 5.0);
    assert_eq!(bbo2.sequence, 2);
}

#[test]
fn test_bbo_bid_price_improvement_on_sell_trade() {
    let mut engine = MarketDataEngine::new();

    // First trade sets initial bid at 49900
    let event1 = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        49900.0,
        10.0,
        Side::Sell,
        1001,
        2001,
    );
    engine.consume_trade_event(event1);

    let bbo1 = engine.get_bbo_snapshot();
    assert_eq!(bbo1.best_bid_price, 49900.0);
    assert_eq!(bbo1.best_bid_qty, 10.0);

    // Second trade at higher price: bid price improves (increases)
    let event2 = TradeEvent::new(
        2,
        101,
        100,
        2_000_000_000,
        49950.0,
        5.0,
        Side::Sell,
        1002,
        2002,
    );
    engine.consume_trade_event(event2);

    let bbo2 = engine.get_bbo_snapshot();
    assert_eq!(bbo2.best_bid_price, 49950.0);
    assert_eq!(bbo2.best_bid_qty, 5.0);
    assert_eq!(bbo2.sequence, 2);
}

#[test]
fn test_bbo_quantity_reduction_on_same_price_buy_trade() {
    let mut engine = MarketDataEngine::new();

    // First trade sets initial ask
    let event1 = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50000.0,
        20.0,
        Side::Buy,
        1001,
        2001,
    );
    engine.consume_trade_event(event1);

    let bbo1 = engine.get_bbo_snapshot();
    assert_eq!(bbo1.best_ask_price, 50000.0);
    assert_eq!(bbo1.best_ask_qty, 20.0);

    // Second trade at same price: quantity consumed from the level
    let event2 = TradeEvent::new(
        2,
        101,
        100,
        2_000_000_000,
        50000.0,
        8.0,
        Side::Buy,
        1002,
        2002,
    );
    engine.consume_trade_event(event2);

    let bbo2 = engine.get_bbo_snapshot();
    assert_eq!(bbo2.best_ask_price, 50000.0);
    assert_eq!(bbo2.best_ask_qty, 12.0); // 20 - 8
    assert_eq!(bbo2.sequence, 2);
}

#[test]
fn test_bbo_quantity_reduction_on_same_price_sell_trade() {
    let mut engine = MarketDataEngine::new();

    // First trade sets initial bid
    let event1 = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50000.0,
        20.0,
        Side::Sell,
        1001,
        2001,
    );
    engine.consume_trade_event(event1);

    let bbo1 = engine.get_bbo_snapshot();
    assert_eq!(bbo1.best_bid_price, 50000.0);
    assert_eq!(bbo1.best_bid_qty, 20.0);

    // Second trade at same price: quantity consumed from the level
    let event2 = TradeEvent::new(
        2,
        101,
        100,
        2_000_000_000,
        50000.0,
        8.0,
        Side::Sell,
        1002,
        2002,
    );
    engine.consume_trade_event(event2);

    let bbo2 = engine.get_bbo_snapshot();
    assert_eq!(bbo2.best_bid_price, 50000.0);
    assert_eq!(bbo2.best_bid_qty, 12.0); // 20 - 8
    assert_eq!(bbo2.sequence, 2);
}

#[test]
fn test_bbo_multiple_consecutive_trades() {
    let mut engine = MarketDataEngine::new();

    // Sequence of trades: sell, buy, sell, buy
    let trades = vec![
        (50000.0, 10.0, Side::Sell), // bid = 50000, qty = 10
        (50050.0, 5.0, Side::Buy),   // ask = 50050, qty = 5
        (50025.0, 8.0, Side::Sell),  // bid improves to 50025, qty = 8
        (50040.0, 3.0, Side::Buy),   // ask improves to 50040, qty = 3
    ];

    for (idx, (price, qty, side)) in trades.iter().enumerate() {
        let event = TradeEvent::new(
            (idx + 1) as u64,
            100 + idx as u64,
            99 + idx as u64,
            1_000_000_000 + (idx as u64 * 1_000_000),
            *price,
            *qty,
            *side,
            1001 + idx as u64,
            2001 + idx as u64,
        );
        engine.consume_trade_event(event);
    }

    let bbo = engine.get_bbo_snapshot();
    assert_eq!(bbo.best_bid_price, 50025.0);
    assert_eq!(bbo.best_bid_qty, 8.0);
    assert_eq!(bbo.best_ask_price, 50040.0);
    assert_eq!(bbo.best_ask_qty, 3.0);
    assert_eq!(bbo.sequence, 4);
}

#[test]
fn test_bbo_timestamp_and_sequence_tracking() {
    let mut engine = MarketDataEngine::new();

    for i in 1..=5 {
        let event = TradeEvent::new(
            i as u64,
            100 + i as u64,
            99 + i as u64,
            1_000_000_000 + (i as u64 * 1_000_000),
            50000.0 + (i as f64 * 10.0),
            10.0,
            if i % 2 == 0 { Side::Buy } else { Side::Sell },
            1001 + i as u64,
            2001 + i as u64,
        );
        engine.consume_trade_event(event);
    }

    let bbo = engine.get_bbo_snapshot();
    assert_eq!(bbo.sequence, 5);
    assert_eq!(bbo.timestamp, 1_000_000_000 + (5 * 1_000_000));
}

#[test]
fn test_bbo_market_spread_changes() {
    let mut engine = MarketDataEngine::new();

    // Start with sell at 50000 (bid = 50000, ask = 0)
    let event1 = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50000.0,
        10.0,
        Side::Sell,
        1001,
        2001,
    );
    engine.consume_trade_event(event1);

    let bbo1 = engine.get_bbo_snapshot();
    assert_eq!(bbo1.best_bid_price, 50000.0);
    assert_eq!(bbo1.best_ask_price, 0.0); // ask not set yet

    // Add buy at 50050 (ask = 50050)
    let event2 = TradeEvent::new(
        2,
        101,
        100,
        2_000_000_000,
        50050.0,
        5.0,
        Side::Buy,
        1002,
        2002,
    );
    engine.consume_trade_event(event2);

    let bbo2 = engine.get_bbo_snapshot();
    assert_eq!(bbo2.best_bid_price, 50000.0);
    assert_eq!(bbo2.best_ask_price, 50050.0);
    assert_eq!(bbo2.spread(), 50.0);

    // Bid improves to 50040 (sell at 50040)
    let event3 = TradeEvent::new(
        3,
        102,
        101,
        3_000_000_000,
        50040.0,
        8.0,
        Side::Sell,
        1003,
        2003,
    );
    engine.consume_trade_event(event3);

    let bbo3 = engine.get_bbo_snapshot();
    assert_eq!(bbo3.best_bid_price, 50040.0);
    assert_eq!(bbo3.best_ask_price, 50050.0);
    assert_eq!(bbo3.spread(), 10.0);
}

#[test]
fn test_bbo_quantity_goes_negative_protection() {
    let mut engine = MarketDataEngine::new();

    // First trade sets ask at 50000 with qty 10
    let event1 = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50000.0,
        10.0,
        Side::Buy,
        1001,
        2001,
    );
    engine.consume_trade_event(event1);

    let bbo1 = engine.get_bbo_snapshot();
    assert_eq!(bbo1.best_ask_qty, 10.0);

    // Second trade consumes 15 at same price (more than available)
    let event2 = TradeEvent::new(
        2,
        101,
        100,
        2_000_000_000,
        50000.0,
        15.0,
        Side::Buy,
        1002,
        2002,
    );
    engine.consume_trade_event(event2);

    let bbo2 = engine.get_bbo_snapshot();
    // Quantity should not go negative, should be clamped to 0
    assert!(bbo2.best_ask_qty >= 0.0);
    assert_eq!(bbo2.best_ask_qty, 0.0); // 10 - 15 = -5, clamped to 0
}

#[test]
fn test_bbo_mid_price_with_active_bid_ask() {
    let mut engine = MarketDataEngine::new();

    // Sell at 50000 (bid = 50000)
    let event1 = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50000.0,
        10.0,
        Side::Sell,
        1001,
        2001,
    );
    engine.consume_trade_event(event1);

    // Buy at 50100 (ask = 50100)
    let event2 = TradeEvent::new(
        2,
        101,
        100,
        2_000_000_000,
        50100.0,
        5.0,
        Side::Buy,
        1002,
        2002,
    );
    engine.consume_trade_event(event2);

    let bbo = engine.get_bbo_snapshot();
    let mid = bbo.mid_price();
    assert_eq!(mid, 50050.0); // (50000 + 50100) / 2
}

#[test]
fn test_bbo_after_complex_order_flow() {
    let mut engine = MarketDataEngine::new();

    // Complex order flow simulating real market
    let trades = vec![
        (50000.0, 10.0, Side::Sell), // bid = 50000, qty = 10
        (50100.0, 5.0, Side::Buy),   // ask = 50100, qty = 5
        (50000.0, 3.0, Side::Sell),  // bid qty: 10 - 3 = 7
        (50100.0, 2.0, Side::Buy),   // ask qty: 5 - 2 = 3
        (50050.0, 8.0, Side::Sell),  // bid improves to 50050, qty = 8
        (50080.0, 4.0, Side::Buy),   // ask improves to 50080, qty = 4
    ];

    for (idx, (price, qty, side)) in trades.iter().enumerate() {
        let event = TradeEvent::new(
            (idx + 1) as u64,
            100 + idx as u64,
            99 + idx as u64,
            1_000_000_000 + (idx as u64 * 1_000_000),
            *price,
            *qty,
            *side,
            1001 + idx as u64,
            2001 + idx as u64,
        );
        engine.consume_trade_event(event);
    }

    let bbo = engine.get_bbo_snapshot();
    assert_eq!(bbo.best_bid_price, 50050.0);
    assert_eq!(bbo.best_bid_qty, 8.0);
    assert_eq!(bbo.best_ask_price, 50080.0);
    assert_eq!(bbo.best_ask_qty, 4.0);
    assert_eq!(bbo.sequence, 6);
    assert_eq!(bbo.mid_price(), 50065.0);
}

#[test]
fn test_bbo_snapshot_independence() {
    let mut engine = MarketDataEngine::new();

    let event1 = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50000.0,
        10.0,
        Side::Sell,
        1001,
        2001,
    );
    engine.consume_trade_event(event1);

    let bbo1 = engine.get_bbo_snapshot();
    let bid1 = bbo1.best_bid_price;

    let event2 = TradeEvent::new(
        2,
        101,
        100,
        2_000_000_000,
        50050.0,
        5.0,
        Side::Sell,
        1002,
        2002,
    );
    engine.consume_trade_event(event2);

    let bbo2 = engine.get_bbo_snapshot();
    let bid2 = bbo2.best_bid_price;

    // Ensure bbo1 snapshot is independent (snapshot at event 1 time)
    assert_eq!(bid1, 50000.0);
    // New snapshot reflects updated bid
    assert_eq!(bid2, 50050.0);
}

// ===== PublishedSnapshot Tests =====

#[test]
fn test_published_snapshot_creation() {
    let bbo = BBOSnapshot::default();
    let level2 = Level2Snapshot::default();
    let agg_1s = AggregateTrade::default();
    let agg_5s = AggregateTrade::default();
    let agg_1m = AggregateTrade::default();
    let stats = Statistics24h::default();

    let snapshot =
        PublishedSnapshot::new(1_000_000_000, 1, bbo, level2, agg_1s, agg_5s, agg_1m, stats);

    assert_eq!(snapshot.timestamp, 1_000_000_000);
    assert_eq!(snapshot.sequence, 1);
}

#[test]
fn test_published_snapshot_default() {
    let snapshot = PublishedSnapshot::default();

    assert_eq!(snapshot.timestamp, 0);
    assert_eq!(snapshot.sequence, 0);
    assert_eq!(snapshot.bbo.best_bid_price, 0.0);
    assert_eq!(snapshot.level2.num_bids, 0);
    assert_eq!(snapshot.stats_24h.volume_24h, 0.0);
}

#[test]
fn test_generate_published_snapshot() {
    let mut engine = MarketDataEngine::new();

    // Consume some events within the same time bucket (to keep them in active_1s_bucket)
    let event1 = TradeEvent::new(
        1,
        100,
        99,
        1_000_000_000,
        50000.0,
        10.0,
        Side::Sell,
        1001,
        2001,
    );
    engine.consume_trade_event(event1);

    // Keep the second event within the same 1s bucket (1_500_000_000 is still within the first 1s window)
    let event2 = TradeEvent::new(
        2,
        101,
        100,
        1_500_000_000,
        50100.0,
        5.0,
        Side::Buy,
        1002,
        2002,
    );
    engine.consume_trade_event(event2);

    // Generate snapshot
    let ts = 1_800_000_000u64; // Still within the same 1s bucket
    let seq = 42u64;
    let snapshot = engine.generate_published_snapshot(ts, seq);

    // Verify snapshot contains all required data
    assert_eq!(snapshot.timestamp, ts);
    assert_eq!(snapshot.sequence, seq);
    assert_eq!(snapshot.bbo.best_bid_price, 50000.0);
    assert_eq!(snapshot.bbo.best_ask_price, 50100.0);
    assert_eq!(snapshot.stats_24h.volume_24h, 15.0);
    assert_eq!(snapshot.current_agg_1s.volume, 15.0);
}

#[test]
fn test_published_snapshot_reflects_engine_state() {
    let mut engine = MarketDataEngine::new();

    // Add multiple trades
    for i in 0..5 {
        let side = if i % 2 == 0 { Side::Buy } else { Side::Sell };
        let event = TradeEvent::new(
            i,
            100 + i,
            99 + i,
            1_000_000_000 + (i as u64 * 1000),
            50000.0 + (i as f64 * 10.0),
            10.0,
            side,
            1000 + i,
            2000 + i,
        );
        engine.consume_trade_event(event);
    }

    let snapshot = engine.generate_published_snapshot(10_000_000_000, 100);

    // All snapshot types should be populated
    assert!(snapshot.bbo.best_bid_price > 0.0 || snapshot.bbo.best_ask_price > 0.0);
    assert_eq!(snapshot.stats_24h.trade_count, 5);
    assert_eq!(snapshot.current_agg_1s.volume, 50.0);
}

// ===== SnapshotTimer Tests =====

// ===== TradePublisherThread 测试 =====
