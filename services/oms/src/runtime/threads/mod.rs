use super::*;

mod market_recv;
mod order_send;
mod return_recv;

pub(crate) use market_recv::*;
pub(crate) use order_send::*;
pub(crate) use return_recv::*;

fn notify_cancel_rejected(
    users: &crate::entry::rest::UserTxRegistry,
    user: u64,
    order: u64,
    reason: OrderReason,
) {
    if let Some(tx) = users.get(user as i64) {
        let frame = lightning_transport::wire::ws_sbe::encode_cancel_rejected(order, reason);
        if tx.try_send((frame, order)).is_err() {
            tracing::warn!(user, order, "cancel rejection delivery failed");
        }
    }
}
