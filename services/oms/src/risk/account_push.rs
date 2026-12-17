//! Private settlement and wallet notifications. Split OMS queues trading views
//! with the other settlement replies and requests a resync on overflow.
//! Standalone sockets retain their best-effort snapshot behavior.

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
    if user_tx.channels(user_id) & lightning_transport::gateway_link::oms_link::ACCOUNT != 0 {
        if tx.try_send((frame(v), 0)).is_err() {
            user_tx.resync.push(user_id);
        }
    } else {
        tx.try_send_droppable((frame(v), 0));
    }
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

use lightning_transport::gateway_link::oms_link::{BALANCES, POSITIONS, TRADES};
use lightning_transport::wire::ws_sbe::{
    PerpPositionUpdate, encode_balance_update, encode_private_trade,
};

pub(crate) fn previous_side(
    tx: &UserTxRegistry,
    engine: &RiskEngine,
    user: i64,
    symbol: &[u8; 16], mode: lightning_model::MarginKind,
) -> Option<u8> {
    if tx.channels(user) & POSITIONS == 0 {
        return None;
    }
    let instrument = lightning_transport::wire::instruments::id_of(symbol);
    engine
        .positions
        .get(&(user, instrument, mode))
        .map(|p| p.side.to_u8())
}

pub(crate) fn settled_fill(
    registry: &UserTxRegistry,
    engine: &RiskEngine,
    symbol: [u8; 16],
    mode: lightning_model::MarginKind,
    previous: Option<u8>,
    fill: &lightning_transport::wire::persist_event::FillInsertPayload,
) {
    let user = fill.user_id;
    let mask = registry.channels(user);
    if mask & (TRADES | POSITIONS) == 0 {
        return;
    }
    let Some(tx) = registry.get(user) else { return };
    if mask & TRADES != 0 {
        let trade = encode_private_trade(
            fill,
            lightning_storage::pg::transfer_repository::TRANSFER_ASSET,
            mode,
        );
        let _ = tx.try_send((trade, 0));
    }
    if mask & POSITIONS == 0 {
        return;
    }
    let account_version = engine
        .accounts
        .get(&user)
        .map_or(0, |a| a.version.load(std::sync::atomic::Ordering::Acquire));
    let current = engine
        .positions
        .get(&(user, fill.instrument_id, mode))
        .map(|p| PerpPositionUpdate {
            margin_mode: mode,
            symbol,
            side: p.side.to_u8(),
            quantity_lots: p.qty_lots,
            entry_price_ticks: p.entry_price_ticks,
            used_margin_atoms: p.initial_margin,
            account_version,
        });
    if let Some(side) = previous.filter(|side| current.as_ref().is_none_or(|p| p.side != *side)) {
        let closed = PerpPositionUpdate {
            margin_mode: mode,
            symbol,
            side,
            quantity_lots: 0,
            entry_price_ticks: 0,
            used_margin_atoms: 0,
            account_version,
        };
        let _ = tx.try_send((closed.encode(), 0));
    }
    if let Some(p) = current {
        let _ = tx.try_send((p.encode(), 0));
    }
}

pub(crate) async fn wallet(registry: &UserTxRegistry, db: &sqlx::PgPool, user: i64, asset: &str) {
    let owner=lightning_domain::counter_shard::account_owner(user);
    for recipient in registry.wallet_listeners(user) {
        send_wallet(registry,db,owner,recipient,asset).await;
    }
}

async fn send_wallet(registry:&UserTxRegistry,db:&sqlx::PgPool,owner:i64,user:i64,asset:&str){
    if registry.channels(user) & BALANCES == 0 {
        return;
    }
    let lock = registry.wallet_locks.entry(user).or_default().clone();
    let mut last = lock.lock().await;
    let repo = lightning_storage::pg::account_repository::AccountRepository::new(db);
    let Ok(account) = repo.get_account(owner, asset).await else {
        return;
    };
    if let Some(tx) = registry.get(user) {
        let state = (account.asset, account.balance_atoms, account.frozen_atoms);
        if last.as_ref() == Some(&state) {
            return;
        }
        *last = Some(state);
        let units = |atoms: i64| atoms as f64 / 100_000_000.0;
        let frame = encode_balance_update(
            asset,
            units(account.balance_atoms),
            units(account.balance_atoms - account.frozen_atoms),
            units(account.frozen_atoms),
        );
        let _ = tx.send((frame, 0)).await;
    }
}

/// One observer per subscribed wallet, including when the writer is behind.
/// The database commits outgoing credits and refunds asynchronously.
pub(crate) fn watch_transfer(
    registry: &std::sync::Arc<UserTxRegistry>,
    db: &sqlx::PgPool,
    user: i64,
    id: i64,
) {
    if registry.wallet_listeners(user).is_empty() || registry.wallet_pending.insert(user, id).is_some()
    {
        return;
    }
    let registry = registry.clone();
    let db = db.clone();
    tokio::spawn(async move {
        let mut delay = 10;
        loop {
            let Some(latest) = registry.wallet_pending.get(&user).map(|v| *v) else {
                break;
            };
            let active = !registry.wallet_listeners(user).is_empty();
            let pending = active
                && sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM transfers WHERE user_id=$1 AND status=1)",
                )
                .bind(user)
                .fetch_one(&db)
                .await
                .unwrap_or(true);
            if active {
                wallet(
                    &registry,
                    &db,
                    user,
                    lightning_storage::pg::transfer_repository::TRANSFER_ASSET,
                )
                .await;
            }
            if !pending
                && registry
                    .wallet_pending
                    .remove_if(&user, |_, v| *v == latest)
                    .is_some()
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
            delay = (delay * 2).min(2000);
        }
    });
}

#[test]
fn private_fill_does_not_advance_the_account_version() {
    let engine = RiskEngine::new();
    engine.transfer_in(7, 1_000, |_| {}).unwrap();
    let registry = UserTxRegistry::new();
    let mut rx = tests::connect(&registry, 7, 4);
    let fill = lightning_transport::wire::persist_event::FillInsertPayload {
        margin_mode: 1,
        instrument_id: 1,
        trade_id: 123,
        order_id: 4,
        user_id: 7,
        trading_account_no: 0,
        side: 1,
        liquidity: 1,
        price_atoms: 100,
        quantity_atoms: 1,
        fee_atoms: -2,
        realized_pnl_atoms: 3,
        ts_ms: 5,
    };
    let version = || {
        engine
            .accounts
            .get(&7)
            .unwrap()
            .version
            .load(std::sync::atomic::Ordering::Acquire)
    };
    let before = version();
    let symbol = *b"BTC_USDT\0\0\0\0\0\0\0\0";
    settled_fill(&registry, &engine, symbol, lightning_model::MarginKind::Cross, Some(0), &fill);
    assert!(rx.try_recv().is_err());
    registry.set_channels(7, TRADES | POSITIONS);
    settled_fill(&registry, &engine, symbol, lightning_model::MarginKind::Cross, Some(0), &fill);
    assert_eq!(version(), before);
    let trade = rx.try_recv().unwrap().0;
    assert_eq!((trade[0], trade.len(), trade.last()), (18, 70, Some(&1)));
    let flat = rx.try_recv().unwrap().0;
    assert_eq!(flat[18..26], [0; 8]);
    assert_eq!(&flat[50..], &[1]);

    use lightning_model::{MarginKind, Side};
    for (mode, side) in [(MarginKind::Cross, Side::Buy), (MarginKind::Isolated, Side::Sell)] {
        engine.on_fill_for((7, 1, mode), side, 100, 1, 10, 0, 1_000_000, 10, 50, 0);
    }
    settled_fill(&registry, &engine, symbol, MarginKind::Isolated, Some(0), &fill);
    assert_eq!(&rx.try_recv().unwrap().0[69..], &[2]);
    let closed = rx.try_recv().unwrap().0;
    let opened = rx.try_recv().unwrap().0;
    assert_eq!((closed[17], closed[50]), (0, 2));
    assert_eq!(closed[18..26], [0; 8]);
    assert_eq!((opened[17], opened[50]), (1, 2));
    assert_eq!(opened[18..26], 1_i64.to_le_bytes());
}

#[test]
fn wallet_dedup_expires_when_only_orders_remain() {
    use lightning_transport::gateway_link::oms_link::ORDERS;
    let registry = UserTxRegistry::new();
    let _rx = tests::connect(&registry, 7, 4);
    registry.set_channels(7, BALANCES | ORDERS);
    let lock = registry.wallet_locks.entry(7).or_default().clone();
    *lock.try_lock().unwrap() = Some(("USDT".into(), 100, 0));
    registry.set_channels(7, ORDERS);
    registry.set_channels(7, BALANCES | ORDERS);
    assert!(!registry.wallet_locks.contains_key(&7));
    assert!(registry.get(7).is_some());
}

#[test]
fn shared_wallet_follows_balance_subscriptions_only() {
    let registry = UserTxRegistry::new();
    let child = lightning_domain::counter_shard::child_id(7, 1, 4).unwrap();
    let _child = tests::connect(&registry, child, 4);
    let _main = tests::connect(&registry, 7, 4);
    registry.set_channels(child, BALANCES);
    assert_eq!(registry.wallet_listeners(7), [child]);
    registry.set_channels(7, BALANCES);
    assert_eq!(registry.wallet_listeners(child), [child, 7]);
    assert!(registry.wallet_listeners(8).is_empty());
    registry.unregister(child);
    assert_eq!(registry.wallet_listeners(child), [7]);
    registry.unregister(7);
    assert!(registry.wallet_listeners(child).is_empty());
}
