use crossbeam_queue::ArrayQueue;
use lightning_transport::NewOrderRequest;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// The OMS sender owns queued new orders. Producers can reserve space before
/// assigning an order ID or updating the user's state.
pub struct PriorityOrders {
    queue: ArrayQueue<NewOrderRequest>,
    free: AtomicUsize,
}

impl PriorityOrders {
    pub(crate) fn new(capacity: usize) -> Self {
        Self { queue: ArrayQueue::new(capacity), free: AtomicUsize::new(capacity) }
    }

    pub(crate) fn try_reserve(&self) -> Option<OrderSlot<'_>> {
        self.free.fetch_update(Relaxed, Relaxed, |count| count.checked_sub(1)).ok()?;
        Some(OrderSlot { queue: self, committed: false })
    }

    pub(crate) fn push(&self, order: NewOrderRequest) -> Result<(), NewOrderRequest> {
        let slot = self.try_reserve().ok_or(order)?;
        slot.commit(order);
        Ok(())
    }

    pub(crate) fn pop(&self) -> Option<NewOrderRequest> {
        let order = self.queue.pop()?;
        self.free.fetch_add(1, Relaxed);
        Some(order)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
}

pub(crate) struct OrderSlot<'a> {
    queue: &'a PriorityOrders,
    committed: bool,
}

impl OrderSlot<'_> {
    pub(crate) fn commit(mut self, order: NewOrderRequest) {
        assert!(self.queue.queue.push(order).is_ok(), "reserved priority slot unavailable");
        self.committed = true;
    }
}

impl Drop for OrderSlot<'_> {
    fn drop(&mut self) {
        if !self.committed {
            self.queue.free.fetch_add(1, Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_producers_cannot_reserve_the_same_remaining_slot() {
        let queue = PriorityOrders::new(1);
        let start = std::sync::Barrier::new(3);
        let checked = std::sync::Barrier::new(2);
        let winners = std::thread::scope(|scope| {
            let compete = || {
                start.wait();
                let slot = queue.try_reserve();
                checked.wait();
                slot.is_some()
            };
            let first = scope.spawn(compete);
            let second = scope.spawn(compete);
            start.wait();
            usize::from(first.join().unwrap()) + usize::from(second.join().unwrap())
        });
        assert_eq!(winners, 1);
        assert!(queue.try_reserve().is_some(), "dropping a reservation returns the slot");
    }
}
