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
        Self::of_columns(&StoredContent {
            symbol: row.symbol.clone(),
            side: row.side,
            order_type: row.order_type,
            time_in_force: row.time_in_force,
            flags: row.flags,
            source: row.source,
            price_atoms: row.price_atoms,
            quantity_atoms: row.quantity_atoms,
        })
    }

    fn of_columns(row: &StoredContent) -> Option<Self> {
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

/// The order columns that make up [`OrderContent`].
#[derive(sqlx::FromRow)]
struct StoredContent {
    symbol: String,
    side: i16,
    order_type: i16,
    time_in_force: i16,
    flags: i16,
    source: i16,
    price_atoms: Option<i64>,
    quantity_atoms: i64,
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

    /// Boot preload: records an order older than every one recorded so
    /// far (rows arrive newest first). Past capacity the order is left out
    /// and the map is marked evicted, so a miss is checked in PG.
    fn admit_older(&mut self, user_id: i64, coid: ClientOrderId, content: OrderContent, order_id: u64) {
        let key = (user_id, coid);
        if self.by_key.contains_key(&key) {
            return;
        }
        if self.history.len() == self.capacity {
            self.evicted = true;
            return;
        }
        self.by_key.insert(key, (content, order_id));
        self.history.push_front(key);
    }
}

/// One map per order worker, filled from PG at boot: the newest orders
/// with a client order id whose user `worker_of` assigns to a worker (None
/// = not this shard's user), up to `capacity` each, oldest evicted first.
/// A map is marked evicted only when more than `capacity` such orders
/// exist. Rows are streamed newest first (`idx_orders_client_order_id_id`).
pub(crate) async fn preload(
    db: &sqlx::PgPool,
    workers: usize,
    capacity: usize,
    worker_of: impl Fn(i64) -> Option<usize>,
) -> Result<Vec<Admissions>, sqlx::Error> {
    use futures::TryStreamExt;
    #[derive(sqlx::FromRow)]
    struct Row {
        id: i64,
        user_id: i64,
        client_order_id: String,
        #[sqlx(flatten)]
        content: StoredContent,
    }
    let mut maps: Vec<Admissions> = (0..workers).map(|_| Admissions::new(capacity)).collect();
    let mut rows = sqlx::query_as::<_, Row>(
        "SELECT id, user_id, client_order_id, symbol, side, order_type, time_in_force, flags, source,
                price_atoms, quantity_atoms
           FROM orders WHERE client_order_id IS NOT NULL ORDER BY id DESC",
    )
    .fetch(db);
    while let Some(row) = rows.try_next().await? {
        let Some(map) = worker_of(row.user_id).and_then(|w| maps.get_mut(w)) else {
            continue;
        };
        if map.evicted {
            continue; // full: older rows are left to the PG fallback
        }
        let (Ok(coid), Some(content)) = (ClientOrderId::parse(&row.client_order_id), OrderContent::of_columns(&row.content)) else {
            continue;
        };
        map.admit_older(row.user_id, coid, content, row.id as u64);
        if map.evicted && maps.iter().all(|m| m.evicted) {
            break; // every map is full
        }
    }
    Ok(maps)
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

    async fn try_pg() -> Option<sqlx::PgPool> {
        let url = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string());
        let pg = lightning_infra::db::create_pool_sized(&url, 2).await.ok()?;
        lightning_infra::db::run_migrations(&pg).await.ok()?;
        Some(pg)
    }

    /// After a restart the worker's map is rebuilt from PG: a repeat of a
    /// stored order is the same order, other content a duplicate, and only
    /// more stored ids than the capacity marks the map evicted.
    #[tokio::test]
    async fn preload_rebuilds_a_worker_map_from_pg() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let user: i64 = sqlx::query_scalar("INSERT INTO users (email, password_hash) VALUES ($1, 'x') RETURNING id")
            .bind(format!("preload_coid_{nanos}@lightning.test"))
            .fetch_one(&pg)
            .await
            .unwrap();
        // Two stored orders: "k" (0.01 at 50000) older, "k2" newer.
        for (offset, coid) in [(0, "k"), (1, "k2")] {
            sqlx::query(
                "INSERT INTO orders (id, user_id, symbol, side, order_type, time_in_force, source, status,
                                     price_atoms, quantity_atoms, client_order_id)
                 VALUES ($1, $2, 'BTC_USDT', 1, 1, 1, 2, 2, 5000000000000, 1000000, $3)",
            )
            .bind(970_000_000_000 + 2 * user + offset)
            .bind(user)
            .bind(coid)
            .execute(&pg)
            .await
            .unwrap();
        }
        let only = |uid: i64| (uid == user).then_some(1);
        let maps = preload(&pg, 2, 2, only).await.unwrap();
        assert_eq!(maps.len(), 2);
        let (k, map) = (ClientOrderId::parse("k").unwrap(), &maps[1]);
        assert!(!map.evicted);
        assert_eq!(map.seen(user, k, &OrderContent::of("BTC_USDT", &checked("0.01"))), Seen::Same((970_000_000_000 + 2 * user) as u64));
        assert_eq!(map.seen(user, k, &OrderContent::of("BTC_USDT", &checked("0.02"))), Seen::Different);
        assert_eq!(maps[0].seen(user, k, &OrderContent::of("BTC_USDT", &checked("0.01"))), Seen::New, "another worker's user");

        // Capacity 1: the newest is kept, the older one marks the map evicted.
        let maps = preload(&pg, 2, 1, only).await.unwrap();
        assert!(maps[1].evicted);
        assert_eq!(maps[1].seen(user, k, &OrderContent::of("BTC_USDT", &checked("0.01"))), Seen::New);
        let k2 = ClientOrderId::parse("k2").unwrap();
        assert!(matches!(maps[1].seen(user, k2, &OrderContent::of("BTC_USDT", &checked("0.01"))), Seen::Same(_)));
    }
}
