use crate::aeron::counter_forward::{
    COUNTER_FORWARD_KIND_CANCEL, COUNTER_FORWARD_KIND_NEW_ORDER, COUNTER_FORWARD_KIND_WS_FRAME,
    CounterForwardCancel, CounterForwardMsg, CounterForwardNewOrder, CounterForwardWsFrame,
};
/// 真实的Aeron Transport实现
///
/// 通过aeron-wrapper与Aeron C client集成
/// 支持四个独立的流：
/// - Stream 1: 入站委托 (NewOrder/CancelOrder)
/// - Stream 2: 出站订单更新 (OrderAccepted/Filled/etc)
/// - Stream 3: 出站成交 (TradeNotification)
/// - Stream 4: 出站行情 (DepthSnapshot/Depth50/Level2)
use crate::wire::sbe::{
    self, CancelOrderRequest, NewOrderRequest, TEMPLATE_ORDER_UPDATE, TEMPLATE_TRADE_NOTIFICATION,
    TradeNotification,
};
use crate::{
    InboundMsg, MarketDataPublisher, OrderSubscriber, OrderUpdateMsg, OrderUpdatePublisher,
    TradePublisher, TransportError,
};
use lightning_matching_core::market_data::{
    Depth50SnapshotEvent, DepthSnapshotEvent, Level2SnapshotEvent,
};

use aeron_wrapper::{AeronClient, Error as AeronError, NoopLifecycle, PollCallback, Pub};
use parking_lot::Mutex;
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, AtomicI64, AtomicU64, Ordering};

mod desk_side;
mod engine_side;
mod forward;
mod persist;

pub use desk_side::*;
pub use engine_side::*;
pub use forward::*;
pub use persist::*;
const MAX_BACKPRESSURE_SPINS: u32 = 100_000;

/// Zero-copy publish: retry `try_claim` on back-pressure, then run the
/// writer directly into Aeron's term-log buffer (saves the staging-array
/// memcpy + the encoder→buffer memcpy that `publisher.send(&bytes)` does).
fn publish_with_retry_claim<F: FnOnce(&mut [u8])>(
    publisher: &mut impl Pub,
    length: usize,
    writer: F,
) -> Result<(), TransportError> {
    let mut spins = 0u32;
    let claim_result = loop {
        match publisher.try_claim(length) {
            Ok(claim) => break Ok(claim),
            Err(AeronError::BackPressured) => {
                spins += 1;
                if spins >= MAX_BACKPRESSURE_SPINS {
                    break Err(TransportError::BackPressured);
                }
                if spins % 1024 == 0 {
                    std::thread::yield_now();
                } else {
                    std::hint::spin_loop();
                }
            }
            Err(AeronError::NotConnected) => break Err(TransportError::Disconnected),
            Err(AeronError::Closed) => break Err(TransportError::Closed),
            Err(_) => break Err(TransportError::BackPressured),
        }
    };
    let mut claim = claim_result?;
    writer(claim.as_mut_slice());
    claim.commit().map_err(|_| TransportError::BackPressured)
}

#[inline]
fn publish_pod<T: Copy>(
    publisher: &mut aeron_wrapper::Publisher,
    msg: &T,
) -> Result<(), TransportError> {
    let len = std::mem::size_of::<T>();
    publish_with_retry_claim(publisher, len, |buf| unsafe {
        std::ptr::copy_nonoverlapping(msg as *const T as *const u8, buf.as_mut_ptr(), len);
    })
}

// ============================================================================
// PersistEvent — desk-server → redis-writer / pg-writer
// ============================================================================

use crate::wire::persist_event::{FRAME_SIZE as PERSIST_FRAME_SIZE, PersistFrame};

#[cfg(test)]
mod tests;
