use super::*;

// ── parse_depth_snapshot tests ────────────────────────────────────────────

#[test]
fn test_parse_depth_snapshot_valid() {
    let json =
        r#"{"b":[["50000.5","0.1"],["50000.0","0.2"]],"a":[["50001.5","0.1"],["50002.0","0.3"]]}"#;
    let levels = parse_depth_snapshot(json).expect("should parse");
    assert_eq!(levels.len(), 2);
    assert!((levels[0].bid_price - 50000.5).abs() < 1e-9);
    assert!((levels[0].ask_price - 50001.5).abs() < 1e-9);
    assert!((levels[0].bid_qty - 0.1).abs() < 1e-9);
}

#[test]
fn test_parse_depth_snapshot_invalid_json() {
    assert!(parse_depth_snapshot("not json").is_none());
    assert!(parse_depth_snapshot("{}").is_none());
}

#[test]
fn test_parse_depth_snapshot_crossed_rejected() {
    // bid >= ask should be filtered out
    let json = r#"{"b":[["50002.0","0.1"]],"a":[["50001.0","0.1"]]}"#;
    let result = parse_depth_snapshot(json);
    assert!(result.is_none());
}

// ── Inventory tests ───────────────────────────────────────────────────────

#[test]
fn test_inventory_buy_fill_increases_position() {
    let mut inv = Inventory::default();
    inv.apply_fill(1, "buy", 50000.0, 0.01, true);
    assert!((inv.position - 0.01).abs() < 1e-10);
}

#[test]
fn test_inventory_sell_fill_decreases_position() {
    let mut inv = Inventory::default();
    // First establish a position.
    inv.apply_fill(1, "buy", 50000.0, 0.01, true);
    inv.apply_fill(2, "sell", 51000.0, 0.01, true);
    assert!(inv.position.abs() < 1e-10);
}

#[test]
fn test_inventory_partial_fill_tracked_incrementally() {
    let mut inv = Inventory::default();
    // First partial fill of 0.005.
    inv.apply_fill(1, "buy", 50000.0, 0.005, false);
    assert!((inv.position - 0.005).abs() < 1e-10);
    // Second cumulative fill brings total to 0.01.
    inv.apply_fill(1, "buy", 50000.0, 0.01, true);
    assert!((inv.position - 0.01).abs() < 1e-10);
}

#[test]
fn test_inventory_realized_pnl_on_sell() {
    let mut inv = Inventory::default();
    inv.apply_fill(1, "buy", 50000.0, 0.01, true);
    // Sell at 51000 → realized PnL = 0.01 * (51000 - 50000) = 10.
    inv.apply_fill(2, "sell", 51000.0, 0.01, true);
    assert!((inv.realized_pnl - 10.0).abs() < 1e-6);
}

#[test]
fn test_inventory_avg_cost_running_weighted_average() {
    let mut inv = Inventory::default();
    // Buy 0.01 at 50000 and 0.01 at 52000 → avg = 51000.
    inv.apply_fill(1, "buy", 50000.0, 0.01, true);
    inv.apply_fill(2, "buy", 52000.0, 0.01, true);
    assert!((inv.avg_cost - 51000.0).abs() < 1e-6);
}

#[test]
fn test_inventory_final_fill_removes_tracker() {
    let mut inv = Inventory::default();
    inv.apply_fill(1, "buy", 50000.0, 0.005, false);
    assert!(inv.order_fill_tracker.contains_key(&1));
    inv.apply_fill(1, "buy", 50000.0, 0.01, true);
    // Final fill removes the tracker entry.
    assert!(!inv.order_fill_tracker.contains_key(&1));
}

// ── QuoteBook tests ───────────────────────────────────────────────────────

fn make_quote(id: i64, side: &'static str, price: f64) -> Quote {
    Quote {
        order_id: id,
        side,
        price,
        qty: 0.001,
        filled: 0.0,
    }
}

#[test]
fn test_quotebook_all_ids() {
    let mut book = QuoteBook::default();
    book.bids.push(make_quote(1, "buy", 100.0));
    book.asks.push(make_quote(2, "sell", 101.0));
    let ids = book.all_ids();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&1));
    assert!(ids.contains(&2));
}

#[test]
fn test_quotebook_remove() {
    let mut book = QuoteBook::default();
    book.bids.push(make_quote(1, "buy", 100.0));
    book.asks.push(make_quote(2, "sell", 101.0));
    book.remove(1);
    assert_eq!(book.bids.len(), 0);
    assert_eq!(book.asks.len(), 1);
}

#[test]
fn test_quotebook_is_empty() {
    let mut book = QuoteBook::default();
    assert!(book.is_empty());
    book.bids.push(make_quote(1, "buy", 100.0));
    assert!(!book.is_empty());
}

#[test]
fn test_quotebook_find_mut() {
    let mut book = QuoteBook::default();
    book.bids.push(make_quote(1, "buy", 100.0));
    let q = book.find_mut(1).expect("should find");
    q.filled = 0.001;
    assert!((book.bids[0].filled - 0.001).abs() < 1e-10);
    assert!(book.find_mut(99).is_none());
}
