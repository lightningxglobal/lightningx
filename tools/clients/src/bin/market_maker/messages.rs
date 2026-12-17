use super::*;

// ── Exchange message types ────────────────────────────────────────────────────

#[derive(Deserialize)]
pub(super) struct DepthUpdate {
    #[serde(rename = "b")]
    pub(super) bids: Vec<[String; 2]>,
    #[serde(rename = "a")]
    pub(super) asks: Vec<[String; 2]>,
}

pub(super) fn make_cancel_msg(ids: &[i64]) -> String {
    json!({"type": "batch_cancel", "order_ids": ids}).to_string()
}

/// Process-start nanoseconds used as a session prefix on every client_order_id
/// so coids stay globally unique across MM restarts. The DB has a UNIQUE
/// constraint on (user_id, client_order_id); without this prefix, a fresh MM
/// session reusing "0", "1", "2"... silently fails to INSERT the order row,
/// which later breaks the trades FK.
pub(super) static SESSION_PREFIX: std::sync::OnceLock<String> = std::sync::OnceLock::new();

pub(super) fn session_prefix() -> &'static str {
    SESSION_PREFIX.get_or_init(|| {
        let ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("mm{}", ns)
    })
}

/// Returns the WS message string and a map of client_order_id → (side, price, qty)
/// used to correlate individual ACCEPTED ("OPEN") events back to our quotes.
pub(super) fn make_place_msg(
    symbol: &str,
    targets: &[TargetLevel],
    order_counter: &mut u64,
) -> (String, HashMap<String, (&'static str, f64, f64)>) {
    let prefix = session_prefix();
    let mut orders = Vec::with_capacity(targets.len() * 2);
    let mut awaiting: HashMap<String, (&'static str, f64, f64)> =
        HashMap::with_capacity(targets.len() * 2);
    for t in targets {
        let bid_coid = format!("{prefix}-{}", *order_counter);
        *order_counter += 1;
        let ask_coid = format!("{prefix}-{}", *order_counter);
        *order_counter += 1;
        orders.push(json!({
            "client_order_id": bid_coid,
            "symbol": symbol,
            "side": "buy",
            "order_type": "limit", "margin_mode":"cross",
            // Decimal strings only (f64 Display is the shortest exact form).
            "price": t.bid_price.to_string(),
            "qty": t.bid_qty.to_string(),
        }));
        awaiting.insert(bid_coid, ("buy", t.bid_price, t.bid_qty));
        orders.push(json!({
            "client_order_id": ask_coid,
            "symbol": symbol,
            "side": "sell",
            "order_type": "limit", "margin_mode":"cross",
            // Decimal strings only (f64 Display is the shortest exact form).
            "price": t.ask_price.to_string(),
            "qty": t.ask_qty.to_string(),
        }));
        awaiting.insert(ask_coid, ("sell", t.ask_price, t.ask_qty));
    }
    (
        json!({"type": "place_orders", "orders": orders}).to_string(),
        awaiting,
    )
}

// ── Quote computation ─────────────────────────────────────────────────────────

#[derive(Clone)]
pub(super) struct TargetLevel {
    pub(super) bid_price: f64,
    pub(super) bid_qty: f64,
    pub(super) ask_price: f64,
    pub(super) ask_qty: f64,
}

// ── Binance depth snapshot parser ────────────────────────────────────────────

/// Parse Binance `@depth10@100ms` snapshot into TargetLevels.
/// Bids are sorted descending, asks ascending — pair by index directly.
pub(super) fn parse_depth_snapshot(text: &str) -> Option<Vec<TargetLevel>> {
    let d: DepthUpdate = serde_json::from_str(text).ok()?;
    if d.bids.is_empty() || d.asks.is_empty() {
        return None;
    }
    let n = d.bids.len().min(d.asks.len());
    let mut levels = Vec::with_capacity(n);
    for i in 0..n {
        let bid_price: f64 = d.bids[i][0].parse().ok()?;
        let bid_qty: f64 = d.bids[i][1].parse().ok()?;
        let ask_price: f64 = d.asks[i][0].parse().ok()?;
        let ask_qty: f64 = d.asks[i][1].parse().ok()?;
        if bid_price <= 0.0 || ask_price <= bid_price || bid_qty <= 0.0 || ask_qty <= 0.0 {
            continue;
        }
        levels.push(TargetLevel {
            bid_price,
            bid_qty,
            ask_price,
            ask_qty,
        });
    }
    if levels.is_empty() {
        None
    } else {
        Some(levels)
    }
}
