//! PG-seeded boot: the stored live orders as they are. Nothing here writes
//! PG; an order that cannot rest is closed through the engine's normal
//! CANCELED update (see `matching::publish_boot_closes`), and a crossed
//! book halts its symbol instead of changing any order.

use crate::resting_price_atoms;
use lightning_domain::money::AmountAtoms;
use lightning_domain::symbol_rules::SymbolRules;
use lightning_domain::user::models::DbOrder;
use lightning_matching_core::engine::MatchingEngine;
use lightning_matching_core::order::{Order, Side, TimeInForce};
use lightning_model::OrderStatus;
use std::collections::HashMap;

/// The response stream recorded for an order seeded from PG: none is
/// stored, so a cancel of it is answered on the cancel request's own stream
/// (the requesting OMS shard), see `matching::cancel_reply_route`. Real
/// streams start at ORDER_UPDATE_STREAM_BASE.
pub(crate) const NO_STREAM: i32 = 0;

/// A stored order the boot closes with a CANCELED update (admin_canceled).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BootClose {
    pub(crate) order_id: u64,
    pub(crate) user_id: u64,
    /// The stored quantity not yet filled: the update's canceled quantity.
    pub(crate) remaining_qty: f64,
}

/// What the PG-seeded boot does with one stored live order.
#[derive(Debug)]
pub(crate) enum Restore {
    /// Rests in its symbol's book.
    Seed(Order),
    /// This engine's symbol, but it can never rest here: closed with a
    /// CANCELED update, for the logged reason.
    Close(&'static str),
    /// Pending (status 1) and restable: the engine may never have received
    /// it. Interim until the DR phase (see `classify`). Not
    /// seeded, not closed, not re-sent: it stays pending and the OMS keeps
    /// its margin until the user cancels it.
    Pending,
    /// No symbol rules: no engine of this build serves it (and the OMS
    /// refuses to boot on it), so no update can close it. Logged only.
    Unlisted,
    /// A listed symbol another engine serves.
    Elsewhere,
    /// Nothing left to rest.
    NothingLeft,
}

/// The boot's decision for `order`; `serves` = this engine has a book for
/// its symbol.
pub(crate) fn classify(order: &DbOrder, serves: bool) -> Restore {
    let Some(rules) = SymbolRules::try_for_symbol(&order.symbol) else {
        return Restore::Unlisted;
    };
    if !serves {
        return Restore::Elsewhere;
    }
    // First: a row with nothing left gets no close (a CANCELED of quantity
    // 0 would release nothing and, in desk mode, reach no desk).
    let remaining_atoms = order.quantity_atoms - order.filled_atoms;
    if remaining_atoms <= 0 {
        return Restore::NothingLeft;
    }
    // Ruling 2 covers every live row that can never rest, pending ones
    // included: an order in flight at a crash that can never rest will
    // never be put on the book, so it is closed whatever its status.
    let Some(price_atoms) = resting_price_atoms(order) else {
        return Restore::Close("never rests: market, IOC, FOK or no price");
    };
    // Ruling 5 covers only restable pending rows (limit GTC / post-only
    // with a price).
    // Interim (owner ruling 2026-12-06): pending rows stay off the book
    // until DR reconciliation can prove whether the engine received them;
    // revisit in the DR phase.
    if order.status == i16::from(OrderStatus::Pending.code()) {
        return Restore::Pending;
    }
    let Some(side) = u8::try_from(order.side).ok().and_then(Side::from_code) else {
        return Restore::Close("unknown side code");
    };
    let Ok(price_ticks) = rules.price_atoms_to_ticks(AmountAtoms::from_atoms(price_atoms)) else {
        return Restore::Close("price off the tick grid");
    };
    let Ok(quantity_lots) = rules.quantity_atoms_to_lots(AmountAtoms::from_atoms(remaining_atoms))
    else {
        return Restore::Close("quantity off the lot grid");
    };
    Restore::Seed(Order::new(
        order.id as u64,
        side,
        price_ticks,
        quantity_lots,
        TimeInForce::GTC,
        0,
    ))
}

/// What seeding the books found besides the seeded orders.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct SeedOutcome {
    pub(crate) restored: usize,
    pub(crate) pending: usize,
    pub(crate) unlisted: usize,
    /// Per symbol, the orders to close with a CANCELED update.
    pub(crate) closes: HashMap<String, Vec<BootClose>>,
}

/// Seeds `engines` with the stored live `rows` (status 1, 2, 3), recording
/// each seeded order's owner in `uid_maps` (stream [`NO_STREAM`]), and logs every row it does not
/// seed (one line per order).
pub(crate) fn seed_books(
    rows: &[DbOrder],
    engines: &mut HashMap<String, MatchingEngine>,
    uid_maps: &mut HashMap<String, HashMap<u64, (u64, i32)>>,
) -> SeedOutcome {
    let m_pending = lightning_infra::metrics::counter("engine_boot_pending_orders_total");
    let mut outcome = SeedOutcome::default();
    for row in rows {
        let (order_id, user_id, symbol) = (row.id, row.user_id, row.symbol.as_str());
        match classify(row, engines.contains_key(symbol)) {
            Restore::Seed(order) => {
                let engine = engines
                    .get_mut(symbol)
                    .expect("classify seeds only served symbols");
                match engine.add_to_book(order) {
                    Ok(_) => {
                        uid_maps
                            .entry(row.symbol.clone())
                            .or_default()
                            .insert(order.id, (user_id as u64, NO_STREAM));
                        outcome.restored += 1;
                    }
                    Err(error) => tracing::warn!(
                        order_id,
                        user_id,
                        symbol,
                        "stored order not seeded: the book refused it ({error:?}); left as is"
                    ),
                }
            }
            Restore::Close(why) => {
                tracing::warn!(
                    order_id,
                    user_id,
                    symbol,
                    "boot closes stored order canceled (admin_canceled): {why}"
                );
                outcome
                    .closes
                    .entry(row.symbol.clone())
                    .or_default()
                    .push(BootClose {
                        order_id: order_id as u64,
                        user_id: user_id as u64,
                        remaining_qty: AmountAtoms::from_atoms(
                            (row.quantity_atoms - row.filled_atoms).max(0),
                        )
                        .to_f64(),
                    });
            }
            Restore::Pending => {
                m_pending.inc();
                outcome.pending += 1;
                tracing::warn!(
                    order_id,
                    user_id,
                    symbol,
                    "stored order left pending: not seeded, not closed; the user cancels it"
                );
            }
            Restore::Unlisted => {
                outcome.unlisted += 1;
                tracing::warn!(
                    order_id,
                    user_id,
                    symbol,
                    "stored order skipped: symbol not listed, no engine serves it"
                );
            }
            Restore::NothingLeft => {
                tracing::warn!(
                    order_id,
                    user_id,
                    symbol,
                    "stored live order has nothing left to fill: not seeded, left as is"
                );
            }
            Restore::Elsewhere => {}
        }
    }
    outcome
}

/// A book whose best bid is at or above its best ask after the seed.
#[derive(Debug, PartialEq)]
pub(crate) struct CrossedBook {
    pub(crate) best_bid_ticks: i64,
    pub(crate) best_ask_ticks: i64,
    /// The resting orders on the wrong side of the other side's best price,
    /// ascending.
    pub(crate) order_ids: Vec<u64>,
}

/// `Some` when `engine`'s seeded book is crossed.
pub(crate) fn crossed_book(engine: &MatchingEngine) -> Option<CrossedBook> {
    let best_bid_ticks = engine.best_price_ticks(true)?;
    let best_ask_ticks = engine.best_price_ticks(false)?;
    if best_bid_ticks < best_ask_ticks {
        return None;
    }
    let mut order_ids: Vec<u64> = engine
        .snapshot_resting()
        .orders
        .iter()
        .filter(|o| match o.side {
            Side::Buy => o.price_ticks >= best_ask_ticks,
            Side::Sell => o.price_ticks <= best_bid_ticks,
        })
        .map(|o| o.id)
        .collect();
    order_ids.sort_unstable();
    Some(CrossedBook {
        best_bid_ticks,
        best_ask_ticks,
        order_ids,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_matching_core::engine::PoolConfig;

    const PRICE: i64 = 5_000_000_000_000; // 50,000 BTC_USDT
    const QTY: i64 = 1_000_000; // 0.01

    fn row(
        id: i64,
        symbol: &str,
        status: i16,
        order_type: i16,
        time_in_force: i16,
        side: i16,
        price: Option<i64>,
    ) -> DbOrder {
        let now = sqlx::types::chrono::Utc::now();
        DbOrder {
            id,
            user_id: 7,
            trading_account_no: 0,
            symbol: symbol.into(),
            side,
            order_type,
            time_in_force,
            flags: 0,
            source: 1,
            price_atoms: price,
            quantity_atoms: QTY,
            filled_atoms: 0,
            trigger_price_atoms: None,
            trigger_direction: None,
            parent_order_id: None,
            status,
            reason: None,
            client_order_id: None,
            created_at: now,
            updated_at: now,
        }
    }

    fn gtc(id: i64, status: i16) -> DbOrder {
        row(id, "BTC_USDT", status, 1, 1, 1, Some(PRICE))
    }

    /// Rulings 2, 4, 5: what the boot does with each kind of stored row.
    #[test]
    fn classify_seeds_closes_or_leaves_each_stored_row() {
        let close = |r: &DbOrder| match classify(r, true) {
            Restore::Close(why) => why,
            other => panic!("{other:?}"),
        };
        assert!(
            matches!(classify(&gtc(1, 2), true), Restore::Seed(o) if o.id == 1 && o.side == Side::Buy)
        );
        assert!(
            matches!(classify(&gtc(1, 3), true), Restore::Seed(_)),
            "partially filled"
        );
        assert!(
            matches!(
                classify(&row(1, "BTC_USDT", 2, 1, 4, 2, Some(PRICE)), true),
                Restore::Seed(_)
            ),
            "post-only"
        );
        // Ruling 5: a restable pending row is neither seeded nor closed.
        assert!(matches!(classify(&gtc(1, 1), true), Restore::Pending));
        assert!(
            matches!(
                classify(&row(1, "BTC_USDT", 1, 1, 4, 1, Some(PRICE)), true),
                Restore::Pending
            ),
            "post-only"
        );
        // Ruling 2: a pending row that can never rest is closed.
        assert!(
            close(&row(1, "BTC_USDT", 1, 2, 2, 1, None)).contains("market"),
            "pending market"
        );
        assert!(
            close(&row(1, "BTC_USDT", 1, 1, 2, 1, Some(PRICE))).contains("IOC"),
            "pending IOC"
        );
        // Ruling 2: open rows that can never rest.
        assert!(close(&row(1, "BTC_USDT", 2, 2, 2, 1, None)).contains("market"));
        assert!(close(&row(1, "BTC_USDT", 3, 1, 2, 1, Some(PRICE))).contains("IOC"));
        assert!(close(&row(1, "BTC_USDT", 2, 1, 3, 1, Some(PRICE))).contains("FOK"));
        assert!(close(&row(1, "BTC_USDT", 2, 1, 1, 1, None)).contains("no price"));
        // Ruling 4: limit rows the seed cannot place.
        assert_eq!(
            close(&row(1, "BTC_USDT", 2, 1, 1, 9, Some(PRICE))),
            "unknown side code"
        );
        assert_eq!(
            close(&row(1, "BTC_USDT", 2, 1, 1, 1, Some(PRICE + 1))),
            "price off the tick grid"
        );
        let mut odd_lot = gtc(1, 2);
        odd_lot.quantity_atoms = QTY + 1;
        assert_eq!(close(&odd_lot), "quantity off the lot grid");
        assert!(matches!(
            classify(&row(1, "ZZZ_USDT", 2, 1, 1, 1, Some(PRICE)), false),
            Restore::Unlisted
        ));
        // Not this engine's, or nothing left.
        assert!(matches!(classify(&gtc(1, 2), false), Restore::Elsewhere));
        assert!(matches!(
            classify(&row(1, "BTC_USDT", 2, 2, 2, 1, None), false),
            Restore::Elsewhere
        ));
        let mut done = gtc(1, 3);
        done.filled_atoms = QTY;
        assert!(matches!(classify(&done, true), Restore::NothingLeft));
        let mut done_ioc = row(1, "BTC_USDT", 3, 1, 2, 1, Some(PRICE));
        done_ioc.filled_atoms = QTY;
        assert!(
            matches!(classify(&done_ioc, true), Restore::NothingLeft),
            "no close of quantity 0"
        );
    }

    /// Seeding rests the restable rows with their owner recorded, counts
    /// pending and unlisted rows, and collects this engine's closes per
    /// symbol, in row order.
    #[test]
    fn seed_books_rests_counts_and_collects_closes() {
        let rows = [
            gtc(1, 2),
            gtc(2, 1),
            row(3, "BTC_USDT", 2, 2, 2, 1, None),
            row(4, "BTC_USDT", 2, 1, 1, 9, Some(PRICE)),
            row(5, "ZZZ_USDT", 2, 1, 1, 1, Some(PRICE)),
            row(6, "ETH_USDT", 2, 2, 2, 1, None),
        ];
        let mut engines: HashMap<String, MatchingEngine> = [(
            "BTC_USDT".to_string(),
            MatchingEngine::new(PoolConfig::default()).unwrap(),
        )]
        .into();
        let mut uid_maps = HashMap::new();
        let outcome = seed_books(&rows, &mut engines, &mut uid_maps);
        let close = |order_id| BootClose {
            order_id,
            user_id: 7,
            remaining_qty: 0.01,
        };
        assert_eq!(
            outcome,
            SeedOutcome {
                restored: 1,
                pending: 1,
                unlisted: 1,
                closes: HashMap::from([("BTC_USDT".to_string(), vec![close(3), close(4)])]),
            }
        );
        assert!(engines["BTC_USDT"].contains_order(1));
        assert!(
            !engines["BTC_USDT"].contains_order(2),
            "pending is not seeded"
        );
        assert_eq!(uid_maps["BTC_USDT"], HashMap::from([(1, (7, NO_STREAM))]));
    }

    /// Ruling 3: a crossed book is reported with its best prices and the
    /// orders on the wrong side, and left as it is; a sound book is not.
    #[test]
    fn crossed_book_names_the_crossing_orders() {
        let mut engine = MatchingEngine::new(PoolConfig::default()).unwrap();
        for order in [
            Order::new(1, Side::Buy, 90, 1, TimeInForce::GTC, 0),
            Order::new(2, Side::Sell, 110, 1, TimeInForce::GTC, 0),
        ] {
            engine.add_to_book(order).unwrap();
        }
        assert_eq!(crossed_book(&engine), None);
        for order in [
            Order::new(3, Side::Buy, 105, 1, TimeInForce::GTC, 0),
            Order::new(4, Side::Sell, 100, 1, TimeInForce::GTC, 0),
            Order::new(5, Side::Buy, 100, 1, TimeInForce::GTC, 0),
        ] {
            engine.add_to_book(order).unwrap();
        }
        assert_eq!(
            crossed_book(&engine),
            Some(CrossedBook {
                best_bid_ticks: 105,
                best_ask_ticks: 100,
                order_ids: vec![3, 4, 5]
            })
        );
        assert!(
            (1..=5).all(|id| engine.contains_order(id)),
            "no order is changed"
        );
    }
}
