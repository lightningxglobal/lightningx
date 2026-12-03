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
        match self {
            Self::Tokio(tx) => tx.try_send(message),
            Self::Oms { target, queue } => {
                let (payload, order_id) = message;
                let reply = QueuedReply {
                    target: *target,
                    kind: FrameKind::PrivateEvent,
                    payload,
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
            Self::Oms { .. } => Some(WsReplySlot::Oms(self)),
        }
    }
}

pub enum WsReplySlot {
    Tokio(mpsc::OwnedPermit<Message>),
    Oms(WsReplySender),
}

impl WsReplySlot {
    pub fn send(self, mut message: Message) {
        match self {
            Self::Tokio(permit) => {
                permit.send(message);
            }
            Self::Oms(tx) => loop {
                match tx.try_send(message) {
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
