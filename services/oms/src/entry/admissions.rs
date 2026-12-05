//! Client order id dedupe for a split-mode order worker (WS JSON, binary
//! and batches). Each worker owns one `Admissions`: a user's orders always
//! reach the same worker, so the map needs no lock. The single-desk WS
//! path passes none and does not dedupe.

use std::collections::{HashMap, VecDeque};

use lightning_model::{ClientOrderId, OrderTerms, OrderType, Side};
use lightning_domain::user::models::DbOrder;

use crate::entry::order_input::CheckedOrder;

/// What makes two orders with the same client order id "the same order":
/// symbol, side, terms, quantity and (limit orders) price. A market
/// order's stored price is its protective cap, so it is not compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OrderContent {
    symbol: [u8; 16],
    side: Side,
    terms: OrderTerms,
    price_atoms: Option<i64>,
    quantity_atoms: i64,
}

impl OrderContent {
    pub(crate) fn of(symbol: &str, order: &CheckedOrder) -> Self {
        Self {
            symbol: lightning_transport::pack_str16(symbol),
            side: order.side,
            terms: order.terms,
            price_atoms: order.price.filter(|_| order.terms.order_type == OrderType::Limit).map(|p| p.atoms()),
            quantity_atoms: order.qty.atoms(),
        }
    }

    /// The content of a stored order; None when its codes are unknown.
    pub(crate) fn of_row(row: &DbOrder) -> Option<Self> {
        let code = |c: i16| u8::try_from(c).ok();
        let terms = OrderTerms {
            order_type: OrderType::from_code(code(row.order_type)?)?,
            time_in_force: lightning_model::TimeInForce::from_code(code(row.time_in_force)?)?,
            flags: lightning_model::OrderFlags(code(row.flags)?),
            source: lightning_model::OrderSource::from_code(code(row.source)?)?,
        };
        Some(Self {
            symbol: lightning_transport::pack_str16(&row.symbol),
            side: Side::from_code(code(row.side)?)?,
            terms,
            price_atoms: row.price_atoms.filter(|_| terms.order_type == OrderType::Limit),
            quantity_atoms: row.quantity_atoms,
        })
    }

    /// Same order, ignoring where it came from (REST, WS).
    pub(crate) fn same_order(&self, other: &Self) -> bool {
        let strip = |c: &Self| Self { terms: OrderTerms { source: lightning_model::OrderSource::ApiWs, ..c.terms }, ..*c };
        strip(self) == strip(other)
    }
}

/// A client order id seen before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Seen {
    /// Not admitted here (or evicted).
    New,
    /// The same order: answer with this order id.
    Same(u64),
    /// Another order holds the id: duplicate_client_order_id.
    Different,
}

type Key = (i64, ClientOrderId);

/// The orders a worker admitted, by (user, client order id), up to
/// `capacity`; the oldest are evicted first. One lookup and, on admission,
/// one insert and one queue push per order. Memory: a 48-byte key and a
/// 56-byte value per map slot, and the map holds 2^20 entries in 2^21
/// slots (≈220 MB), plus 48 bytes a key in the history queue (≈50 MB):
/// about 270 MB per worker when full at 2^20.
pub(crate) struct Admissions {
    by_key: HashMap<Key, (OrderContent, u64)>,
    history: VecDeque<Key>,
    capacity: usize,
    /// Set once anything was evicted: from then on a miss is checked in PG.
    pub(crate) evicted: bool,
}

impl Admissions {
    pub(crate) fn new(capacity: usize) -> Self {
        Self { by_key: HashMap::new(), history: VecDeque::new(), capacity, evicted: false }
    }

    pub(crate) fn seen(&self, user_id: i64, coid: ClientOrderId, content: &OrderContent) -> Seen {
        match self.by_key.get(&(user_id, coid)) {
            None => Seen::New,
            Some((admitted, order_id)) if admitted.same_order(content) => Seen::Same(*order_id),
            Some(_) => Seen::Different,
        }
    }

    pub(crate) fn admit(&mut self, user_id: i64, coid: ClientOrderId, content: OrderContent, order_id: u64) {
        let key = (user_id, coid);
        if self.by_key.insert(key, (content, order_id)).is_some() {
            return; // already in the history
        }
        if self.history.len() == self.capacity {
            if let Some(oldest) = self.history.pop_front() {
                self.by_key.remove(&oldest);
            }
            self.evicted = true;
        }
        self.history.push_back(key);
    }
}

/// [`Admissions::seen`] plus, after an eviction, the PG row for a miss
/// (only then: the normal path does no database work). `Err` = PG could
/// not be read.
pub(crate) async fn seen_with_fallback(
    admissions: &Admissions,
    db: &sqlx::PgPool,
    user_id: i64,
    coid: ClientOrderId,
    content: &OrderContent,
) -> Result<Seen, sqlx::Error> {
    let seen = admissions.seen(user_id, coid, content);
    if seen != Seen::New || !admissions.evicted {
        return Ok(seen);
    }
    let row = sqlx::query_as::<_, DbOrder>("SELECT * FROM orders WHERE user_id=$1 AND client_order_id=$2")
        .bind(user_id)
        .bind(coid.as_str())
        .fetch_optional(db)
        .await?;
    Ok(match row {
        None => Seen::New,
        Some(row) if OrderContent::of_row(&row).is_some_and(|c| c.same_order(content)) => Seen::Same(row.id as u64),
        Some(_) => Seen::Different,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::order_input::{check_order, PlaceOrderInput};

    fn checked(qty: &str) -> CheckedOrder {
        let v = serde_json::json!({"client_order_id": "k", "symbol": "BTC_USDT", "side": "buy",
                                   "order_type": "limit", "price": "50000", "qty": qty});
        check_order(&PlaceOrderInput::from_json(&v), lightning_model::OrderSource::ApiWs).unwrap()
    }

    #[test]
    fn same_content_is_the_same_order_other_content_a_duplicate() {
        let coid = ClientOrderId::parse("k").unwrap();
        let mut admissions = Admissions::new(2);
        let one = OrderContent::of("BTC_USDT", &checked("0.01"));
        assert_eq!(admissions.seen(7, coid, &one), Seen::New);
        admissions.admit(7, coid, one, 42);
        assert_eq!(admissions.seen(7, coid, &one), Seen::Same(42));
        assert_eq!(admissions.seen(7, coid, &OrderContent::of("BTC_USDT", &checked("0.02"))), Seen::Different);
        assert_eq!(admissions.seen(8, coid, &one), Seen::New, "per user");
        // Capacity 2: the third admission evicts the first.
        admissions.admit(8, coid, one, 43);
        admissions.admit(9, coid, one, 44);
        assert!(admissions.evicted);
        assert_eq!(admissions.seen(7, coid, &one), Seen::New);
    }
}
