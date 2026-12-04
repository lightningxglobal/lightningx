use super::*;

// ── Quote state machine ───────────────────────────────────────────────────────
//
// Current design: full cancel-all → full place-all per cycle. Only one batch
// is in flight at any moment (Cancelling or Placing). Binance updates that
// arrive mid-cycle just overwrite `next_targets` and are merged on the next
// cycle, so the effective follow rate is capped at 1 / cycle_time ≈ 7-10 Hz —
// good enough to mirror Binance's 10 Hz @depth20@100ms but not better.
//
// TODO: incremental order updates. Diff the current book against the new
// Binance snapshot per level (price + qty), then send only:
//   * cancel for levels whose price disappeared / shifted
//   * new place for levels whose price is now in-band but wasn't before
//   * (engine doesn't support edit-in-place, so a qty-only change is still
//     cancel+place at the same price)
// Expected wins:
//   * Burst < 40 cancels + < 40 places per cycle; typical steady-state is
//     only 1-3 levels move per Binance tick, so ~5-10x less Aeron traffic.
//   * Cycle time shrinks from "wait for all 40 cancels" down to "wait for
//     just the levels we touched", which lifts the follow-rate ceiling
//     toward the full 10 Hz Binance cadence even on a slow link.
// Cost:
//   * Need a per-cycle diff routine over (price, qty) tuples on both sides.
//   * State machine becomes (price → in-flight-cancel-id) and
//     (price → in-flight-place-coid) maps instead of two HashSets, plus
//     careful handling of fills during a partial-cycle (an OPEN may arrive
//     after we already decided to cancel that level on the next tick).
//   * Risk of the local book drifting from the engine's book if any single
//     incremental cancel or place is silently dropped — current full-cycle
//     design self-heals every cycle.
// Worth doing only if we ever raise the follow-rate target above ~10 Hz or
// reduce wire/CPU traffic becomes a goal.

pub(super) enum QuoteState {
    Idle,
    /// Cancel requests sent; waiting for all CANCELED acks before placing.
    Cancelling {
        to_confirm: HashSet<i64>,
        next_targets: Vec<TargetLevel>,
        started_at: std::time::Instant,
    },
    /// New batch sent; tracking individual OPEN (ACCEPTED) events per client_order_id.
    /// Binance depth events that arrive while placing are ignored — the next depth
    /// after transitioning back to Idle will trigger a fresh re-quote unconditionally.
    Placing {
        /// client_order_id → (side, price, qty) for each unconfirmed order.
        awaiting: HashMap<String, (&'static str, f64, f64)>,
    },
}

// ── Exchange WS message handler ───────────────────────────────────────────────

/// Called when an order is definitively gone (CANCELED/FILLED/REJECTED).
/// Removes it from the Cancelling to_confirm set; when the set empties, places next batch.
pub(super) fn confirm_cancel(
    order_id: i64,
    state: &mut QuoteState,
    book: &mut QuoteBook,
    cfg: &'static SymbolConfig,
    order_counter: &mut u64,
) -> Option<String> {
    let done = if let QuoteState::Cancelling { to_confirm, .. } = state {
        to_confirm.remove(&order_id);
        to_confirm.is_empty()
    } else {
        false
    };
    if !done {
        return None;
    }
    let targets = match std::mem::replace(state, QuoteState::Idle) {
        QuoteState::Cancelling { next_targets, .. } => next_targets,
        _ => return None,
    };
    if targets.is_empty() {
        return None;
    }
    trigger_requote(targets, book, state, cfg, order_counter)
}

/// Returns `(continue, message_to_send)`.  `continue=false` drops the connection.
pub(super) fn on_exch_msg(
    text: &str,
    book: &mut QuoteBook,
    inv: &mut Inventory,
    balance: &mut HashMap<String, f64>,
    state: &mut QuoteState,
    cfg: &'static SymbolConfig,
    order_counter: &mut u64,
) -> (bool, Option<String>) {
    let v: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(_) => return (true, None),
    };
    let msg_type = match v.get("type").and_then(|t| t.as_str()) {
        Some(t) => t,
        None => return (true, None),
    };
    match msg_type {
        "order_update" => {
            let status = match v.get("status").and_then(|s| s.as_str()) {
                Some(s) => s,
                None => {
                    warn!("[{}] order_update missing status", cfg.symbol);
                    return (true, None);
                }
            };
            let order_id = match v.get("order_id").and_then(|i| i.as_i64()) {
                Some(id) => id,
                None => {
                    warn!("[{}] order_update missing order_id", cfg.symbol);
                    return (true, None);
                }
            };
            let client_order_id = v
                .get("client_order_id")
                .and_then(|c| c.as_str())
                .map(|s| s.to_owned());
            match status {
                "OPEN" => {
                    // ACCEPTED: move from awaiting → active book.
                    let coid = match client_order_id {
                        Some(c) => c,
                        None => {
                            warn!(
                                "[{}] OPEN missing client_order_id for order {}",
                                cfg.symbol, order_id
                            );
                            return (true, None);
                        }
                    };
                    if let QuoteState::Placing { awaiting } = state {
                        if let Some((side, price, qty)) = awaiting.remove(&coid) {
                            if side == "buy" {
                                book.bids.push(Quote {
                                    order_id,
                                    side: "buy",
                                    price,
                                    qty,
                                    filled: 0.0,
                                });
                                book.bids.sort_by(|a, b| b.price.total_cmp(&a.price));
                            } else {
                                book.asks.push(Quote {
                                    order_id,
                                    side: "sell",
                                    price,
                                    qty,
                                    filled: 0.0,
                                });
                                book.asks.sort_by(|a, b| a.price.total_cmp(&b.price));
                            }
                        }
                        if awaiting.is_empty() {
                            *state = QuoteState::Idle;
                            info!(
                                "[{}] all quotes active: {}b {}a",
                                cfg.symbol,
                                book.bids.len(),
                                book.asks.len()
                            );
                        }
                    }
                    (true, None)
                }
                "PARTIALLY_FILLED" => {
                    // Server does not send `side` — look it up from the book (order must be there).
                    let side_str = match book
                        .bids
                        .iter()
                        .find(|q| q.order_id == order_id)
                        .map(|q| q.side)
                        .or_else(|| {
                            book.asks
                                .iter()
                                .find(|q| q.order_id == order_id)
                                .map(|q| q.side)
                        }) {
                        Some(s) => s,
                        None => {
                            // Same shared-user_id situation as FILLED — see comment there.
                            tracing::debug!(
                                "[{}] PARTIALLY_FILLED order {} not in book — likely another connection's order",
                                cfg.symbol,
                                order_id
                            );
                            return (true, None);
                        }
                    };
                    let filled_qty = match v.get("filled_qty").and_then(|f| f.as_f64()) {
                        Some(f) => f,
                        None => {
                            warn!(
                                "[{}] PARTIALLY_FILLED missing filled_qty for order {}",
                                cfg.symbol, order_id
                            );
                            return (true, None);
                        }
                    };
                    let avg_price = match v.get("avg_price").and_then(|p| p.as_f64()) {
                        Some(p) => p,
                        None => {
                            warn!(
                                "[{}] PARTIALLY_FILLED missing avg_price for order {}",
                                cfg.symbol, order_id
                            );
                            return (true, None);
                        }
                    };
                    inv.apply_fill(order_id, side_str, avg_price, filled_qty, false);
                    if let Some(q) = book.find_mut(order_id) {
                        q.filled = filled_qty;
                    }
                    (true, None)
                }
                "FILLED" => {
                    // Server does not send `side` — look up from book, then awaiting (immediate fill).
                    let side_str = book
                        .bids
                        .iter()
                        .find(|q| q.order_id == order_id)
                        .map(|q| q.side)
                        .or_else(|| {
                            book.asks
                                .iter()
                                .find(|q| q.order_id == order_id)
                                .map(|q| q.side)
                        })
                        .or_else(|| {
                            if let QuoteState::Placing { awaiting } = state {
                                client_order_id
                                    .as_deref()
                                    .and_then(|coid| awaiting.get(coid))
                                    .map(|(side, _, _)| *side)
                            } else {
                                None
                            }
                        });
                    let side_str = match side_str {
                        Some(s) => s,
                        None => {
                            // Not ours — most commonly trade-bot's REST market
                            // orders (same user_id=16 as MM, so desk-server
                            // fans every fill out to this WS channel). Correct
                            // behaviour: don't touch inv; just drop. Logging
                            // at debug to keep ops dashboards clean.
                            tracing::debug!(
                                "[{}] FILLED order {} unknown (not in book or awaiting) — likely another connection's order on shared user_id",
                                cfg.symbol,
                                order_id
                            );
                            return (true, None);
                        }
                    };
                    let filled_qty = match v.get("filled_qty").and_then(|f| f.as_f64()) {
                        Some(f) => f,
                        None => {
                            warn!(
                                "[{}] FILLED missing filled_qty for order {}",
                                cfg.symbol, order_id
                            );
                            return (true, None);
                        }
                    };
                    let avg_price = match v.get("avg_price").and_then(|p| p.as_f64()) {
                        Some(p) => p,
                        None => {
                            warn!(
                                "[{}] FILLED missing avg_price for order {}",
                                cfg.symbol, order_id
                            );
                            return (true, None);
                        }
                    };
                    inv.apply_fill(order_id, side_str, avg_price, filled_qty, true);
                    // Remove from awaiting if this order filled before we saw its OPEN ack.
                    let placing_done = if let QuoteState::Placing { awaiting } = state {
                        if let Some(coid) = &client_order_id {
                            awaiting.remove(coid);
                        }
                        awaiting.is_empty()
                    } else {
                        false
                    };
                    book.remove(order_id);
                    if placing_done {
                        // All pending acks resolved — go Idle; next depth will re-evaluate.
                        *state = QuoteState::Idle;
                        return (true, None);
                    }
                    // Filled while cancel was in flight — counts as a cancel confirmation.
                    (
                        true,
                        confirm_cancel(order_id, state, book, cfg, order_counter),
                    )
                }
                "CANCELED" => {
                    book.remove(order_id);
                    inv.order_fill_tracker.remove(&order_id);
                    (
                        true,
                        confirm_cancel(order_id, state, book, cfg, order_counter),
                    )
                }
                "REJECTED" => {
                    warn!("[{}] order {} REJECTED", cfg.symbol, order_id);
                    book.remove(order_id);
                    inv.order_fill_tracker.remove(&order_id);
                    // New-order rejected: remove from awaiting, check if entire batch is resolved.
                    let placing_done = if let QuoteState::Placing { awaiting } = state {
                        if let Some(coid) = &client_order_id {
                            awaiting.remove(coid);
                        }
                        awaiting.is_empty()
                    } else {
                        false
                    };
                    if placing_done {
                        *state = QuoteState::Idle;
                        return (true, None);
                    }
                    // Cancel-REJECTED (order_id may be 0 on engine restart) — try confirm anyway.
                    (
                        true,
                        confirm_cancel(order_id, state, book, cfg, order_counter),
                    )
                }
                _ => (true, None),
            }
        }
        "orders_placed" => {
            // Drain per-order rejections from the Placing awaiting map.
            // Accepted orders will later arrive as individual OPEN (order_update) events.
            let results = match v.get("results").and_then(|r| r.as_array()) {
                Some(r) => r,
                None => return (true, None),
            };
            let placing_done = if let QuoteState::Placing { awaiting } = state {
                for result in results {
                    let accepted = match result.get("accepted").and_then(|a| a.as_bool()) {
                        Some(b) => b,
                        None => continue,
                    };
                    if !accepted {
                        if let Some(coid) = result.get("client_order_id").and_then(|c| c.as_str()) {
                            if awaiting.remove(coid).is_some() {
                                let reason = match result.get("reason").and_then(|r| r.as_str()) {
                                    Some(r) => r,
                                    None => "unknown",
                                };
                                warn!(
                                    "[{}] order coid={} rejected at placement: {}",
                                    cfg.symbol, coid, reason
                                );
                            }
                        }
                    }
                }
                awaiting.is_empty()
            } else {
                false
            };
            if placing_done {
                // Every order in the batch was rejected — go Idle; next depth event re-evaluates.
                *state = QuoteState::Idle;
                warn!(
                    "[{}] entire placement batch rejected, going idle",
                    cfg.symbol
                );
            }
            (true, None)
        }
        "balance_update" => {
            let asset = match v.get("asset").and_then(|a| a.as_str()) {
                Some(a) => a.to_owned(),
                None => {
                    warn!("[{}] balance_update missing asset", cfg.symbol);
                    return (true, None);
                }
            };
            let available = match v.get("available").and_then(|a| a.as_f64()) {
                Some(a) => a,
                None => {
                    warn!("[{}] balance_update missing available", cfg.symbol);
                    return (true, None);
                }
            };
            balance.insert(asset, available);
            (true, None)
        }
        "auth_error" => {
            match v.get("message").and_then(|m| m.as_str()) {
                Some(msg) => warn!("[{}] WS auth failed: {msg} — reconnecting", cfg.symbol),
                None => warn!("[{}] WS auth failed — reconnecting", cfg.symbol),
            }
            (false, None)
        }
        _ => (true, None),
    }
}

// ── Binance depth handler ─────────────────────────────────────────────────────

pub(super) fn on_binance_depth(
    text: &str,
    book: &mut QuoteBook,
    inv: &mut Inventory,
    balance: &HashMap<String, f64>,
    state: &mut QuoteState,
    cfg: &'static SymbolConfig,
    order_counter: &mut u64,
) -> Option<String> {
    let new_targets = match parse_depth_snapshot(text) {
        Some(t) => t,
        None => return None,
    };
    match state {
        QuoteState::Idle => {
            // Mirror Binance depth verbatim: every level's price AND qty is
            // forwarded as-is. This MM exists to exercise the matching system
            // with realistic flow, not to make money — so no spread, no skew,
            // no qty munging. Position limit is the only safety wired here.
            let (base_asset, quote_asset) = match cfg.symbol.split_once('_') {
                Some(parts) => parts,
                None => {
                    warn!("[{}] invalid symbol format", cfg.symbol);
                    return None;
                }
            };
            let first = match new_targets.first() {
                Some(t) => t,
                None => return None,
            };
            let mid = (first.bid_price + first.ask_price) / 2.0;
            // No threshold filtering — tracking Binance verbatim means every
            // depth tick is a meaningful change (price OR qty per level, all
            // ten levels). The cycle is naturally rate-limited by MM's own
            // cancel-replace round-trip (subsequent depth ticks land in
            // Cancelling/Placing arms and become next_targets).
            if inv.position >= cfg.max_position || inv.position <= -cfg.max_position {
                warn!(
                    "[{}] pos={:+.4} hit limit, cancelling all",
                    cfg.symbol, inv.position
                );
                return trigger_requote(vec![], book, state, cfg, order_counter);
            }
            let avail_base = match balance.get(base_asset) {
                Some(v) => format!("{v:.4}"),
                None => "?".to_string(),
            };
            let avail_quote = match balance.get(quote_asset) {
                Some(v) => format!("{v:.2}"),
                None => "?".to_string(),
            };
            info!(
                "[{}] bid={:.1} ask={:.1}  pos={:+.4}  rpnl={:+.2}  upnl={:+.2}  book={}b/{}a  avail={}{}/{}{} → re-quote",
                cfg.symbol,
                first.bid_price,
                first.ask_price,
                inv.position,
                inv.realized_pnl,
                inv.unrealized_pnl(mid),
                book.bids.len(),
                book.asks.len(),
                avail_base,
                base_asset,
                avail_quote,
                quote_asset,
            );
            trigger_requote(new_targets, book, state, cfg, order_counter)
        }
        QuoteState::Cancelling { .. } => {
            // Refresh next_targets with the latest Binance snapshot while waiting
            // for cancel acks. Respect position limit by clearing targets so
            // confirm_cancel falls through to Idle without re-quoting.
            let fresh = if inv.position >= cfg.max_position || inv.position <= -cfg.max_position {
                vec![]
            } else {
                new_targets.clone()
            };
            let timed_out = if let QuoteState::Cancelling {
                next_targets,
                started_at,
                to_confirm,
            } = state
            {
                *next_targets = fresh;
                if started_at.elapsed() >= CANCEL_TIMEOUT {
                    warn!(
                        "[{}] cancel timeout ({} pending), forcing place",
                        cfg.symbol,
                        to_confirm.len()
                    );
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if timed_out {
                let targets = match std::mem::replace(state, QuoteState::Idle) {
                    QuoteState::Cancelling { next_targets, .. } => next_targets,
                    _ => return None,
                };
                if targets.is_empty() {
                    return None;
                }
                trigger_requote(targets, book, state, cfg, order_counter)
            } else {
                None
            }
        }
        QuoteState::Placing { .. } => {
            // Batch in flight — ignore; next depth after transitioning to Idle will re-evaluate.
            None
        }
    }
}

/// Returns the WS message to send (cancel batch or place batch), or None if nothing to do.
/// Empty `targets` means cancel-all without subsequent re-quote (position limit hit).
pub(super) fn trigger_requote(
    targets: Vec<TargetLevel>,
    book: &mut QuoteBook,
    state: &mut QuoteState,
    cfg: &'static SymbolConfig,
    order_counter: &mut u64,
) -> Option<String> {
    let ids = book.all_ids();
    if ids.is_empty() {
        if targets.is_empty() {
            *state = QuoteState::Idle;
            return None;
        }
        let (msg, awaiting) = make_place_msg(cfg.symbol, &targets, order_counter);
        *state = QuoteState::Placing { awaiting };
        Some(msg)
    } else {
        *state = QuoteState::Cancelling {
            to_confirm: ids.iter().cloned().collect(),
            next_targets: targets,
            started_at: std::time::Instant::now(),
        };
        Some(make_cancel_msg(&ids))
    }
}

// ── Inventory ─────────────────────────────────────────────────────────────────

#[derive(Default)]
pub(super) struct Inventory {
    /// Net position in base currency: positive = long, negative = short.
    pub(super) position: f64,
    /// Cumulative realized P&L in quote currency.
    pub(super) realized_pnl: f64,
    /// Weighted average cost of current long inventory (for PnL calculation).
    pub(super) avg_cost: f64,
    /// Per-order cumulative fill tracker: order_id → total_filled so far.
    /// Needed to compute incremental fill from cumulative order_update values.
    pub(super) order_fill_tracker: HashMap<i64, f64>,
}

impl Inventory {
    /// Apply an incremental fill event and update position + PnL.
    pub(super) fn apply_fill(
        &mut self,
        order_id: i64,
        side: &str,
        fill_price: f64,
        cumulative_filled: f64,
        is_final: bool,
    ) {
        let prev = self
            .order_fill_tracker
            .get(&order_id)
            .copied()
            .unwrap_or(0.0);
        let delta = (cumulative_filled - prev).max(0.0);
        if delta <= 1e-10 {
            return;
        }

        match side {
            "buy" => {
                // Update average cost using running weighted average.
                let total = self.position + delta;
                if total > 0.0 {
                    self.avg_cost = (self.avg_cost * self.position + fill_price * delta) / total;
                }
                self.position += delta;
            }
            "sell" => {
                let realized = delta * (fill_price - self.avg_cost);
                self.realized_pnl += realized;
                self.position -= delta;
                // If position flipped to short, reset avg_cost.
                if self.position < 0.0 {
                    self.avg_cost = fill_price;
                }
            }
            _ => {}
        }

        if is_final {
            self.order_fill_tracker.remove(&order_id);
        } else {
            self.order_fill_tracker.insert(order_id, cumulative_filled);
        }
    }

    pub(super) fn unrealized_pnl(&self, current_price: f64) -> f64 {
        if self.position > 0.0 {
            self.position * (current_price - self.avg_cost)
        } else if self.position < 0.0 {
            self.position.abs() * (self.avg_cost - current_price)
        } else {
            0.0
        }
    }
}

// ── Active quote book ─────────────────────────────────────────────────────────

pub(super) struct Quote {
    pub(super) order_id: i64,
    pub(super) side: &'static str,
    pub(super) price: f64,
    #[allow(dead_code)]
    pub(super) qty: f64,
    /// Filled quantity so far (updated from PartialFill events).
    pub(super) filled: f64,
}

#[derive(Default)]
pub(super) struct QuoteBook {
    pub(super) bids: Vec<Quote>,
    pub(super) asks: Vec<Quote>,
}

impl QuoteBook {
    pub(super) fn all_ids(&self) -> Vec<i64> {
        self.bids
            .iter()
            .chain(self.asks.iter())
            .map(|q| q.order_id)
            .collect()
    }

    pub(super) fn remove(&mut self, order_id: i64) {
        self.bids.retain(|q| q.order_id != order_id);
        self.asks.retain(|q| q.order_id != order_id);
    }

    pub(super) fn is_empty(&self) -> bool {
        self.bids.is_empty() && self.asks.is_empty()
    }

    pub(super) fn find_mut(&mut self, order_id: i64) -> Option<&mut Quote> {
        self.bids
            .iter_mut()
            .chain(self.asks.iter_mut())
            .find(|q| q.order_id == order_id)
    }
}
