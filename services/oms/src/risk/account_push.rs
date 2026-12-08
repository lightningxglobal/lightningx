//! Pushes the trading account to the user's WebSocket after a transfer,
//! a fill or a funding settlement. A push is a view, not a ledger entry:
//! it is dropped when the user has no connection or the channel is full,
//! and the next one supersedes it. Never blocks, never awaits.

use lightning_domain::risk::RiskEngine;
use lightning_domain::risk::engine::AccountView;
use lightning_transport::wire::ws_sbe::encode_trading_account_update;

use crate::entry::rest::UserTxRegistry;

fn frame(v: AccountView) -> Vec<u8> {
    encode_trading_account_update(
        v.equity,
        v.available,
        v.used_margin,
        v.order_margin,
        v.unrealized_pnl,
        v.transferable,
        v.status.to_u8(),
    )
}

/// Reads the account only when the user is connected.
fn push(user_tx: &UserTxRegistry, user_id: i64, view: impl FnOnce() -> Option<AccountView>) {
    let Some(tx) = user_tx.get(user_id) else {
        return;
    };
    let Some(v) = view() else {
        return;
    };
    tx.try_send_droppable((frame(v), 0));
}

/// The frame [`push_stored`] sends, for a socket on another desk.
pub(crate) fn stored_frame(engine: &RiskEngine, user_id: i64) -> Option<Vec<u8>> {
    engine.stored_account_view(user_id).map(frame)
}

/// Sends a frame from [`stored_frame`] to the user's local socket, if any.
pub(crate) fn send_frame(user_tx: &UserTxRegistry, user_id: i64, frame: Vec<u8>) {
    if let Some(tx) = user_tx.get(user_id) {
        tx.try_send_droppable((frame, 0));
    }
}

/// After a fill or a funding settlement: the account as stored (uPnL as
/// the last fill or mark tick left it), without walking the positions.
pub(crate) fn push_stored(user_tx: &UserTxRegistry, engine: &RiskEngine, user_id: i64) {
    push(user_tx, user_id, || engine.stored_account_view(user_id));
}

/// After a transfer: what `GET /api/trading-account` returns.
pub(crate) fn push_marked(user_tx: &UserTxRegistry, engine: &RiskEngine, user_id: i64) {
    push(user_tx, user_id, || engine.account_view(user_id));
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use lightning_transport::wire::ws_sbe::decode_trading_account_update;
    use tokio::sync::mpsc;

    pub(crate) type Pushed = (i64, i64, i64, i64, i64, i64, u8);

    /// Registers a personal channel for `user_id` and returns its receiver.
    pub(crate) fn connect(
        user_tx: &UserTxRegistry,
        user_id: i64,
        capacity: usize,
    ) -> mpsc::Receiver<(Vec<u8>, u64)> {
        let (tx, rx) = mpsc::channel(capacity);
        user_tx.register(user_id, tx);
        rx
    }

    /// Every trading-account update waiting in `rx`; other frames skipped.
    pub(crate) fn pushed(rx: &mut mpsc::Receiver<(Vec<u8>, u64)>) -> Vec<Pushed> {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|(frame, _)| decode_trading_account_update(&frame))
            .collect()
    }

    pub(crate) fn as_pushed(v: AccountView) -> Pushed {
        let status = v.status.to_u8();
        (
            v.equity,
            v.available,
            v.used_margin,
            v.order_margin,
            v.unrealized_pnl,
            v.transferable,
            status,
        )
    }

    #[test]
    fn absent_or_full_channel_drops_the_push() {
        let engine = RiskEngine::new();
        engine.transfer_in(7, 1_000, |_| {}).unwrap();
        let user_tx = UserTxRegistry::new();
        push_stored(&user_tx, &engine, 7); // no connection: nothing to do

        let mut rx = connect(&user_tx, 7, 1);
        push_stored(&user_tx, &engine, 7);
        push_marked(&user_tx, &engine, 7); // channel full: dropped
        assert_eq!(
            pushed(&mut rx),
            vec![as_pushed(engine.account_view(7).unwrap())]
        );
    }

    /// Split mode, inside settlement's reply backpressure: a full reply
    /// queue drops the push instead of holding it for a spin.
    #[test]
    fn full_reply_queue_drops_the_push_under_backpressure() {
        use crossbeam_queue::ArrayQueue;
        use lightning_transport::gateway_link::ws_reply::{
            QueuedReply, ReplyTarget, WsReplySender, with_reply_backpressure,
        };
        let engine = RiskEngine::new();
        engine.transfer_in(7, 1_000, |_| {}).unwrap();
        let queue = std::sync::Arc::new(ArrayQueue::<QueuedReply>::new(1));
        let user_tx = UserTxRegistry::new();
        let sender = WsReplySender::Oms {
            target: ReplyTarget::User(7),
            queue: queue.clone(),
        };
        sender.try_send((vec![1], 0)).unwrap();
        user_tx.register_sender(7, sender);

        with_reply_backpressure(|| {
            push_stored(&user_tx, &engine, 7);
            push_marked(&user_tx, &engine, 7);
            assert_eq!(queue.pop().unwrap().payload, vec![1]);
        });
        assert!(
            queue.pop().is_none(),
            "an account push was held and flushed"
        );
    }

    /// What a forwarded fill sends to the ingress desk is the frame a local
    /// socket gets; an unknown account has none.
    #[test]
    fn stored_frame_is_the_local_push() {
        let engine = RiskEngine::new();
        engine.transfer_in(7, 1_000, |_| {}).unwrap();
        let user_tx = UserTxRegistry::new();
        let mut rx = connect(&user_tx, 7, 1);
        push_stored(&user_tx, &engine, 7);
        let frame = stored_frame(&engine, 7).unwrap();
        assert_eq!(rx.try_recv().unwrap().0, frame);
        assert_eq!(stored_frame(&engine, 8), None);
        send_frame(&user_tx, 7, frame.clone());
        assert_eq!(rx.try_recv().unwrap().0, frame);
    }
}
