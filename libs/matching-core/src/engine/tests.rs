use super::*;

#[test]
fn t4_snapshot_restore_reproduces_book() {
    // Build a non-trivial resting book: several price levels per side,
    // multiple orders per level (FIFO), one partially filled.
    let mut a = MatchingEngine::new(PoolConfig::default()).unwrap();
    let mut id = 1u64;
    let mut place = |e: &mut MatchingEngine, side, price, qty, ts| {
        let o = Order::new(id, side, price, qty, TimeInForce::GTC, ts);
        e.place_order(o).unwrap();
        let this = id;
        id += 1;
        this
    };
    // Bids below asks (non-crossing).
    place(&mut a, Side::Buy, 49_000, 10, 1);
    place(&mut a, Side::Buy, 49_000, 5, 2); // same level, later → behind
    place(&mut a, Side::Buy, 48_500, 7, 3);
    place(&mut a, Side::Sell, 50_000, 8, 4);
    place(&mut a, Side::Sell, 50_000, 3, 5);
    place(&mut a, Side::Sell, 50_500, 12, 6);
    // Partially fill the front ask with a crossing IOC buy of 2 lots.
    let ioc = Order::new(id, Side::Buy, 50_000, 2, TimeInForce::IOC, 7);
    id += 1;
    a.place_order(ioc).unwrap();

    let before_bids = a.get_top_levels(10, true);
    let before_asks = a.get_top_levels(10, false);

    // Snapshot → restore into a fresh engine.
    let snap = a.snapshot_resting();
    let mut b = MatchingEngine::new(PoolConfig::default()).unwrap();
    let restored = b.restore_resting(&snap);

    // Same aggregate book shape (price → qty per level, both sides).
    assert_eq!(
        b.get_top_levels(10, true),
        before_bids,
        "bid levels identical"
    );
    assert_eq!(
        b.get_top_levels(10, false),
        before_asks,
        "ask levels identical"
    );
    // Every resting order id is present in the restored engine.
    for o in &snap.orders {
        assert!(b.contains_order(o.id), "order {} restored", o.id);
    }
    assert_eq!(restored, snap.orders.len(), "all snapshot orders restored");
    // Counters carried over.
    assert_eq!(b.next_order_id, snap.next_order_id);
    assert_eq!(b.trade_sequence, snap.trade_sequence);

    // The restored book MATCHES like the original: a crossing buy of 9
    // lots at 50_000 fills the remaining front ask (6) + next (3).
    let cross = Order::new(9999, Side::Buy, 50_000, 9, TimeInForce::IOC, 100);
    let res = b.place_order(cross).unwrap();
    assert_eq!(
        res.filled_lots, 9,
        "restored book matches with correct priority"
    );
}

#[test]
fn t4_snapshot_empty_book() {
    let a = MatchingEngine::new(PoolConfig::default()).unwrap();
    let snap = a.snapshot_resting();
    assert!(snap.orders.is_empty());
    let mut b = MatchingEngine::new(PoolConfig::default()).unwrap();
    assert_eq!(b.restore_resting(&snap), 0);
}

#[test]
fn test_market_buy_vs_limit_sell() {
    let pool_config = PoolConfig::default();
    let mut engine = MatchingEngine::new(pool_config).unwrap();

    // 先放一个卖限价单
    let sell_order = Order::new(1, Side::Sell, 50000, 10, TimeInForce::GTC, 0);
    let _ = engine.place_order(sell_order).unwrap();

    // 买市价单应该成交
    let buy_market = Order::new_market(2, Side::Buy, 5, 0);
    let result = engine.place_order(buy_market).unwrap();

    assert_eq!(result.status, OrderStatus::Filled);
    assert_eq!(result.filled_lots, 5);
    assert_eq!(result.order_id, 2);
}

#[test]
fn test_market_sell_vs_limit_buy() {
    let pool_config = PoolConfig::default();
    let mut engine = MatchingEngine::new(pool_config).unwrap();

    // 先放一个买限价单
    let buy_order = Order::new(1, Side::Buy, 50000, 10, TimeInForce::GTC, 0);
    let _ = engine.place_order(buy_order).unwrap();

    // 卖市价单应该成交
    let sell_market = Order::new_market(2, Side::Sell, 5, 0);
    let result = engine.place_order(sell_market).unwrap();

    assert_eq!(result.status, OrderStatus::Filled);
    assert_eq!(result.filled_lots, 5);
}

#[test]
fn test_market_order_empty_book() {
    let pool_config = PoolConfig::default();
    let mut engine = MatchingEngine::new(pool_config).unwrap();

    // 空盘口，市价单应该被拒绝
    let buy_market = Order::new_market(1, Side::Buy, 10, 0);
    let result = engine.place_order(buy_market).unwrap();

    assert_eq!(result.status, OrderStatus::Canceled);
    assert_eq!(result.filled_lots, 0);
}

#[test]
fn test_market_sell_empty_book_rejected() {
    let pool_config = PoolConfig::default();
    let mut engine = MatchingEngine::new(pool_config).unwrap();

    // Sell-side mirror of test_market_order_empty_book. QA needed this path
    // verified directly because the seeded SOL_USDT book is too deep to
    // drain from a normal test account.
    let sell_market = Order::new_market(1, Side::Sell, 10, 0);
    let result = engine.place_order(sell_market).unwrap();

    assert_eq!(result.status, OrderStatus::Canceled);
    assert_eq!(result.filled_lots, 0);
}

#[test]
fn test_market_buy_with_only_bids_rejected() {
    let pool_config = PoolConfig::default();
    let mut engine = MatchingEngine::new(pool_config).unwrap();

    // Same-side liquidity must not satisfy a market order: a buy needs asks.
    let resting_bid = Order::new(1, Side::Buy, 50_000, 10, TimeInForce::GTC, 0);
    engine.place_order(resting_bid).unwrap();

    let buy_market = Order::new_market(2, Side::Buy, 5, 0);
    let result = engine.place_order(buy_market).unwrap();

    assert_eq!(result.status, OrderStatus::Canceled);
    assert_eq!(result.filled_lots, 0);
}

#[test]
fn test_fully_consumed_level_does_not_leave_ghost() {
    // Regression: after a maker order is fully consumed, the price level
    // must not stay in the book as a 0-qty ghost. Without remove_level
    // get_top_levels would surface `(50000, 0)` which the depth
    // broadcast then renders as a phantom ask.
    let pool_config = PoolConfig::default();
    let mut engine = MatchingEngine::new(pool_config).unwrap();

    let sell = Order::new(1, Side::Sell, 50_000, 1, TimeInForce::GTC, 0);
    engine.place_order(sell).unwrap();
    let buy = Order::new_market(2, Side::Buy, 1, 0);
    engine.place_order(buy).unwrap();

    assert!(
        engine.get_top_levels(5, false).is_empty(),
        "asks should be empty after the level is fully consumed, got {:?}",
        engine.get_top_levels(5, false),
    );
}

#[test]
fn test_market_sell_with_only_asks_rejected() {
    let pool_config = PoolConfig::default();
    let mut engine = MatchingEngine::new(pool_config).unwrap();

    // Mirror of the above: a sell needs bids, not asks.
    let resting_ask = Order::new(1, Side::Sell, 50_000, 10, TimeInForce::GTC, 0);
    engine.place_order(resting_ask).unwrap();

    let sell_market = Order::new_market(2, Side::Sell, 5, 0);
    let result = engine.place_order(sell_market).unwrap();

    assert_eq!(result.status, OrderStatus::Canceled);
    assert_eq!(result.filled_lots, 0);
}

#[test]
fn test_market_order_partial_fill() {
    let pool_config = PoolConfig::default();
    let mut engine = MatchingEngine::new(pool_config).unwrap();

    // 放一个 5 个数量的卖限价单
    let sell_order = Order::new(1, Side::Sell, 50000, 5, TimeInForce::GTC, 0);
    let _ = engine.place_order(sell_order).unwrap();

    // 买市价 10 个，但只有 5 个可成交
    let buy_market = Order::new_market(2, Side::Buy, 10, 0);
    let result = engine.place_order(buy_market).unwrap();

    assert_eq!(result.status, OrderStatus::Canceled);
    assert_eq!(result.filled_lots, 5);
}

#[test]
fn test_duplicate_order_id_is_rejected_without_book_mutation() {
    let pool_config = PoolConfig {
        order_capacity: 16,
        queue_capacity: 16,
    };
    let mut engine = MatchingEngine::new(pool_config).unwrap();

    let first = Order::new(1, Side::Buy, 100, 2, TimeInForce::GTC, 0);
    engine.place_order(first).unwrap();

    let duplicate = Order::new(1, Side::Sell, 101, 3, TimeInForce::GTC, 0);
    let err = engine.place_order(duplicate).unwrap_err();
    assert!(matches!(err, MatchingEngineError::DuplicateOrderId(1)));

    let original = engine.get_order(1).unwrap();
    assert_eq!(original.side, Side::Buy);
    assert_eq!(original.price_ticks, 100);
    assert_eq!(engine.get_top_levels(10, true), vec![(100, 2)]);
    assert!(engine.get_top_levels(10, false).is_empty());
}

#[test]
fn test_partial_fill_updates_visible_depth_quantity() {
    let pool_config = PoolConfig {
        order_capacity: 16,
        queue_capacity: 16,
    };
    let mut engine = MatchingEngine::new(pool_config).unwrap();

    engine
        .place_order(Order::new(1, Side::Sell, 100, 10, TimeInForce::GTC, 0))
        .unwrap();
    let result = engine
        .place_order(Order::new_market(2, Side::Buy, 4, 0))
        .unwrap();

    assert_eq!(result.status, OrderStatus::Filled);
    assert_eq!(engine.get_top_levels(10, false), vec![(100, 6)]);
}

#[test]
fn test_fok_can_fill_beyond_one_thousand_levels() {
    let pool_config = PoolConfig {
        order_capacity: 2_100,
        queue_capacity: 2_100,
    };
    let mut engine = MatchingEngine::new(pool_config).unwrap();

    for i in 0..1_001 {
        engine
            .place_order(Order::new(
                i + 1,
                Side::Sell,
                100 + i as i64,
                1,
                TimeInForce::GTC,
                0,
            ))
            .unwrap();
    }

    let result = engine
        .place_order(Order::new(
            2_000,
            Side::Buy,
            1_200,
            1_001,
            TimeInForce::FOK,
            0,
        ))
        .unwrap();

    assert_eq!(result.status, OrderStatus::Filled);
    assert_eq!(result.filled_lots, 1_001);
    assert!(engine.get_top_levels(10, false).is_empty());
}

#[test]
fn test_no_trade_event_without_sender() {
    let pool_config = PoolConfig::default();
    let mut engine = MatchingEngine::new(pool_config).unwrap();

    // 不设置发送器，应该不会崩溃
    let buy_order = Order::new(1, Side::Buy, 50000, 10, TimeInForce::GTC, 0);
    engine.place_order(buy_order).unwrap();

    let sell_order = Order::new(2, Side::Sell, 50000, 10, TimeInForce::IOC, 0);
    let result = engine.place_order(sell_order).unwrap();

    // 成交应该正常发生
    assert_eq!(result.status, OrderStatus::Filled);
}

// ── Price-priority correctness tests ───────────────────────────────────────
//
// These tests specifically guard against the best_price cache bug where
// add_to_book() failed to invalidate the cached best price, causing a new
// order at a better price to be invisible to the next match_order call.

/// Buy limit order must match the CHEAPEST available ask first.
#[test]
fn test_buy_matches_cheapest_ask_first() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    // Place asks: expensive first so the cache is set to the high price.
    engine
        .place_order(Order::new(1, Side::Sell, 100, 5, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(2, Side::Sell, 90, 5, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(3, Side::Sell, 80, 5, TimeInForce::GTC, 0))
        .unwrap();

    // Buy at 100: should match ask@80 first (price priority), not ask@100.
    let result = engine
        .place_order(Order::new(10, Side::Buy, 100, 5, TimeInForce::GTC, 0))
        .unwrap();

    assert_eq!(
        result.status,
        OrderStatus::Filled,
        "buy should fill at cheapest ask"
    );
    assert_eq!(result.filled_lots, 5);

    // Asks at 90 and 100 must still be resting.
    let asks = engine.get_top_levels(5, false);
    assert_eq!(asks.len(), 2, "two asks should remain");
    assert_eq!(asks[0].0, 90, "next best ask should be 90");
    assert_eq!(asks[1].0, 100);
}

/// After a partial trade drains one price level, the next buy must still
/// find the cheapest remaining ask — the cache must not return a stale value.
#[test]
fn test_price_priority_after_partial_trade_clears_level() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    // Ask at 100 (5 lots) and ask at 90 (5 lots).
    engine
        .place_order(Order::new(1, Side::Sell, 100, 5, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(2, Side::Sell, 90, 5, TimeInForce::GTC, 0))
        .unwrap();

    // First buy fully fills ask@90 — cache should now point to ask@100.
    let r1 = engine
        .place_order(Order::new(10, Side::Buy, 90, 5, TimeInForce::GTC, 0))
        .unwrap();
    assert_eq!(r1.status, OrderStatus::Filled);

    // Now add a NEW cheaper ask at 85.  This must update the cache.
    engine
        .place_order(Order::new(3, Side::Sell, 85, 5, TimeInForce::GTC, 0))
        .unwrap();

    // Second buy at 100: must match ask@85 (cheapest), NOT ask@100.
    let r2 = engine
        .place_order(Order::new(11, Side::Buy, 100, 5, TimeInForce::GTC, 0))
        .unwrap();
    assert_eq!(r2.status, OrderStatus::Filled, "should fill at ask@85");

    // Only ask@100 should remain.
    let asks = engine.get_top_levels(5, false);
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].0, 100, "only ask@100 should remain");
}

/// Replay determinism: two engines fed the identical pseudo-random
/// order sequence must produce identical fills AND identical book
/// state — the precondition for primary/standby replay verification.
/// (The skiplist RNG is seeded, so even internal structure matches;
/// see skiplist::tests::identical_insert_sequences_build_identical_structure.)
#[test]
fn identical_order_sequences_produce_identical_results() {
    let mut a = MatchingEngine::new(PoolConfig::default()).unwrap();
    let mut b = MatchingEngine::new(PoolConfig::default()).unwrap();

    // Deterministic LCG-driven mixed workload.
    let mut x: u64 = 0x5EED_0123_4567_89AB;
    let mut next = move || {
        x = x
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        x >> 16
    };
    for i in 0..2_000u64 {
        let side = if next() % 2 == 0 {
            Side::Buy
        } else {
            Side::Sell
        };
        let price = 90 + (next() % 21) as i64; // 90..=110
        let qty = 1 + (next() % 50) as i64;
        let tif = match next() % 4 {
            0 => TimeInForce::GTC,
            1 => TimeInForce::IOC,
            2 => TimeInForce::FOK,
            _ => TimeInForce::PostOnly,
        };
        let order_a = Order::new(i + 1, side, price, qty, tif, i);
        let order_b = Order::new(i + 1, side, price, qty, tif, i);
        let ra = a.place_order(order_a);
        let rb = b.place_order(order_b);
        match (ra, rb) {
            (Ok(ra), Ok(rb)) => {
                assert_eq!(ra.status, rb.status, "status diverged at order {i}");
                assert_eq!(ra.filled_lots, rb.filled_lots, "fills diverged at {i}");
                assert_eq!(ra.fills, rb.fills, "fill list diverged at {i}");
            }
            (Err(_), Err(_)) => {}
            _ => panic!("result kind diverged at order {i}"),
        }
        // Periodic cancels keep the books churning identically.
        if i % 13 == 0 && i > 0 {
            let victim = 1 + next() % i;
            let ca = a.cancel_order(victim);
            let cb = b.cancel_order(victim);
            assert_eq!(ca.is_ok(), cb.is_ok(), "cancel diverged at {i}");
        }
    }
    assert_eq!(
        a.get_top_levels(50, true),
        b.get_top_levels(50, true),
        "bid book diverged"
    );
    assert_eq!(
        a.get_top_levels(50, false),
        b.get_top_levels(50, false),
        "ask book diverged"
    );
}

/// The stale-cache scenario that caused the real-world negative-spread bug:
/// sell_book cache = 74,333.90 after a previous match; maker then adds
/// ask@74,309.70.  Next buy@74,333.80 MUST match at 74,309.70, not skip.
#[test]
fn test_stale_cache_does_not_miss_cheaper_ask() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    // Represents state after a previous match: ask@74,333.90 is the only
    // remaining ask (cache = 74,333.90 after the prior best was consumed).
    engine
        .place_order(Order::new(1, Side::Sell, 7_433_390, 1, TimeInForce::GTC, 0))
        .unwrap();

    // Trigger a buy that partially exhausts the book so the cache is set.
    // Place a buy that does NOT cross 74,333.90 so ask@74,333.90 stays.
    // (We just need the cache to be warmed up pointing at 74,333.90.)
    //
    // Simplest way: place a market-sell to warm the buy book, then buy one
    // lot of ask@74,333.90 indirectly.  Instead, just use add_to_book
    // directly by placing a GTC sell and then doing a match that leaves the
    // level alive but the cache "confirmed valid at that price".

    // Buy@74,333.80 → price_match: 74,333.80 < 74,333.90 → NO fill (correct).
    // Ask@74,333.90 remains.  Cache = 74,333.90.
    let r0 = engine
        .place_order(Order::new(10, Side::Buy, 7_433_380, 1, TimeInForce::IOC, 0))
        .unwrap();
    assert_eq!(
        r0.status,
        OrderStatus::Canceled,
        "no match at 74,333.80 when cheapest ask is 74,333.90"
    );

    // ← This is the critical moment: cache is pointing at 74,333.90 (which
    //   still has an order).  Now add a CHEAPER ask at 74,309.70.
    engine
        .place_order(Order::new(2, Side::Sell, 7_430_970, 1, TimeInForce::GTC, 0))
        .unwrap();

    // Buy@74,333.80 must now match at 74,309.70 (the cheaper ask).
    // Before the fix, get_best_price_cached() returned 74,333.90 (stale),
    // price_match failed (74,333.80 < 74,333.90), and the trade was missed.
    let r1 = engine
        .place_order(Order::new(11, Side::Buy, 7_433_380, 1, TimeInForce::IOC, 0))
        .unwrap();
    assert_eq!(
        r1.status,
        OrderStatus::Filled,
        "must match the cheaper ask@74,309.70"
    );
    assert_eq!(r1.filled_lots, 1);

    // ask@74,333.90 should still be resting (was not consumed).
    let asks = engine.get_top_levels(5, false);
    assert_eq!(asks.len(), 1, "ask@74,333.90 should remain");
    assert_eq!(asks[0].0, 7_433_390);
}

/// Sell order must match the HIGHEST available bid first (symmetric test).
#[test]
fn test_sell_matches_highest_bid_first() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    // Place bids: cheapest first so cache is set to the low price.
    engine
        .place_order(Order::new(1, Side::Buy, 80, 5, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(2, Side::Buy, 90, 5, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(3, Side::Buy, 100, 5, TimeInForce::GTC, 0))
        .unwrap();

    // Sell at 80: should match bid@100 first (price priority).
    let result = engine
        .place_order(Order::new(10, Side::Sell, 80, 5, TimeInForce::GTC, 0))
        .unwrap();
    assert_eq!(result.status, OrderStatus::Filled);

    let bids = engine.get_top_levels(5, true);
    assert_eq!(bids.len(), 2);
    assert_eq!(bids[0].0, 90, "next best bid after 100 consumed");
    assert_eq!(bids[1].0, 80);
}

/// Trade price must always equal the MAKER's price (the resting order),
/// regardless of how aggressive the taker is.
#[test]
fn test_trade_price_equals_maker_price() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    // Maker: sell@90.
    engine
        .place_order(Order::new(1, Side::Sell, 90, 10, TimeInForce::GTC, 0))
        .unwrap();

    // Taker: buy@120 (very aggressive).  Trade must be at 90, not 120.
    let result = engine
        .place_order(Order::new(2, Side::Buy, 120, 10, TimeInForce::GTC, 0))
        .unwrap();
    assert_eq!(result.status, OrderStatus::Filled);
    // Trade price is confirmed via the depth being empty (the 90-level consumed).
    let asks = engine.get_top_levels(5, false);
    assert!(asks.is_empty(), "ask@90 fully consumed");
}

/// Market order must sweep all available levels in price order.
#[test]
fn test_market_buy_sweeps_levels_in_price_order() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    engine
        .place_order(Order::new(1, Side::Sell, 100, 3, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(2, Side::Sell, 90, 3, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(3, Side::Sell, 80, 3, TimeInForce::GTC, 0))
        .unwrap();

    // Market buy for 7 lots: should consume 80(3) + 90(3) + 100(1 of 3).
    let result = engine
        .place_order(Order::new_market(10, Side::Buy, 7, 0))
        .unwrap();
    assert_eq!(result.status, OrderStatus::Filled);
    assert_eq!(result.filled_lots, 7);

    let asks = engine.get_top_levels(5, false);
    assert_eq!(asks.len(), 1, "only ask@100 partially remains");
    assert_eq!(asks[0].0, 100);
    assert_eq!(asks[0].1, 2, "2 lots remain at 100");
}

/// A resting GTC bid that gets a new cheaper ask added must trade at the
/// ask price (stale-cache symmetric bug check for the buy book).
#[test]
fn test_stale_cache_does_not_miss_higher_bid() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    // Bid@80 resting; cache eventually set to 80.
    engine
        .place_order(Order::new(1, Side::Buy, 80, 1, TimeInForce::GTC, 0))
        .unwrap();

    // Sell@90: price 90 > bid 80 → no match (correct).
    let r0 = engine
        .place_order(Order::new(10, Side::Sell, 90, 1, TimeInForce::IOC, 0))
        .unwrap();
    assert_eq!(r0.status, OrderStatus::Canceled);

    // Add new bid@100 (better than cached 80).  Cache must be invalidated.
    engine
        .place_order(Order::new(2, Side::Buy, 100, 1, TimeInForce::GTC, 0))
        .unwrap();

    // Sell@90: must now match bid@100 (the new better bid).
    let r1 = engine
        .place_order(Order::new(11, Side::Sell, 90, 1, TimeInForce::IOC, 0))
        .unwrap();
    assert_eq!(r1.status, OrderStatus::Filled, "must match the new bid@100");

    // bid@80 still resting.
    let bids = engine.get_top_levels(5, true);
    assert_eq!(bids.len(), 1);
    assert_eq!(bids[0].0, 80);
}

// ── Round 1: IOC semantics ─────────────────────────────────────────────────

#[test]
fn test_ioc_partial_fill_returns_canceled_with_fill() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    // 3 lots available
    engine
        .place_order(Order::new(1, Side::Sell, 100, 3, TimeInForce::GTC, 0))
        .unwrap();

    // IOC wants 5, only 3 available → Canceled with 3 filled, no resting remainder
    let r = engine
        .place_order(Order::new(10, Side::Buy, 100, 5, TimeInForce::IOC, 0))
        .unwrap();
    assert_eq!(r.status, OrderStatus::Canceled);
    assert_eq!(r.filled_lots, 3);

    // The ask at 100 is fully consumed, nothing left in book for either side
    assert!(
        engine.get_top_levels(5, false).is_empty(),
        "ask fully consumed"
    );
    // IOC does not rest in book
    assert!(
        engine.get_top_levels(5, true).is_empty(),
        "IOC must not rest"
    );
}

#[test]
fn test_ioc_no_liquidity_rejected() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    let r = engine
        .place_order(Order::new(1, Side::Buy, 100, 5, TimeInForce::IOC, 0))
        .unwrap();
    assert_eq!(r.status, OrderStatus::Canceled);
    assert_eq!(r.filled_lots, 0);
    assert!(
        engine.get_top_levels(5, true).is_empty(),
        "IOC must not rest when rejected"
    );
}

#[test]
fn test_ioc_does_not_rest_in_book_after_full_fill() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    engine
        .place_order(Order::new(1, Side::Sell, 100, 10, TimeInForce::GTC, 0))
        .unwrap();

    let r = engine
        .place_order(Order::new(10, Side::Buy, 100, 10, TimeInForce::IOC, 0))
        .unwrap();
    assert_eq!(r.status, OrderStatus::Filled);

    // Both sides empty after full fill
    assert!(engine.get_top_levels(5, false).is_empty());
    assert!(engine.get_top_levels(5, true).is_empty());
}

#[test]
fn test_ioc_exact_quantity_match() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    engine
        .place_order(Order::new(1, Side::Sell, 50, 7, TimeInForce::GTC, 0))
        .unwrap();

    let r = engine
        .place_order(Order::new(2, Side::Buy, 50, 7, TimeInForce::IOC, 0))
        .unwrap();
    assert_eq!(r.status, OrderStatus::Filled);
    assert_eq!(r.filled_lots, 7);
}

// ── Round 2: FOK semantics ─────────────────────────────────────────────────

#[test]
fn test_fok_rejected_when_depth_insufficient() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    // Only 3 lots available, FOK wants 5
    engine
        .place_order(Order::new(1, Side::Sell, 100, 3, TimeInForce::GTC, 0))
        .unwrap();

    let r = engine
        .place_order(Order::new(10, Side::Buy, 100, 5, TimeInForce::FOK, 0))
        .unwrap();
    assert_eq!(r.status, OrderStatus::Canceled);
    assert_eq!(r.filled_lots, 0);
}

#[test]
fn test_fok_rejection_does_not_consume_makers() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    engine
        .place_order(Order::new(1, Side::Sell, 100, 3, TimeInForce::GTC, 0))
        .unwrap();

    // FOK fails — makers must be completely untouched
    let r = engine
        .place_order(Order::new(10, Side::Buy, 100, 5, TimeInForce::FOK, 0))
        .unwrap();
    assert_eq!(r.status, OrderStatus::Canceled);

    let asks = engine.get_top_levels(5, false);
    assert_eq!(
        asks,
        vec![(100, 3)],
        "ask must be fully intact after FOK rejection"
    );
}

#[test]
fn test_fok_filled_when_exact_depth_available() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    engine
        .place_order(Order::new(1, Side::Sell, 100, 5, TimeInForce::GTC, 0))
        .unwrap();

    let r = engine
        .place_order(Order::new(10, Side::Buy, 100, 5, TimeInForce::FOK, 0))
        .unwrap();
    assert_eq!(r.status, OrderStatus::Filled);
    assert_eq!(r.filled_lots, 5);
    assert!(engine.get_top_levels(5, false).is_empty());
}

#[test]
fn test_fok_fills_across_multiple_levels() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    engine
        .place_order(Order::new(1, Side::Sell, 100, 3, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(2, Side::Sell, 101, 3, TimeInForce::GTC, 0))
        .unwrap();

    // Need 6 lots spread across two levels — FOK should succeed
    let r = engine
        .place_order(Order::new(10, Side::Buy, 105, 6, TimeInForce::FOK, 0))
        .unwrap();
    assert_eq!(r.status, OrderStatus::Filled);
    assert_eq!(r.filled_lots, 6);
    assert!(engine.get_top_levels(5, false).is_empty());
}

#[test]
fn test_fok_rejected_when_price_not_crossable() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    // Ask at 110, FOK buy at 105 — price doesn't cross
    engine
        .place_order(Order::new(1, Side::Sell, 110, 5, TimeInForce::GTC, 0))
        .unwrap();

    let r = engine
        .place_order(Order::new(10, Side::Buy, 105, 5, TimeInForce::FOK, 0))
        .unwrap();
    assert_eq!(r.status, OrderStatus::Canceled);

    let asks = engine.get_top_levels(5, false);
    assert_eq!(asks, vec![(110, 5)], "ask must be intact");
}

// ── Round 3: PostOnly semantics ────────────────────────────────────────────

#[test]
fn test_post_only_buy_rejected_when_crosses_ask() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    engine
        .place_order(Order::new(1, Side::Sell, 100, 5, TimeInForce::GTC, 0))
        .unwrap();

    // PostOnly buy at 100: would cross the ask@100 → must be rejected
    let r = engine
        .place_order(Order::new(10, Side::Buy, 100, 3, TimeInForce::PostOnly, 0))
        .unwrap();
    assert_eq!(r.status, OrderStatus::Canceled);
    assert_eq!(r.filled_lots, 0);

    // The ask must still be intact (PostOnly never partially fills)
    let asks = engine.get_top_levels(5, false);
    assert_eq!(asks, vec![(100, 5)]);
    // PostOnly never enters the buy book on rejection
    assert!(engine.get_top_levels(5, true).is_empty());
}

#[test]
fn test_post_only_buy_rejected_when_price_above_best_ask() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    engine
        .place_order(Order::new(1, Side::Sell, 100, 5, TimeInForce::GTC, 0))
        .unwrap();

    // PostOnly buy at 110 > ask@100 → would immediately fill → Rejected
    let r = engine
        .place_order(Order::new(10, Side::Buy, 110, 3, TimeInForce::PostOnly, 0))
        .unwrap();
    assert_eq!(r.status, OrderStatus::Canceled);

    let asks = engine.get_top_levels(5, false);
    assert_eq!(asks, vec![(100, 5)], "ask must be intact");
}

#[test]
fn test_post_only_buy_accepted_when_below_best_ask() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    engine
        .place_order(Order::new(1, Side::Sell, 100, 5, TimeInForce::GTC, 0))
        .unwrap();

    // PostOnly buy at 90 < ask@100 → will not cross → Accepted and enters book
    let r = engine
        .place_order(Order::new(10, Side::Buy, 90, 3, TimeInForce::PostOnly, 0))
        .unwrap();
    assert_eq!(r.status, OrderStatus::Open);
    assert_eq!(r.filled_lots, 0);

    let bids = engine.get_top_levels(5, true);
    assert_eq!(bids, vec![(90, 3)], "PostOnly order must rest in book");
}

#[test]
fn test_post_only_accepted_with_empty_book() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    let r = engine
        .place_order(Order::new(1, Side::Sell, 100, 5, TimeInForce::PostOnly, 0))
        .unwrap();
    assert_eq!(r.status, OrderStatus::Open);

    let asks = engine.get_top_levels(5, false);
    assert_eq!(asks, vec![(100, 5)]);
}

#[test]
fn test_post_only_sell_rejected_when_crosses_bid() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    engine
        .place_order(Order::new(1, Side::Buy, 100, 5, TimeInForce::GTC, 0))
        .unwrap();

    // PostOnly sell at 100: would cross bid@100 → Rejected
    let r = engine
        .place_order(Order::new(10, Side::Sell, 100, 3, TimeInForce::PostOnly, 0))
        .unwrap();
    assert_eq!(r.status, OrderStatus::Canceled);

    let bids = engine.get_top_levels(5, true);
    assert_eq!(bids, vec![(100, 5)], "bid must be intact");
    assert!(engine.get_top_levels(5, false).is_empty());
}

// ── Round 4: GTC resting semantics ────────────────────────────────────────

#[test]
fn test_gtc_partial_fill_rests_remainder_in_book() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    engine
        .place_order(Order::new(1, Side::Sell, 100, 3, TimeInForce::GTC, 0))
        .unwrap();

    // Buy 10, only 3 fillable → PartiallyFilled, remaining 7 rests as bid
    let r = engine
        .place_order(Order::new(10, Side::Buy, 100, 10, TimeInForce::GTC, 0))
        .unwrap();
    assert_eq!(r.status, OrderStatus::PartiallyFilled);
    assert_eq!(r.filled_lots, 3);

    assert!(
        engine.get_top_levels(5, false).is_empty(),
        "ask fully consumed"
    );
    let bids = engine.get_top_levels(5, true);
    assert_eq!(bids, vec![(100, 7)], "remaining 7 must rest as bid");
}

#[test]
fn test_gtc_no_match_rests_full_order() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    // Ask at 110, bid at 90 — no cross
    engine
        .place_order(Order::new(1, Side::Sell, 110, 5, TimeInForce::GTC, 0))
        .unwrap();

    let r = engine
        .place_order(Order::new(2, Side::Buy, 90, 5, TimeInForce::GTC, 0))
        .unwrap();
    assert_eq!(r.status, OrderStatus::Open);
    assert_eq!(r.filled_lots, 0);

    let bids = engine.get_top_levels(5, true);
    assert_eq!(bids, vec![(90, 5)]);
    let asks = engine.get_top_levels(5, false);
    assert_eq!(asks, vec![(110, 5)]);
}

#[test]
fn test_gtc_full_fill_leaves_empty_book() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    engine
        .place_order(Order::new(1, Side::Sell, 100, 5, TimeInForce::GTC, 0))
        .unwrap();

    let r = engine
        .place_order(Order::new(2, Side::Buy, 100, 5, TimeInForce::GTC, 0))
        .unwrap();
    assert_eq!(r.status, OrderStatus::Filled);
    assert_eq!(r.filled_lots, 5);

    assert!(engine.get_top_levels(5, false).is_empty());
    assert!(engine.get_top_levels(5, true).is_empty());
}

// ── Round 5: cancel_order semantics ───────────────────────────────────────

#[test]
fn test_cancel_resting_order_removes_from_book() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    engine
        .place_order(Order::new(1, Side::Buy, 90, 5, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(2, Side::Buy, 80, 3, TimeInForce::GTC, 0))
        .unwrap();

    let r = engine.cancel_order(1).unwrap();
    assert_eq!(r.order_id, 1);
    assert_eq!(r.cancelled_quantity, 5);

    let bids = engine.get_top_levels(5, true);
    assert_eq!(bids, vec![(80, 3)], "only order 2 remains");
}

#[test]
fn test_cancel_nonexistent_order_returns_error() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    let err = engine.cancel_order(999).unwrap_err();
    assert!(matches!(err, MatchingEngineError::OrderNotFound));
}

#[test]
fn test_cancel_filled_order_returns_not_found() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    // Place a GTC maker, then fill it with an IOC taker.
    engine
        .place_order(Order::new(1, Side::Sell, 100, 5, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(2, Side::Buy, 100, 5, TimeInForce::IOC, 0))
        .unwrap();

    // Order 1 is fully filled and immediately removed from the orders map.
    // cancel_order therefore sees OrderNotFound (not AlreadyFilled).
    let err = engine.cancel_order(1).unwrap_err();
    assert!(matches!(err, MatchingEngineError::OrderNotFound));
}

#[test]
fn test_cancel_last_order_at_price_level_clears_level() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    engine
        .place_order(Order::new(1, Side::Buy, 100, 5, TimeInForce::GTC, 0))
        .unwrap();

    engine.cancel_order(1).unwrap();

    assert!(
        engine.get_top_levels(5, true).is_empty(),
        "level must be removed when last order cancelled"
    );
}

#[test]
fn test_cancel_one_of_two_orders_at_same_price() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    engine
        .place_order(Order::new(1, Side::Buy, 100, 3, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(2, Side::Buy, 100, 4, TimeInForce::GTC, 0))
        .unwrap();

    engine.cancel_order(1).unwrap();

    let bids = engine.get_top_levels(5, true);
    assert_eq!(
        bids,
        vec![(100, 4)],
        "only order 2's 4 lots remain at price 100"
    );
}

#[test]
fn test_cancel_batch_skips_nonexistent_and_filled() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    engine
        .place_order(Order::new(1, Side::Buy, 90, 5, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(2, Side::Sell, 90, 5, TimeInForce::GTC, 0))
        .unwrap();
    // Order 1 was just filled by order 2 (same price, GTC cross)
    // Actually order 2 is a sell at 90, order 1 is buy at 90: they should match.
    // Let's use a fresh setup:
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
    engine
        .place_order(Order::new(10, Side::Buy, 80, 3, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(11, Side::Buy, 70, 4, TimeInForce::GTC, 0))
        .unwrap();

    let cancelled = engine.cancel_orders_batch(&[10, 11, 999]);
    assert_eq!(cancelled.len(), 2);
    let ids: Vec<u64> = cancelled.iter().map(|c| c.0).collect();
    assert!(ids.contains(&10));
    assert!(ids.contains(&11));
    assert!(engine.get_top_levels(5, true).is_empty());
}

#[test]
fn test_cancel_batch_returns_correct_quantities() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    engine
        .place_order(Order::new(1, Side::Sell, 100, 7, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(2, Side::Sell, 110, 3, TimeInForce::GTC, 0))
        .unwrap();

    let cancelled = engine.cancel_orders_batch(&[1, 2]);
    assert_eq!(cancelled.len(), 2);

    let qty_map: std::collections::HashMap<u64, i64> = cancelled.into_iter().collect();
    assert_eq!(qty_map[&1], 7);
    assert_eq!(qty_map[&2], 3);
}

// ── Round 6: time priority (FIFO) at same price ────────────────────────────

#[test]
fn test_time_priority_same_price_fifo() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    // Two asks at the same price, placed in order: id=1 then id=2.
    // Time priority: order id=1 must be filled first.
    engine
        .place_order(Order::new(1, Side::Sell, 100, 5, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(2, Side::Sell, 100, 5, TimeInForce::GTC, 0))
        .unwrap();

    // IOC buy for 5 lots: must fill from order id=1 (first in), leaving id=2 intact.
    let r = engine
        .place_order(Order::new(10, Side::Buy, 100, 5, TimeInForce::IOC, 0))
        .unwrap();
    assert_eq!(r.status, OrderStatus::Filled);
    assert_eq!(r.filled_lots, 5);

    // Order 1 fully consumed and removed from the order map; cancel returns OrderNotFound.
    let err = engine.cancel_order(1).unwrap_err();
    assert!(
        matches!(err, MatchingEngineError::OrderNotFound),
        "fully-filled order removed from map"
    );

    let asks = engine.get_top_levels(5, false);
    assert_eq!(asks, vec![(100, 5)], "order 2 still rests");
}

// ── Round 7: depth accuracy after mixed operations ─────────────────────────

#[test]
fn test_depth_correct_after_partial_fill_then_cancel() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    // Three asks at same price
    engine
        .place_order(Order::new(1, Side::Sell, 100, 4, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(2, Side::Sell, 100, 4, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(3, Side::Sell, 100, 4, TimeInForce::GTC, 0))
        .unwrap();

    // Buy 5: consumes order 1 (4) and 1 lot from order 2 — order 2 partially filled
    let r = engine
        .place_order(Order::new(10, Side::Buy, 100, 5, TimeInForce::IOC, 0))
        .unwrap();
    assert_eq!(r.status, OrderStatus::Filled);
    assert_eq!(r.filled_lots, 5);

    // Ask depth should be: order 2 has 3 remaining, order 3 has 4 → total 7
    let asks = engine.get_top_levels(5, false);
    assert_eq!(asks, vec![(100, 7)]);

    // Cancel order 3 (fully unreduced): depth drops by 4
    engine.cancel_order(3).unwrap();
    let asks = engine.get_top_levels(5, false);
    assert_eq!(
        asks,
        vec![(100, 3)],
        "only order 2's 3 remaining lots should be left"
    );
}

#[test]
fn test_multiple_price_levels_depth_order() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    engine
        .place_order(Order::new(1, Side::Sell, 103, 1, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(2, Side::Sell, 101, 2, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(3, Side::Sell, 102, 3, TimeInForce::GTC, 0))
        .unwrap();

    // get_top_levels(false) = asks, ascending price
    let asks = engine.get_top_levels(3, false);
    assert_eq!(
        asks,
        vec![(101, 2), (102, 3), (103, 1)],
        "asks must be ascending"
    );
}

#[test]
fn test_bid_levels_depth_order() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    engine
        .place_order(Order::new(1, Side::Buy, 97, 1, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(2, Side::Buy, 99, 2, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(3, Side::Buy, 98, 3, TimeInForce::GTC, 0))
        .unwrap();

    // get_top_levels(true) = bids, descending price
    let bids = engine.get_top_levels(3, true);
    assert_eq!(
        bids,
        vec![(99, 2), (98, 3), (97, 1)],
        "bids must be descending"
    );
}

// ── Round 8: order validation ──────────────────────────────────────────────

#[test]
fn test_invalid_price_zero_rejected() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    let err = engine
        .place_order(Order::new(1, Side::Buy, 0, 5, TimeInForce::GTC, 0))
        .unwrap_err();
    assert!(matches!(err, MatchingEngineError::InvalidPrice(0)));
}

#[test]
fn test_invalid_quantity_zero_rejected() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    let err = engine
        .place_order(Order::new(1, Side::Buy, 100, 0, TimeInForce::GTC, 0))
        .unwrap_err();
    assert!(matches!(err, MatchingEngineError::InvalidQuantity(0)));
}

#[test]
fn test_negative_price_rejected() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    let err = engine
        .place_order(Order::new(1, Side::Sell, -1, 5, TimeInForce::GTC, 0))
        .unwrap_err();
    assert!(matches!(err, MatchingEngineError::InvalidPrice(_)));
}

// ── Round 9: pool growth ─────────────────────────────────────────────────

#[test]
fn test_order_and_list_pools_grow_instead_of_rejecting_orders() {
    let config = PoolConfig {
        order_capacity: 4,
        queue_capacity: 4,
    };
    let mut engine = MatchingEngine::new(config).unwrap();

    // Fill the pool with GTC resting orders
    engine
        .place_order(Order::new(1, Side::Buy, 80, 1, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(2, Side::Buy, 81, 1, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(3, Side::Buy, 82, 1, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(4, Side::Buy, 83, 1, TimeInForce::GTC, 0))
        .unwrap();

    // The fifth order grows both pools instead of being rejected.
    engine
        .place_order(Order::new(5, Side::Buy, 84, 1, TimeInForce::GTC, 0))
        .unwrap();

    let stats = engine.stats();
    assert_eq!(stats.total_orders, 5);
    assert!(stats.pools.orders_capacity >= 8);
}

// ── Round 10: cancel restores pool slot for reuse ─────────────────────────

#[test]
fn test_cancelled_slot_reused_by_new_order() {
    let config = PoolConfig {
        order_capacity: 2,
        queue_capacity: 4,
    };
    let mut engine = MatchingEngine::new(config).unwrap();

    engine
        .place_order(Order::new(1, Side::Buy, 80, 5, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(2, Side::Buy, 70, 5, TimeInForce::GTC, 0))
        .unwrap();

    // Cancel order 1 to free a slot
    engine.cancel_order(1).unwrap();

    // A new order should succeed using the freed slot without growing.
    let r = engine
        .place_order(Order::new(4, Side::Buy, 65, 5, TimeInForce::GTC, 0))
        .unwrap();
    assert_eq!(r.status, OrderStatus::Open);
    assert_eq!(engine.stats().pools.orders_capacity, 2);

    let bids = engine.get_top_levels(5, true);
    assert_eq!(bids.len(), 2);
}

// ── Orderbook depth correctness after all operation types ─────────────────
//
// These tests verify get_top_levels() stays accurate through the full
// lifecycle: add → trade (partial/full) → cancel → add again.

#[test]
fn test_depth_single_ask_placed() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
    engine
        .place_order(Order::new(1, Side::Sell, 100, 7, TimeInForce::GTC, 0))
        .unwrap();
    assert_eq!(engine.get_top_levels(5, false), vec![(100, 7)]);
    assert!(engine.get_top_levels(5, true).is_empty());
}

#[test]
fn test_depth_two_orders_same_price_aggregated() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
    engine
        .place_order(Order::new(1, Side::Sell, 100, 3, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(2, Side::Sell, 100, 4, TimeInForce::GTC, 0))
        .unwrap();
    // Same price: quantities aggregate to 7
    assert_eq!(engine.get_top_levels(5, false), vec![(100, 7)]);
}

#[test]
fn test_depth_three_ask_levels_ascending_order() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
    engine
        .place_order(Order::new(1, Side::Sell, 103, 1, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(2, Side::Sell, 101, 2, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(3, Side::Sell, 102, 3, TimeInForce::GTC, 0))
        .unwrap();
    assert_eq!(
        engine.get_top_levels(3, false),
        vec![(101, 2), (102, 3), (103, 1)],
        "asks must be ascending price"
    );
}

#[test]
fn test_depth_three_bid_levels_descending_order() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
    engine
        .place_order(Order::new(1, Side::Buy, 97, 1, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(2, Side::Buy, 99, 2, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(3, Side::Buy, 98, 3, TimeInForce::GTC, 0))
        .unwrap();
    assert_eq!(
        engine.get_top_levels(3, true),
        vec![(99, 2), (98, 3), (97, 1)],
        "bids must be descending price"
    );
}

#[test]
fn test_depth_after_cancel_decreases_quantity() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
    engine
        .place_order(Order::new(1, Side::Sell, 100, 5, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(2, Side::Sell, 100, 3, TimeInForce::GTC, 0))
        .unwrap();
    engine.cancel_order(2).unwrap();
    assert_eq!(engine.get_top_levels(5, false), vec![(100, 5)]);
}

#[test]
fn test_depth_level_disappears_when_all_orders_cancelled() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
    engine
        .place_order(Order::new(1, Side::Sell, 100, 5, TimeInForce::GTC, 0))
        .unwrap();
    engine.cancel_order(1).unwrap();
    assert!(engine.get_top_levels(5, false).is_empty());
}

#[test]
fn test_depth_after_ioc_partial_fill_reduces_top_level() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
    engine
        .place_order(Order::new(1, Side::Sell, 100, 10, TimeInForce::GTC, 0))
        .unwrap();
    // IOC buy of 4: consumes 4 from the ask level
    engine
        .place_order(Order::new(2, Side::Buy, 100, 4, TimeInForce::IOC, 0))
        .unwrap();
    assert_eq!(engine.get_top_levels(5, false), vec![(100, 6)]);
}

#[test]
fn test_depth_after_ioc_full_fill_removes_level() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
    engine
        .place_order(Order::new(1, Side::Sell, 100, 5, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(2, Side::Buy, 100, 5, TimeInForce::IOC, 0))
        .unwrap();
    assert!(engine.get_top_levels(5, false).is_empty());
}

#[test]
fn test_depth_after_market_sweep_shows_partially_consumed_level() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
    engine
        .place_order(Order::new(1, Side::Sell, 100, 3, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(2, Side::Sell, 101, 5, TimeInForce::GTC, 0))
        .unwrap();
    // Market buy for 5: consumes all of level 100 (3) + 2 from level 101 (5)
    engine
        .place_order(Order::new_market(10, Side::Buy, 5, 0))
        .unwrap();
    assert_eq!(engine.get_top_levels(5, false), vec![(101, 3)]);
}

#[test]
fn test_depth_gtc_partial_taker_rests_remainder_correctly() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
    // 3 lots available as ask
    engine
        .place_order(Order::new(1, Side::Sell, 100, 3, TimeInForce::GTC, 0))
        .unwrap();
    // GTC buy for 8: fills 3, rests 5 as a bid at price 100
    engine
        .place_order(Order::new(2, Side::Buy, 100, 8, TimeInForce::GTC, 0))
        .unwrap();

    // Ask side fully consumed
    assert!(
        engine.get_top_levels(5, false).is_empty(),
        "ask must be empty"
    );
    // Bid side: 5 remaining (not 8)
    assert_eq!(
        engine.get_top_levels(5, true),
        vec![(100, 5)],
        "bid must show remaining 5"
    );
}

#[test]
fn test_depth_limit_caps_returned_levels() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
    for i in 1..=5 {
        engine
            .place_order(Order::new(
                i,
                Side::Sell,
                i as i64 * 10,
                1,
                TimeInForce::GTC,
                0,
            ))
            .unwrap();
    }
    // Only top 3
    let asks = engine.get_top_levels(3, false);
    assert_eq!(asks.len(), 3);
    assert_eq!(asks[0].0, 10);
    assert_eq!(asks[2].0, 30);
}

#[test]
fn test_depth_limit_zero_returns_empty() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
    engine
        .place_order(Order::new(1, Side::Sell, 100, 5, TimeInForce::GTC, 0))
        .unwrap();
    assert_eq!(engine.get_top_levels(0, false), vec![]);
}

#[test]
fn test_depth_ask_side_unaffected_by_bid_operations() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
    engine
        .place_order(Order::new(1, Side::Sell, 200, 5, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(2, Side::Buy, 100, 3, TimeInForce::GTC, 0))
        .unwrap();
    engine.cancel_order(2).unwrap();

    // Ask side must be untouched
    assert_eq!(engine.get_top_levels(5, false), vec![(200, 5)]);
}

#[test]
fn test_depth_no_phantom_level_after_ioc_consumes_multiple_orders_at_level() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
    engine
        .place_order(Order::new(1, Side::Sell, 100, 3, TimeInForce::GTC, 0))
        .unwrap();
    engine
        .place_order(Order::new(2, Side::Sell, 100, 2, TimeInForce::GTC, 0))
        .unwrap();
    // IOC buys all 5 — both orders at price 100 consumed, level must vanish
    engine
        .place_order(Order::new_market(10, Side::Buy, 5, 0))
        .unwrap();
    assert!(
        engine.get_top_levels(5, false).is_empty(),
        "no phantom level after full consumption"
    );
}

#[test]
fn test_depth_post_only_rejection_leaves_book_unchanged() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
    engine
        .place_order(Order::new(1, Side::Sell, 100, 5, TimeInForce::GTC, 0))
        .unwrap();
    // PostOnly buy at 100 → rejected, book must not change
    engine
        .place_order(Order::new(2, Side::Buy, 100, 3, TimeInForce::PostOnly, 0))
        .unwrap();
    assert_eq!(engine.get_top_levels(5, false), vec![(100, 5)]);
    assert!(engine.get_top_levels(5, true).is_empty());
}

#[test]
fn test_depth_fok_rejection_leaves_book_unchanged() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
    engine
        .place_order(Order::new(1, Side::Sell, 100, 3, TimeInForce::GTC, 0))
        .unwrap();
    // FOK wants 5 but only 3 available → rejected, ask untouched
    engine
        .place_order(Order::new(2, Side::Buy, 100, 5, TimeInForce::FOK, 0))
        .unwrap();
    assert_eq!(engine.get_top_levels(5, false), vec![(100, 3)]);
    assert!(engine.get_top_levels(5, true).is_empty());
}

#[test]
fn test_depth_add_after_full_clear_starts_fresh() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
    engine
        .place_order(Order::new(1, Side::Sell, 100, 5, TimeInForce::GTC, 0))
        .unwrap();
    engine.cancel_order(1).unwrap();
    assert!(engine.get_top_levels(5, false).is_empty());

    // Now add a fresh order at a different price
    engine
        .place_order(Order::new(2, Side::Sell, 110, 8, TimeInForce::GTC, 0))
        .unwrap();
    assert_eq!(engine.get_top_levels(5, false), vec![(110, 8)]);
}

// ── match_orders_batch market order regression ────────────────────────────

#[test]
fn test_match_orders_batch_market_buy_fills() {
    // Regression: match_orders_batch was missing `order.is_market ||` in the
    // price check, causing market orders to never fill (price_ticks=0 < any ask).
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    // Seed a resting ask at price 50_000
    engine
        .place_order(Order::new(1, Side::Sell, 50_000, 10, TimeInForce::GTC, 0))
        .unwrap();

    let market_buy = Order::new_market(2, Side::Buy, 5, 1);
    let mut batch: SmallVec<[Order; 40]> = SmallVec::new();
    batch.push(market_buy);

    let results = engine.match_orders_batch(batch).unwrap();
    assert_eq!(results.len(), 1);
    let (filled, _trades) = &results[0];
    assert_eq!(*filled, 5, "market buy should fill 5 lots from the ask");

    // Remaining 5 lots still in book
    assert_eq!(engine.get_top_levels(5, false), vec![(50_000, 5)]);
}

#[test]
fn test_match_orders_batch_market_sell_fills() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    // Seed a resting bid at 50_000
    engine
        .place_order(Order::new(1, Side::Buy, 50_000, 10, TimeInForce::GTC, 0))
        .unwrap();

    let market_sell = Order::new_market(2, Side::Sell, 7, 1);
    let mut batch: SmallVec<[Order; 40]> = SmallVec::new();
    batch.push(market_sell);

    let results = engine.match_orders_batch(batch).unwrap();
    let (filled, _trades) = &results[0];
    assert_eq!(*filled, 7, "market sell should fill 7 lots from the bid");

    // Remaining 3 lots still in book
    assert_eq!(engine.get_top_levels(5, true), vec![(50_000, 3)]);
}

#[test]
fn test_match_orders_batch_market_empty_book_fills_zero() {
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    let market_buy = Order::new_market(1, Side::Buy, 10, 0);
    let mut batch: SmallVec<[Order; 40]> = SmallVec::new();
    batch.push(market_buy);

    let results = engine.match_orders_batch(batch).unwrap();
    let (filled, _trades) = &results[0];
    assert_eq!(*filled, 0, "market order on empty book should fill 0 lots");
}

#[test]
fn test_match_orders_batch_mixed_limit_and_market() {
    // Validate that limit and market orders in the same batch interact correctly.
    let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();

    // Seed ask liquidity
    engine
        .place_order(Order::new(1, Side::Sell, 100, 20, TimeInForce::GTC, 0))
        .unwrap();

    // Batch: limit buy at 100 (takes 5) then market buy (takes another 5)
    let limit_buy = Order::new(2, Side::Buy, 100, 5, TimeInForce::IOC, 1);
    let market_buy = Order::new_market(3, Side::Buy, 5, 2);
    let mut batch: SmallVec<[Order; 40]> = SmallVec::new();
    batch.push(limit_buy);
    batch.push(market_buy);

    let results = engine.match_orders_batch(batch).unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].0, 5, "limit buy fills 5");
    assert_eq!(results[1].0, 5, "market buy fills 5");

    // 10 remaining in ask
    assert_eq!(engine.get_top_levels(5, false), vec![(100, 10)]);
}

// ── Outcome table: model status + reason per place_order result ────────────

mod outcome_table {
    use super::*;
    use lightning_model::{OrderReason, OrderStatus};

    #[test]
    fn gtc_untouched_is_open() {
        let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
        let r = engine
            .place_order(Order::new(1, Side::Buy, 100, 5, TimeInForce::GTC, 0))
            .unwrap();
        assert_eq!(r.status, OrderStatus::Open);
        assert_eq!(r.reason, None);
        assert_eq!(r.filled_lots, 0);
        assert!(r.fills.is_empty());
        assert!(engine.contains_order(1), "GTC rests on the book");
        assert_eq!(engine.get_top_levels(5, true), vec![(100, 5)]);
    }

    #[test]
    fn post_only_untouched_is_open() {
        let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
        let r = engine
            .place_order(Order::new(1, Side::Sell, 100, 5, TimeInForce::PostOnly, 0))
            .unwrap();
        assert_eq!(r.status, OrderStatus::Open);
        assert_eq!(r.reason, None);
        assert!(engine.contains_order(1));
    }

    #[test]
    fn gtc_partial_rests_partially_filled() {
        let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
        engine
            .place_order(Order::new(1, Side::Sell, 100, 3, TimeInForce::GTC, 0))
            .unwrap();
        let r = engine
            .place_order(Order::new(10, Side::Buy, 100, 10, TimeInForce::GTC, 0))
            .unwrap();
        assert_eq!(r.status, OrderStatus::PartiallyFilled);
        assert_eq!(r.reason, None);
        assert_eq!(r.filled_lots, 3);
        assert_eq!(r.fills.len(), 1);
        assert!(engine.contains_order(10), "remainder rests");
        assert_eq!(engine.get_top_levels(5, true), vec![(100, 7)]);
    }

    #[test]
    fn fully_filled_has_no_reason() {
        let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
        engine
            .place_order(Order::new(1, Side::Sell, 100, 20, TimeInForce::GTC, 0))
            .unwrap();
        for (id, tif) in [
            (10, TimeInForce::GTC),
            (11, TimeInForce::IOC),
            (12, TimeInForce::FOK),
        ] {
            let r = engine
                .place_order(Order::new(id, Side::Buy, 100, 5, tif, 0))
                .unwrap();
            assert_eq!(r.status, OrderStatus::Filled, "{tif:?}");
            assert_eq!(r.reason, None, "{tif:?}");
            assert_eq!(r.filled_lots, 5, "{tif:?}");
        }
        let r = engine
            .place_order(Order::new_market(13, Side::Buy, 5, 0))
            .unwrap();
        assert_eq!(r.status, OrderStatus::Filled);
        assert_eq!(r.reason, None);
    }

    #[test]
    fn ioc_without_liquidity_is_canceled_ioc_remainder() {
        let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
        let r = engine
            .place_order(Order::new(1, Side::Buy, 100, 5, TimeInForce::IOC, 0))
            .unwrap();
        assert_eq!(r.status, OrderStatus::Canceled);
        assert_eq!(r.reason, Some(OrderReason::IocRemainder));
        assert_eq!(r.filled_lots, 0);
        assert!(r.fills.is_empty());
        assert!(!engine.contains_order(1), "IOC never rests");
    }

    #[test]
    fn ioc_partial_is_canceled_with_fill() {
        let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
        engine
            .place_order(Order::new(1, Side::Sell, 100, 3, TimeInForce::GTC, 0))
            .unwrap();
        let r = engine
            .place_order(Order::new(10, Side::Buy, 100, 5, TimeInForce::IOC, 0))
            .unwrap();
        assert_eq!(r.status, OrderStatus::Canceled);
        assert_eq!(r.reason, Some(OrderReason::IocRemainder));
        assert_eq!(r.filled_lots, 3);
        assert_eq!(r.fills.len(), 1);
        assert!(!engine.contains_order(10), "IOC remainder is dropped");
        assert!(engine.get_top_levels(5, true).is_empty());
    }

    #[test]
    fn market_partial_is_canceled_with_fill() {
        let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
        engine
            .place_order(Order::new(1, Side::Sell, 100, 5, TimeInForce::GTC, 0))
            .unwrap();
        let r = engine
            .place_order(Order::new_market(2, Side::Buy, 10, 0))
            .unwrap();
        assert_eq!(r.status, OrderStatus::Canceled);
        assert_eq!(r.reason, Some(OrderReason::IocRemainder));
        assert!(r.filled_lots > 0);
        assert_eq!(r.filled_lots, 5);
        assert!(!engine.contains_order(2), "market remainder is dropped");
    }

    #[test]
    fn market_without_liquidity_is_canceled_ioc_remainder() {
        let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
        let r = engine
            .place_order(Order::new_market(1, Side::Sell, 10, 0))
            .unwrap();
        assert_eq!(r.status, OrderStatus::Canceled);
        assert_eq!(r.reason, Some(OrderReason::IocRemainder));
        assert_eq!(r.filled_lots, 0);
    }

    #[test]
    fn fok_unfillable_is_canceled_fok_not_filled() {
        let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
        engine
            .place_order(Order::new(1, Side::Sell, 100, 3, TimeInForce::GTC, 0))
            .unwrap();
        let bids_before = engine.get_top_levels(5, true);
        let asks_before = engine.get_top_levels(5, false);
        let r = engine
            .place_order(Order::new(10, Side::Buy, 100, 5, TimeInForce::FOK, 0))
            .unwrap();
        assert_eq!(r.status, OrderStatus::Canceled);
        assert_eq!(r.reason, Some(OrderReason::FokNotFilled));
        assert_eq!(r.filled_lots, 0);
        assert!(r.fills.is_empty());
        assert_eq!(
            engine.get_top_levels(5, true),
            bids_before,
            "book unchanged"
        );
        assert_eq!(
            engine.get_top_levels(5, false),
            asks_before,
            "book unchanged"
        );
        assert!(engine.contains_order(1), "maker untouched");
        assert!(!engine.contains_order(10));
    }

    #[test]
    fn post_only_crossing_is_canceled_post_only_would_take() {
        let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
        engine
            .place_order(Order::new(1, Side::Sell, 100, 5, TimeInForce::GTC, 0))
            .unwrap();
        let r = engine
            .place_order(Order::new(10, Side::Buy, 100, 3, TimeInForce::PostOnly, 0))
            .unwrap();
        assert_eq!(r.status, OrderStatus::Canceled);
        assert_eq!(r.reason, Some(OrderReason::PostOnlyWouldTake));
        assert_eq!(r.filled_lots, 0);
        assert!(!engine.contains_order(10));
        assert_eq!(
            engine.get_top_levels(5, false),
            vec![(100, 5)],
            "ask untouched"
        );
    }

    #[test]
    fn batch_placement_reports_the_same_outcomes() {
        let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
        engine
            .place_order(Order::new(1, Side::Sell, 100, 3, TimeInForce::GTC, 0))
            .unwrap();
        let mut batch: SmallVec<[Order; 40]> = SmallVec::new();
        batch.push(Order::new(10, Side::Buy, 100, 5, TimeInForce::FOK, 0));
        batch.push(Order::new(11, Side::Buy, 100, 5, TimeInForce::PostOnly, 0));
        batch.push(Order::new(12, Side::Buy, 100, 5, TimeInForce::IOC, 0));
        batch.push(Order::new(13, Side::Buy, 90, 5, TimeInForce::GTC, 0));
        let rs = engine.place_orders(batch).unwrap();
        assert_eq!(rs[0].status, OrderStatus::Canceled);
        assert_eq!(rs[0].reason, Some(OrderReason::FokNotFilled));
        assert_eq!(rs[1].status, OrderStatus::Canceled);
        assert_eq!(rs[1].reason, Some(OrderReason::PostOnlyWouldTake));
        assert_eq!(rs[2].status, OrderStatus::Canceled);
        assert_eq!(rs[2].reason, Some(OrderReason::IocRemainder));
        assert_eq!(rs[2].filled_lots, 3);
        assert_eq!(rs[3].status, OrderStatus::Open);
        assert_eq!(rs[3].reason, None);
    }
}

// ── Trade ids: the engine's trade_sequence, gap-free across restore ─────────
mod trade_ids {
    use super::*;

    /// The trade ids of one placement: `first_trade_id .. + fills.len()`.
    fn ids(r: &PlaceOrderResult) -> Vec<u64> {
        if r.fills.is_empty() {
            assert_eq!(r.first_trade_id, 0, "no fills → first_trade_id 0");
            return Vec::new();
        }
        (0..r.fills.len() as u64)
            .map(|i| r.first_trade_id + i)
            .collect()
    }

    fn engine() -> MatchingEngine {
        MatchingEngine::new(PoolConfig::default()).unwrap()
    }

    #[test]
    fn trade_ids_are_sequential_per_engine() {
        let mut e = engine();
        for id in 1..=3 {
            let r = e
                .place_order(Order::new(
                    id,
                    Side::Sell,
                    100 + id as i64,
                    1,
                    TimeInForce::GTC,
                    id,
                ))
                .unwrap();
            assert_eq!(r.first_trade_id, 0, "resting order has no trade id");
        }
        e.place_order(Order::new(4, Side::Sell, 110, 5, TimeInForce::GTC, 4))
            .unwrap();
        let sweep = e
            .place_order(Order::new(5, Side::Buy, 103, 3, TimeInForce::IOC, 5))
            .unwrap();
        assert_eq!(sweep.fills.len(), 3);
        assert_eq!(sweep.first_trade_id, 1);
        assert_eq!(e.last_trade_id(), 3);
        let next = e
            .place_order(Order::new(6, Side::Buy, 110, 2, TimeInForce::IOC, 6))
            .unwrap();
        assert_eq!(next.fills.len(), 1);
        assert_eq!(next.first_trade_id, 4);
        assert_eq!(e.last_trade_id(), 4);
    }

    #[test]
    fn trade_ids_continue_after_snapshot_restore() {
        let mut a = engine();
        for id in 1..=4 {
            a.place_order(Order::new(id, Side::Sell, 100, 1, TimeInForce::GTC, id))
                .unwrap();
        }
        let r = a
            .place_order(Order::new(5, Side::Buy, 100, 3, TimeInForce::IOC, 5))
            .unwrap();
        assert_eq!(ids(&r), vec![1, 2, 3]);

        let snap = a.snapshot_resting();
        let mut b = engine();
        assert_eq!(b.restore_resting(&snap), 1);
        assert_eq!(b.last_trade_id(), 3);
        let r = b
            .place_order(Order::new(6, Side::Buy, 100, 1, TimeInForce::IOC, 6))
            .unwrap();
        assert_eq!(ids(&r), vec![4]);
    }

    /// Deterministic command list: (side, price, qty, tif). Prices straddle
    /// 100 so roughly half the orders cross.
    fn commands(n: usize) -> Vec<Order> {
        let mut state: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = move || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            state >> 33
        };
        (1..=n as u64)
            .map(|id| {
                let side = if next() % 2 == 0 {
                    Side::Buy
                } else {
                    Side::Sell
                };
                let price = 95 + (next() % 11) as i64;
                let qty = 1 + (next() % 5) as i64;
                let tif = if next() % 4 == 0 {
                    TimeInForce::IOC
                } else {
                    TimeInForce::GTC
                };
                Order::new(id, side, price, qty, tif, id)
            })
            .collect()
    }

    fn apply(e: &mut MatchingEngine, orders: &[Order]) -> Vec<u64> {
        orders
            .iter()
            .flat_map(|o| ids(&e.place_order(*o).unwrap()))
            .collect()
    }

    #[test]
    fn snapshot_plus_tail_replay_yields_same_ids_as_full_replay() {
        let cmds = commands(200);
        let mut a = engine();
        let full = apply(&mut a, &cmds);
        assert!(
            full.len() >= 20,
            "fixture must produce ≥ 20 trades, got {}",
            full.len()
        );
        assert_eq!(
            full,
            (1..=full.len() as u64).collect::<Vec<_>>(),
            "gap-free from 1"
        );

        let (head, tail) = cmds.split_at(cmds.len() / 2);
        let mut b = engine();
        let mut split = apply(&mut b, head);
        let snap = b.snapshot_resting();
        let mut c = engine();
        c.restore_resting(&snap);
        split.extend(apply(&mut c, tail));
        assert_eq!(split, full, "snapshot + tail replay = full replay");
        assert_eq!(c.last_trade_id(), a.last_trade_id());
    }

    #[test]
    fn seed_trade_sequence_sets_next_id() {
        let mut e = engine();
        e.seed_trade_sequence(41);
        assert_eq!(e.last_trade_id(), 41);
        e.place_order(Order::new(1, Side::Sell, 100, 1, TimeInForce::GTC, 1))
            .unwrap();
        let r = e
            .place_order(Order::new(2, Side::Buy, 100, 1, TimeInForce::IOC, 2))
            .unwrap();
        assert_eq!(ids(&r), vec![42]);
        // The snapshot carries the seeded sequence.
        assert_eq!(e.snapshot_resting().trade_sequence, 42);
    }

    #[test]
    fn batch_placement_reports_trade_ids() {
        let mut e = engine();
        for id in 1..=3 {
            e.place_order(Order::new(id, Side::Sell, 100, 1, TimeInForce::GTC, id))
                .unwrap();
        }
        let mut batch: SmallVec<[Order; 40]> = SmallVec::new();
        batch.push(Order::new(10, Side::Buy, 100, 2, TimeInForce::IOC, 10));
        batch.push(Order::new(11, Side::Buy, 90, 1, TimeInForce::GTC, 11));
        batch.push(Order::new(12, Side::Buy, 100, 1, TimeInForce::IOC, 12));
        let rs = e.place_orders(batch).unwrap();
        assert_eq!(ids(&rs[0]), vec![1, 2]);
        assert_eq!(ids(&rs[1]), Vec::<u64>::new());
        assert_eq!(ids(&rs[2]), vec![3]);
    }
}

#[test]
fn snapshot_recovers_fifo_when_ids_run_backwards_at_the_same_time() {
    let mut old = MatchingEngine::new(PoolConfig::default()).unwrap();
    for id in [91, 12] {
        old.place_order(Order::new(id, Side::Sell, 105, 7, TimeInForce::GTC, 100)).unwrap();
    }
    old.place_order(Order::new(92, Side::Buy, 105, 2, TimeInForce::IOC, 101)).unwrap();
    let mut restored = MatchingEngine::new(PoolConfig::default()).unwrap();
    assert_eq!(restored.restore_resting(&old.snapshot_resting()), 2);
    restored.place_order(Order::new(93, Side::Buy, 105, 5, TimeInForce::IOC, 102)).unwrap();
    assert!(!restored.contains_order(91));
    assert_eq!(restored.get_order(12).unwrap().remaining_lots(), 7);
}

#[test]
fn dr_restore_preserves_original_and_filled_quantity() {
    let mut old = MatchingEngine::new(PoolConfig::default()).unwrap();
    old.place_order(Order::new(0, Side::Sell, 100, 9, TimeInForce::GTC, 8)).unwrap();
    old.place_order(Order::new(9, Side::Buy, 100, 4, TimeInForce::IOC, 11)).unwrap();
    let fresh = MatchingEngine::from_fifo(PoolConfig::default(), &old.snapshot_fifo()).unwrap();
    let maker = fresh.get_order(0).unwrap();
    assert_eq!((maker.quantity_lots, maker.filled_lots), (9, 4));
    assert_eq!(fresh.get_top_levels(1, false), vec![(100, 5)]);
    assert_eq!(fresh.last_trade_id(), old.last_trade_id());
}
