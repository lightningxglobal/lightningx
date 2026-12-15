use super::Snapshot;
use crate::CatalogEvent;
use anyhow::{Result, ensure};
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

/// Runs only on the SDK background task. Ok(false) means retry without
/// advancing the cursor. The handler must not partially deliver on failure.
pub trait Handler: Send + 'static {
    fn try_deliver(&mut self, next: &Snapshot, event: &CatalogEvent) -> Result<bool>;
    fn applied_version(&self, delivered: u64) -> u64 {
        delivered
    }
    fn reclaim(&mut self) {}
}

impl<F> Handler for F
where
    F: FnMut(&Snapshot, &CatalogEvent) -> Result<bool> + Send + 'static,
{
    fn try_deliver(&mut self, next: &Snapshot, event: &CatalogEvent) -> Result<bool> {
        self(next, event)
    }
}

struct Table<T> {
    version: u64,
    value: Box<T>,
}

struct Sender<T> {
    tx: Producer<Table<T>>,
    retired: Consumer<Box<T>>,
    applied: Arc<AtomicU64>,
}

/// Move to a dedicated worker before it enters the business loop.
pub struct Worker<T> {
    table: Table<T>,
    rx: Consumer<Table<T>>,
    retired: Producer<Box<T>>,
    applied: Arc<AtomicU64>,
}
impl<T> Worker<T> {
    #[inline]
    pub fn current(&self) -> &T {
        &self.table.value
    }
    pub fn version(&self) -> u64 {
        self.table.version
    }
    pub fn next_version(&self) -> Option<u64> {
        self.rx.peek().ok().map(|t| t.version)
    }
    /// Only for changes allowed to take effect locally, between complete events.
    pub fn poll(&mut self) -> bool {
        let Some(v) = self.next_version() else {
            return false;
        };
        self.poll_at(v)
    }
    /// For sequenced work, call only at the matching business boundary.
    /// If the return ring is full, leave the new table queued.
    pub fn poll_at(&mut self, version: u64) -> bool {
        if self.next_version() != Some(version) || self.retired.is_full() {
            return false;
        }
        let next = self.rx.pop().expect("sole reader after peek");
        let old = std::mem::replace(&mut self.table, next);
        // Only this thread publishes to retired, so the reserved space cannot disappear.
        assert!(self.retired.push(old.value).is_ok());
        self.applied.store(version, Ordering::Release);
        true
    }
}

pub struct WorkerGroup<T, F> {
    senders: Vec<Sender<T>>,
    compile: F,
}

impl<T, F: Fn(&Snapshot, usize) -> Result<T>> WorkerGroup<T, F> {
    /// The caller sizes each ring. A slow worker backpressures only the SDK.
    pub fn new(
        initial: &Snapshot,
        count: usize,
        capacity: usize,
        compile: F,
    ) -> Result<(Self, Vec<Worker<T>>)> {
        ensure!(
            count > 0 && capacity > 0,
            "worker count and ring capacity must be positive"
        );
        let mut senders = Vec::with_capacity(count);
        let mut workers = Vec::with_capacity(count);
        for index in 0..count {
            let (tx, rx) = RingBuffer::new(capacity);
            let (retired, back) = RingBuffer::new(capacity);
            let applied = Arc::new(AtomicU64::new(initial.version()));
            let table = Table {
                version: initial.version(),
                value: Box::new(compile(initial, index)?),
            };
            senders.push(Sender {
                tx,
                retired: back,
                applied: applied.clone(),
            });
            workers.push(Worker {
                table,
                rx,
                retired,
                applied,
            });
        }
        Ok((Self { senders, compile }, workers))
    }
}

impl<T: Send + 'static, F: Fn(&Snapshot, usize) -> Result<T> + Send + 'static> Handler
    for WorkerGroup<T, F>
{
    fn reclaim(&mut self) {
        for s in &mut self.senders {
            while s.retired.pop().is_ok() {}
        }
    }
    fn try_deliver(&mut self, next: &Snapshot, _: &CatalogEvent) -> Result<bool> {
        self.reclaim();
        ensure!(
            !self.senders.iter().any(|s| s.tx.is_abandoned()),
            "catalog worker exited"
        );
        if self.senders.iter().any(|s| s.tx.is_full()) {
            return Ok(false);
        }
        let values = (0..self.senders.len())
            .map(|n| (self.compile)(next, n).map(Box::new))
            .collect::<Result<Vec<_>>>()?;
        for (s, value) in self.senders.iter_mut().zip(values) {
            assert!(
                s.tx.push(Table {
                    version: next.version(),
                    value
                })
                .is_ok()
            );
        }
        Ok(true)
    }
    fn applied_version(&self, delivered: u64) -> u64 {
        self.senders
            .iter()
            .fold(delivered, |v, s| v.min(s.applied.load(Ordering::Acquire)))
    }
}

#[cfg(test)]
#[test]
fn full_return_queue_defers_swap() {
    let snapshot = |version| {
        Snapshot::new(crate::Catalog {
            version,
            ..Default::default()
        })
        .unwrap()
    };
    let (mut group, mut workers) =
        WorkerGroup::new(&snapshot(1), 1, 1, |s, _| Ok(s.version())).unwrap();
    group
        .try_deliver(&snapshot(2), &CatalogEvent::default())
        .unwrap();
    let w = &mut workers[0];
    w.retired.push(Box::new(0)).unwrap();
    assert!(!w.poll());
    assert_eq!(w.version(), 1);
    assert_eq!(w.next_version(), Some(2));
    group.reclaim();
    assert!(w.poll());
    assert_eq!(w.version(), 2);
}
