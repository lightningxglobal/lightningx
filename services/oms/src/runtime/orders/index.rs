use super::OrderRuntimeMeta;
use dashmap::{DashMap, mapref::{entry::Entry, one::{Ref, RefMut}}};
use lightning_model::{MarginKind, Side};
use lightning_transport::OrderMeta;
use std::collections::{HashMap, HashSet};

// The primary map owns metadata. Only IDs are duplicated under their owner.
// Always lock the order first. Snapshot IDs before looking up individual orders.
type Bucket = ([u8; 16], Option<MarginKind>, bool, bool);
pub(crate) trait Indexed {
    fn key(&self) -> (i64, Bucket);
}

impl Indexed for OrderMeta {
    fn key(&self) -> (i64, Bucket) {
        (self.user_id, (self.symbol, self.terms.flags.margin_mode(), self.side == Side::Buy,
            self.terms.flags.reduce_only()))
    }
}

impl Indexed for OrderRuntimeMeta {
    fn key(&self) -> (i64, Bucket) {
        (self.user_id, (self.symbol, Some(self.margin_mode), self.side == Side::Buy, self.reduce_only))
    }
}

// A single in-flight order is common. Keep it inline, without allocating
// a hash table on every empty -> pending -> empty transition.
enum UserOrders {
    One(Bucket, u64),
    Many(HashMap<Bucket, HashSet<u64>>),
}

impl UserOrders {
    fn contains(&self, bucket: Bucket) -> bool {
        match self {
            Self::One(key, _) => *key == bucket,
            Self::Many(groups) => groups.contains_key(&bucket),
        }
    }

    fn add(&mut self, bucket: Bucket, id: u64) {
        if let Self::One(key, first) = *self {
            *self = Self::Many(HashMap::from([(key, HashSet::from([first]))]));
        }
        if let Self::Many(groups) = self {
            groups.entry(bucket).or_default().insert(id);
        }
    }

    fn remove(&mut self, bucket: Bucket, id: u64) -> bool {
        match self {
            Self::One(key, first) => *key == bucket && *first == id,
            Self::Many(groups) => {
                if let Some(ids) = groups.get_mut(&bucket) {
                    ids.remove(&id);
                    if ids.is_empty() { groups.remove(&bucket); }
                }
                groups.is_empty()
            }
        }
    }
}

pub(crate) struct OrderIndex<T> {
    orders: std::sync::Arc<DashMap<u64, T>>,
    users: DashMap<i64, UserOrders>,
}

impl<T: Indexed> Default for OrderIndex<T> {
    fn default() -> Self { Self::with_capacity(0) }
}

impl<T: Indexed> OrderIndex<T> {
    pub(crate) fn with_capacity(n: usize) -> Self {
        Self { orders: std::sync::Arc::new(DashMap::with_capacity(n)), users: DashMap::new() }
    }

    pub(crate) fn watch_growth(&self, name: &'static str) where T: Send + Sync + 'static {
        crate::runtime::hot_maps::watch_growth(name, self.orders.clone());
    }

    fn unlink(&self, id: u64, (user, bucket): (i64, Bucket)) {
        self.users.remove_if_mut(&user, |_, orders| orders.remove(bucket, id));
    }

    pub(crate) fn insert(&self, id: u64, meta: T) {
        self.upsert(id, |_| meta);
    }

    pub(super) fn upsert(&self, id: u64, make: impl FnOnce(Option<&T>) -> T) {
        let entry = self.orders.entry(id);
        let old = match &entry { Entry::Occupied(e) => Some(e.get()), Entry::Vacant(_) => None };
        let meta = make(old);
        let (user, bucket) = meta.key();
        let prev = old.map(Indexed::key);
        if prev != Some((user, bucket)) {
            self.users.entry(user).and_modify(|orders| orders.add(bucket, id))
                .or_insert(UserOrders::One(bucket, id));
            if let Some(key) = prev { self.unlink(id, key); }
        }
        match entry {
            Entry::Occupied(mut e) => { e.insert(meta); }
            Entry::Vacant(e) => { e.insert(meta); }
        }
    }

    pub(crate) fn remove(&self, id: &u64) -> Option<(u64,T)> {
        let Entry::Occupied(e) = self.orders.entry(*id) else { return None };
        self.unlink(*id, e.get().key());
        Some(e.remove_entry())
    }

    pub(crate) fn get(&self, id: &u64) -> Option<Ref<'_, u64, T>> { self.orders.get(id) }
    pub(crate) fn get_mut(&self, id: &u64) -> Option<RefMut<'_, u64, T>> { self.orders.get_mut(id) }
    pub(crate) fn contains_key(&self, id: &u64) -> bool { self.orders.contains_key(id) }
    pub(crate) fn iter(&self) -> dashmap::iter::Iter<'_, u64, T> { self.orders.iter() }
    pub(crate) fn len(&self) -> usize { self.orders.len() }
    pub(crate) fn is_empty(&self) -> bool { self.orders.is_empty() }
    pub(crate) fn has_user(&self, user: i64) -> bool { self.users.contains_key(&user) }

    pub(crate) fn ids(&self, user: i64) -> smallvec::SmallVec<[u64; 16]> {
        match self.users.get(&user).as_deref() {
            None => smallvec::SmallVec::new(),
            Some(UserOrders::One(_, id)) => smallvec::smallvec![*id],
            Some(UserOrders::Many(groups)) => groups.values().flatten().copied().collect(),
        }
    }

    pub(crate) fn conflicts(&self, user: i64, symbol: [u8; 16], mode: MarginKind, side: Side) -> bool {
        self.users.get(&user).is_some_and(|g| g.contains((symbol, Some(mode), side == Side::Buy, false)))
    }

    pub(crate) fn has_leg(&self, user: i64, symbol: [u8; 16], mode: MarginKind) -> bool {
        self.users.get(&user).is_some_and(|g| [true, false].into_iter().any(|buy|
            [true, false].into_iter().any(|reduce| g.contains((symbol, Some(mode), buy, reduce)))))
    }
}
