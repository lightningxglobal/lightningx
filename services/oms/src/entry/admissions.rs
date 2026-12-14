//! Client order id dedupe for a split-mode order worker (WS JSON, binary
//! and batches). Each worker owns one `Admissions`: a user's orders always
//! reach the same worker, so the map needs no lock. The single-desk WS
//! path passes none and does not dedupe. The dedupe window is the map
//! itself: an id evicted from it (or whose REST note was lost to a full
//! inbox) is a new id. The worker never reads PG.

use std::collections::VecDeque;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use crossbeam_queue::ArrayQueue;

use lightning_model::{ClientOrderId, OrderTerms, OrderType, Side};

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
            price_atoms: order
                .price
                .filter(|_| order.terms.order_type == OrderType::Limit)
                .map(|p| p.atoms()),
            quantity_atoms: order.qty.atoms(),
        }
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
            price_atoms: row
                .price_atoms
                .filter(|_| terms.order_type == OrderType::Limit),
            quantity_atoms: row.quantity_atoms,
        })
    }

    /// Same order, ignoring where it came from (REST, WS).
    pub(crate) fn same_order(&self, other: &Self) -> bool {
        let strip = |c: &Self| Self {
            terms: OrderTerms {
                source: lightning_model::OrderSource::ApiWs,
                ..c.terms
            },
            ..*c
        };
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
    /// Not in this worker's map (never admitted here, or evicted).
    New,
    /// The same order: answer with this order id.
    Same(u64),
    /// Another order holds the id: duplicate_client_order_id.
    Different,
}

type Key = (i64, ClientOrderId);

/// A hash table of fixed size: open addressing with linear probing and
/// backward-shift deletion, so a removal leaves no tombstone and the
/// table never grows or rehashes (a std `HashMap` under FIFO churn
/// collects tombstones and rehashes: measured by the churn test). The
/// caller keeps at most half the slots full.
struct FixedMap {
    slots: Box<[Option<(Key, (OrderContent, u64))>]>,
    mask: usize,
    hasher: std::collections::hash_map::RandomState,
}

impl FixedMap {
    fn new(max_len: usize) -> Self {
        let len = max_len.max(1).saturating_mul(2).next_power_of_two();
        Self {
            slots: (0..len).map(|_| None).collect(),
            mask: len - 1,
            hasher: std::collections::hash_map::RandomState::new(),
        }
    }

    fn home(&self, key: &Key) -> usize {
        self.hasher.hash_one(key) as usize & self.mask
    }

    /// `Ok(slot)` holding `key`, or `Err(slot)`: the empty slot it would go to.
    fn find(&self, key: &Key) -> Result<usize, usize> {
        let mut i = self.home(key);
        loop {
            match &self.slots[i] {
                None => return Err(i),
                Some((k, _)) if k == key => return Ok(i),
                Some(_) => i = (i + 1) & self.mask,
            }
        }
    }

    fn get(&self, key: &Key) -> Option<&(OrderContent, u64)> {
        self.find(key)
            .ok()
            .and_then(|i| self.slots[i].as_ref().map(|(_, v)| v))
    }

    fn insert(&mut self, key: Key, value: (OrderContent, u64)) {
        let i = self.find(&key).unwrap_or_else(|empty| empty);
        self.slots[i] = Some((key, value));
    }

    fn remove(&mut self, key: &Key) {
        let Ok(mut hole) = self.find(key) else {
            return;
        };
        self.slots[hole] = None;
        // Shift back every later entry of the probe run whose home is not
        // in (hole, j]: lookups never meet a gap before their entry.
        let mut j = hole;
        loop {
            j = (j + 1) & self.mask;
            let Some((k, _)) = &self.slots[j] else {
                return;
            };
            let home = self.home(k);
            let stays = if hole <= j {
                hole < home && home <= j
            } else {
                hole < home || home <= j
            };
            if !stays {
                self.slots[hole] = self.slots[j].take();
                hole = j;
            }
        }
    }
}

/// The orders a worker admitted, by (user, client order id), up to
/// `capacity`; the oldest are evicted first (FIFO). One lookup and, on
/// admission, one insert and one queue push per order. Both are allocated
/// for `capacity` up front and never grow, so the worker never allocates
/// or rehashes. Memory: 104 bytes a map slot (key, content, order id;
/// checked in a test), 2^21 slots for 2^20 ids (≈220 MB), plus 48 bytes a
/// key in the history queue (≈50 MB): about 270 MB per worker at 2^20,
/// from boot.
pub(crate) struct Admissions {
    by_key: FixedMap,
    history: VecDeque<Key>,
    capacity: usize,
}

impl Admissions {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            by_key: FixedMap::new(capacity),
            history: VecDeque::with_capacity(capacity),
            capacity,
        }
    }

    fn is_full(&self) -> bool {
        self.history.len() >= self.capacity
    }

    pub(crate) fn seen(&self, user_id: i64, coid: ClientOrderId, content: &OrderContent) -> Seen {
        match self.by_key.get(&(user_id, coid)) {
            None => Seen::New,
            Some((admitted, order_id)) if admitted.same_order(content) => Seen::Same(*order_id),
            Some(_) => Seen::Different,
        }
    }

    pub(crate) fn admit(
        &mut self,
        user_id: i64,
        coid: ClientOrderId,
        content: OrderContent,
        order_id: u64,
    ) {
        let key = (user_id, coid);
        if self.by_key.get(&key).is_some() {
            self.by_key.insert(key, (content, order_id)); // already in the history
            return;
        }
        // Evict before inserting: the map never holds more than capacity.
        if self.is_full() {
            if let Some(oldest) = self.history.pop_front() {
                self.by_key.remove(&oldest);
            }
        }
        self.by_key.insert(key, (content, order_id));
        self.history.push_back(key);
    }

    /// Records the orders REST admitted for this worker's users.
    pub(crate) fn absorb(&mut self, inbox: &WorkerInbox) {
        while let Some(note) = inbox.notes.pop() {
            self.admit(note.user_id, note.coid, note.content, note.order_id);
        }
    }

    /// Boot preload: records an order older than every one recorded so
    /// far (rows arrive newest first). Past capacity the order is left out.
    fn admit_older(
        &mut self,
        user_id: i64,
        coid: ClientOrderId,
        content: OrderContent,
        order_id: u64,
    ) {
        let key = (user_id, coid);
        if self.is_full() || self.by_key.get(&key).is_some() {
            return;
        }
        self.by_key.insert(key, (content, order_id));
        self.history.push_front(key);
    }
}

/// REST admission notes lost to a full worker inbox: the worker never
/// learns those ids, so a WS repeat of one is placed as a new order.
pub(crate) static ADMISSION_NOTES_DROPPED: AtomicU64 = AtomicU64::new(0);

/// An order REST admitted with a client order id, for the worker that
/// owns the user (split mode).
struct AdmissionNote {
    user_id: i64,
    coid: ClientOrderId,
    content: OrderContent,
    order_id: u64,
}

/// One worker's REST notes: a bounded lock-free queue the worker drains
/// before each order command.
pub(crate) struct WorkerInbox {
    notes: ArrayQueue<AdmissionNote>,
}

impl WorkerInbox {
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.notes.is_empty()
    }
}

type WorkerOf = Box<dyn Fn(i64) -> usize + Send + Sync>;

/// The split workers' inboxes, installed when the workers start; empty in
/// single-desk mode (REST then tells no one: that WS path has no dedupe).
#[derive(Default)]
pub struct AdmissionInboxes {
    workers: OnceLock<(Box<[Arc<WorkerInbox>]>, WorkerOf)>,
}

impl AdmissionInboxes {
    /// Creates one inbox of `capacity` notes per worker; `worker_of` maps
    /// a user to its worker (the same index the order receiver uses).
    pub(crate) fn install(
        &self,
        workers: usize,
        capacity: usize,
        worker_of: impl Fn(i64) -> usize + Send + Sync + 'static,
    ) -> Box<[Arc<WorkerInbox>]> {
        let inboxes: Box<[Arc<WorkerInbox>]> = (0..workers)
            .map(|_| {
                Arc::new(WorkerInbox {
                    notes: ArrayQueue::new(capacity),
                })
            })
            .collect();
        let installed = self.workers.get_or_init(|| (inboxes, Box::new(worker_of)));
        installed.0.clone()
    }

    /// Tells the owning worker that REST admitted this order. A note that
    /// does not fit is dropped and counted ([`ADMISSION_NOTES_DROPPED`]).
    pub(crate) fn note(
        &self,
        user_id: i64,
        coid: ClientOrderId,
        content: OrderContent,
        order_id: u64,
    ) {
        let Some((inboxes, worker_of)) = self.workers.get() else {
            return;
        };
        let Some(inbox) = inboxes.get(worker_of(user_id)) else {
            return;
        };
        if inbox
            .notes
            .push(AdmissionNote {
                user_id,
                coid,
                content,
                order_id,
            })
            .is_err()
        {
            let dropped = ADMISSION_NOTES_DROPPED.fetch_add(1, Ordering::Relaxed) + 1;
            // Rate-limited: the first drop, then one line per 10,000.
            if dropped == 1 || dropped % 10_000 == 0 {
                tracing::warn!(
                    user_id,
                    dropped,
                    "client order id note dropped: worker inbox full"
                );
            }
        }
    }
}

/// One map per order worker, filled from PG at boot: the newest orders
/// with a client order id of this shard's users (`shard` = (count, id):
/// `mod(user_id, count) = id` in SQL, as the open-order preload and
/// `OmsShardMap::owner`; None = no filter), assigned by `worker_of` (None
/// = skip), up to `capacity` each (exactly each worker's newest
/// `capacity`); older rows are left out. Rows are streamed newest first
/// (`idx_orders_client_order_id_id`) until every map is full. No SQL
/// LIMIT: the cap is per worker, and one worker's users may hold every
/// newest row.
pub(crate) async fn preload(
    db: &sqlx::PgPool,
    shard: Option<(u16, u16)>,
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
    let (count, id) = shard.map_or((1, 0), |(count, id)| (i64::from(count), i64::from(id)));
    let mut rows = sqlx::query_as::<_, Row>(
        "SELECT id, user_id, client_order_id, symbol, side, order_type, time_in_force, flags, source,
                price_atoms, quantity_atoms
           FROM orders_readable WHERE client_order_id IS NOT NULL AND mod(user_id, $1::bigint) = $2
          ORDER BY id DESC",
    )
    .bind(count)
    .bind(id)
    .fetch(db);
    while let Some(row) = rows.try_next().await? {
        let Some(map) = worker_of(row.user_id).and_then(|w| maps.get_mut(w)) else {
            continue;
        };
        if map.is_full() {
            continue; // older rows of this worker fall outside its window
        }
        let (Ok(coid), Some(content)) = (
            ClientOrderId::parse(&row.client_order_id),
            OrderContent::of_columns(&row.content),
        ) else {
            continue;
        };
        map.admit_older(row.user_id, coid, content, row.id as u64);
        if map.is_full() && maps.iter().all(Admissions::is_full) {
            break; // every map is full
        }
    }
    Ok(maps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::order_input::{PlaceOrderInput, check_order};

    fn checked(qty: &str) -> CheckedOrder {
        let v = serde_json::json!({"client_order_id": "k", "symbol": "BTC_USDT", "side": "buy",
                                   "order_type": "limit", "price": "50000", "qty": qty});
        check_order(
            &PlaceOrderInput::from_json(&v),
            lightning_model::OrderSource::ApiWs,
        )
        .unwrap()
    }

    #[test]
    fn same_content_is_the_same_order_other_content_a_duplicate() {
        let coid = ClientOrderId::parse("k").unwrap();
        let mut admissions = Admissions::new(2);
        let one = OrderContent::of("BTC_USDT", &checked("0.01"));
        assert_eq!(admissions.seen(7, coid, &one), Seen::New);
        admissions.admit(7, coid, one, 42);
        assert_eq!(admissions.seen(7, coid, &one), Seen::Same(42));
        assert_eq!(
            admissions.seen(7, coid, &OrderContent::of("BTC_USDT", &checked("0.02"))),
            Seen::Different
        );
        assert_eq!(admissions.seen(8, coid, &one), Seen::New, "per user");
        // Capacity 2: the third admission evicts the first, which is then
        // a new id (the map is the whole dedupe window).
        admissions.admit(8, coid, one, 43);
        admissions.admit(9, coid, one, 44);
        assert_eq!(admissions.seen(7, coid, &one), Seen::New);
        assert_eq!(admissions.seen(8, coid, &one), Seen::Same(43));
        assert_eq!(admissions.seen(9, coid, &one), Seen::Same(44));
    }

    /// The map and the queue are sized at creation and FIFO churn far past
    /// the capacity never grows them; the fixed table keeps every live id
    /// findable through removals (backward shift) and forgets evicted ones.
    #[test]
    fn churn_never_grows_the_map_and_keeps_the_window() {
        let capacity = 1 << 12;
        let mut admissions = Admissions::new(capacity);
        let (map_slots, queue_slots) =
            (admissions.by_key.slots.len(), admissions.history.capacity());
        let one = OrderContent::of("BTC_USDT", &checked("0.01"));
        let coid = |n: u64| ClientOrderId::parse(&n.to_string()).unwrap();
        let total = 100 * capacity as u64;
        for n in 0..total {
            admissions.admit((n % 97) as i64, coid(n), one, n);
        }
        assert_eq!(admissions.by_key.slots.len(), map_slots);
        assert_eq!(
            std::mem::size_of::<Option<(Key, (OrderContent, u64))>>(),
            104,
            "the documented slot size"
        );
        assert_eq!(
            admissions.history.capacity(),
            queue_slots,
            "the queue never grew"
        );
        assert_eq!(
            admissions
                .by_key
                .slots
                .iter()
                .filter(|s| s.is_some())
                .count(),
            capacity
        );
        for n in total - capacity as u64..total {
            assert_eq!(
                admissions.seen((n % 97) as i64, coid(n), &one),
                Seen::Same(n),
                "id {n} in the window"
            );
        }
        for n in total - 2 * capacity as u64..total - capacity as u64 {
            assert_eq!(
                admissions.seen((n % 97) as i64, coid(n), &one),
                Seen::New,
                "id {n} evicted"
            );
        }
    }

    /// Notes from REST reach the owning worker's map; a note that does not
    /// fit a full inbox is dropped and counted.
    #[test]
    fn rest_notes_reach_the_worker_and_overflow_is_counted() {
        let inboxes = AdmissionInboxes::default();
        let coid = ClientOrderId::parse("k").unwrap();
        let one = OrderContent::of("BTC_USDT", &checked("0.01"));
        inboxes.note(7, coid, one, 41); // not installed (single desk): nothing
        let queues = inboxes.install(2, 1, |user| user as usize % 2);
        inboxes.note(7, coid, one, 42);
        let dropped = ADMISSION_NOTES_DROPPED.load(Ordering::Relaxed);
        inboxes.note(9, coid, one, 43); // inbox 1 full
        assert!(
            ADMISSION_NOTES_DROPPED.load(Ordering::Relaxed) > dropped,
            "the lost note is counted"
        );
        let mut worker = Admissions::new(8);
        assert!(queues[0].is_empty());
        worker.absorb(&queues[1]);
        assert_eq!(worker.seen(7, coid, &one), Seen::Same(42));
        assert_eq!(
            worker.seen(9, coid, &one),
            Seen::New,
            "the dropped note never reached the map"
        );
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
    /// the newest `capacity` ids per worker are loaded.
    #[tokio::test]
    async fn preload_rebuilds_a_worker_map_from_pg() {
        let Some(pg) = try_pg().await else {
            println!("skip: no PostgreSQL");
            return;
        };
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let user: i64 = sqlx::query_scalar(
            "INSERT INTO users (email, password_hash) VALUES ($1, 'x') RETURNING id",
        )
        .bind(format!("preload_coid_{nanos}@lightning.test"))
        .fetch_one(&pg)
        .await
        .unwrap();
        // Two stored orders: "k" (0.01 at 50000) older, "k2" newer.
        for (offset, coid) in [(0, "k"), (1, "k2")] {
            sqlx::query(
                "INSERT INTO orders (id, user_id, instrument_id, side, order_type, time_in_force, source, status,
                                     price_atoms, quantity_atoms, client_order_id)
                 VALUES ($1, $2, instrument_id_of('BTC_USDT'), 1, 1, 1, 2, 2, 5000000000000, 1000000, $3)",
            )
            .bind(970_000_000_000 + 2 * user + offset)
            .bind(user)
            .bind(coid)
            .execute(&pg)
            .await
            .unwrap();
        }
        let only = |uid: i64| (uid == user).then_some(1);
        let maps = preload(&pg, None, 2, 2, only).await.unwrap();
        assert_eq!(maps.len(), 2);
        let (k, map) = (ClientOrderId::parse("k").unwrap(), &maps[1]);
        assert_eq!(
            map.seen(user, k, &OrderContent::of("BTC_USDT", &checked("0.01"))),
            Seen::Same((970_000_000_000 + 2 * user) as u64)
        );
        assert_eq!(
            map.seen(user, k, &OrderContent::of("BTC_USDT", &checked("0.02"))),
            Seen::Different
        );
        assert_eq!(
            maps[0].seen(user, k, &OrderContent::of("BTC_USDT", &checked("0.01"))),
            Seen::New,
            "another worker's user"
        );

        // Capacity 1: the newest is kept, the older one is left out.
        let maps = preload(&pg, None, 2, 1, only).await.unwrap();
        assert_eq!(
            maps[1].seen(user, k, &OrderContent::of("BTC_USDT", &checked("0.01"))),
            Seen::New
        );
        let k2 = ClientOrderId::parse("k2").unwrap();
        assert!(matches!(
            maps[1].seen(user, k2, &OrderContent::of("BTC_USDT", &checked("0.01"))),
            Seen::Same(_)
        ));

        // The shard filter is in SQL: another shard's preload sees none.
        let count = 4u16;
        let other = u16::try_from((user + 1).rem_euclid(i64::from(count))).unwrap();
        let maps = preload(&pg, Some((count, other)), 2, 2, |_| Some(1))
            .await
            .unwrap();
        assert_eq!(
            maps[1].seen(user, k2, &OrderContent::of("BTC_USDT", &checked("0.01"))),
            Seen::New
        );
        let mine = u16::try_from(user.rem_euclid(i64::from(count))).unwrap();
        let maps = preload(&pg, Some((count, mine)), 2, 2, only).await.unwrap();
        assert!(matches!(
            maps[1].seen(user, k2, &OrderContent::of("BTC_USDT", &checked("0.01"))),
            Seen::Same(_)
        ));
    }
}
