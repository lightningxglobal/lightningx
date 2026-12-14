use super::oms_link::{FrameKind, RequestRoute};
use crossbeam_queue::ArrayQueue;
use std::sync::Arc;
use tokio::sync::mpsc;

type Message = (Vec<u8>, u64);
type ReplyQueue = Arc<ArrayQueue<QueuedReply>>;

thread_local! {
    static OVERFLOW: std::cell::RefCell<Option<Vec<(ReplyQueue, QueuedReply)>>> =
        const { std::cell::RefCell::new(None) };
}

/// A settlement can enqueue while holding its user lock. If the sender is
/// behind, finish the transition and retry in order after unlocking.
pub fn with_reply_backpressure<T>(settle: impl FnOnce() -> T) -> T {
    OVERFLOW.with(|overflow| {
        debug_assert!(overflow.borrow().is_none());
        *overflow.borrow_mut() = Some(Vec::new());
    });
    let result = settle();
    let pending = OVERFLOW.with(|overflow| overflow.borrow_mut().take().unwrap_or_default());
    for (queue, mut reply) in pending {
        while let Err(full) = queue.push(reply) {
            reply = full;
            std::hint::spin_loop();
        }
    }
    result
}

#[derive(Clone, Copy)]
pub enum ReplyTarget {
    User(i64),
    Session(RequestRoute),
}

pub struct QueuedReply {
    pub target: ReplyTarget,
    pub kind: FrameKind,
    pub payload: Vec<u8>,
    /// Latency-trace id of the request this answers; 0 = untraced.
    pub trace_id: i64,
}

#[derive(Clone)]
pub enum WsReplySender {
    Tokio(mpsc::Sender<Message>),
    Oms {
        target: ReplyTarget,
        queue: ReplyQueue,
    },
}

impl WsReplySender {
    pub fn try_send(&self, message: Message) -> Result<(), mpsc::error::TrySendError<Message>> {
        self.try_send_traced(message, 0)
    }

    pub fn try_send_traced(
        &self, message: Message, trace_id: i64,
    ) -> Result<(), mpsc::error::TrySendError<Message>> {
        match self {
            Self::Tokio(tx) => tx.try_send(message),
            Self::Oms { target, queue } => {
                let (payload, order_id) = message;
                let reply = QueuedReply {
                    target: *target,
                    kind: FrameKind::PrivateEvent,
                    payload,
                    trace_id,
                };
                OVERFLOW.with(|overflow| {
                    let mut overflow = overflow.borrow_mut();
                    if let Some(pending) = overflow.as_mut().filter(|pending| !pending.is_empty()) {
                        pending.push((queue.clone(), reply));
                    } else if let Err(full) = queue.push(reply) {
                        if let Some(pending) = overflow.as_mut() {
                            pending.push((queue.clone(), full));
                        } else {
                            return Err(mpsc::error::TrySendError::Full((full.payload, order_id)));
                        }
                    }
                    Ok(())
                })
            }
        }
    }

    /// For views a later frame supersedes (trading-account pushes): never
    /// waits and never enters the backpressure overflow. Dropped when the
    /// queue or channel is full, or when frames held by
    /// [`with_reply_backpressure`] are pending, so it cannot overtake them.
    /// Returns whether the frame was queued.
    pub fn try_send_droppable(&self, message: Message) -> bool {
        match self {
            Self::Tokio(tx) => tx.try_send(message).is_ok(),
            Self::Oms { target, queue } => {
                let held = OVERFLOW.with(|overflow| {
                    overflow
                        .borrow()
                        .as_ref()
                        .is_some_and(|pending| !pending.is_empty())
                });
                !held
                    && queue
                        .push(QueuedReply {
                            target: *target,
                            kind: FrameKind::PrivateEvent,
                            payload: message.0,
                            trace_id: 0,
                        })
                        .is_ok()
            }
        }
    }

    pub async fn send(&self, mut message: Message) -> Result<(), mpsc::error::SendError<Message>> {
        if let Self::Tokio(tx) = self {
            return tx.send(message).await;
        }
        loop {
            match self.try_send(message) {
                Ok(()) => return Ok(()),
                Err(mpsc::error::TrySendError::Closed(pending)) => {
                    return Err(mpsc::error::SendError(pending));
                }
                Err(mpsc::error::TrySendError::Full(pending)) => {
                    message = pending;
                    tokio::task::yield_now().await;
                }
            }
        }
    }

    pub async fn reserve_owned(self) -> Option<WsReplySlot> {
        match self {
            Self::Tokio(tx) => tx.reserve_owned().await.ok().map(WsReplySlot::Tokio),
            Self::Oms { ref queue, .. } if queue.is_full() => None,
            Self::Oms { .. } => Some(WsReplySlot::Oms(self, 0)),
        }
    }
}

pub enum WsReplySlot {
    Tokio(mpsc::OwnedPermit<Message>),
    /// The sender and the trace id of the request that reserved the slot.
    Oms(WsReplySender, i64),
}

impl WsReplySlot {
    pub fn with_trace_id(self, trace_id: i64) -> Self {
        match self {
            Self::Oms(sender, _) => Self::Oms(sender, trace_id),
            tokio => tokio,
        }
    }

    pub fn trace_id(&self) -> i64 {
        match self {
            Self::Oms(_, trace_id) => *trace_id,
            Self::Tokio(_) => 0,
        }
    }

    pub fn send(self, mut message: Message) {
        match self {
            Self::Tokio(permit) => {
                permit.send(message);
            }
            Self::Oms(tx, trace_id) => loop {
                match tx.try_send_traced(message, trace_id) {
                    Ok(()) | Err(mpsc::error::TrySendError::Closed(_)) => break,
                    Err(mpsc::error::TrySendError::Full(pending)) => {
                        message = pending;
                        std::hint::spin_loop();
                    }
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slot_carries_its_trace_id_to_the_queued_reply() {
        let queue = Arc::new(ArrayQueue::new(4));
        let route = RequestRoute::new(1, 1, 2, 3, 4).unwrap();
        let sender = WsReplySender::Oms { target: ReplyTarget::Session(route), queue: queue.clone() };
        let slot = futures_lite_block(sender.clone().reserve_owned()).unwrap().with_trace_id(99);
        assert_eq!(slot.trace_id(), 99);
        slot.send((vec![1], 7));
        sender.try_send((vec![2], 8)).unwrap();
        assert_eq!(queue.pop().unwrap().trace_id, 99);
        assert_eq!(queue.pop().unwrap().trace_id, 0);
    }

    fn futures_lite_block<T>(f: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(f)
    }

    fn overflow_len() -> usize {
        OVERFLOW.with(|overflow| overflow.borrow().as_ref().map_or(0, Vec::len))
    }

    /// Under backpressure an ordinary frame is held and delivered in order;
    /// a droppable one is dropped at once when the queue is full or a held
    /// frame waits, and never enters the overflow.
    #[test]
    fn full_queue_holds_an_ordinary_frame_but_drops_a_droppable_one() {
        let queue: ReplyQueue = Arc::new(ArrayQueue::new(1));
        let sender = WsReplySender::Oms {
            target: ReplyTarget::User(7),
            queue: queue.clone(),
        };
        assert!(sender.try_send((vec![1], 0)).is_ok());
        with_reply_backpressure(|| {
            assert!(!sender.try_send_droppable((vec![9], 0)));
            assert_eq!(overflow_len(), 0);
            assert!(sender.try_send((vec![2], 0)).is_ok());
            assert_eq!(overflow_len(), 1);
            assert_eq!(queue.pop().unwrap().payload, vec![1]);
            // Room now, but the held update is still waiting: no overtaking.
            assert!(!sender.try_send_droppable((vec![9], 0)));
            assert_eq!(overflow_len(), 1);
        });
        // The held order update was flushed after the scope; the dropped
        // view never was.
        assert_eq!(queue.pop().unwrap().payload, vec![2]);
        assert!(queue.pop().is_none());
    }
}
