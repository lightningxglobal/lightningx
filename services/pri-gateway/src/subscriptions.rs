use super::*;
use lightning_transport::gateway_link::oms_link::*;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Subscriptions {
    revision: AtomicU64,
    members: DashMap<i64, Vec<(u64, u8)>>,
    locks: DashMap<i64, Arc<tokio::sync::Mutex<()>>>,
    pending: DashMap<u64, Pending>,
    health: DashMap<u16, (u64, Instant)>,
}

struct Pending {
    route: RequestRoute,
    mask: u8,
    open: Option<u8>,
    done: oneshot::Sender<()>,
}

// Local capability only. The OMS sees the same channel for both wire layouts.
const POSITION_REASON: u8 = 1 << 7;

fn mask(value: &serde_json::Value) -> Option<u8> {
    value.as_array()?.iter().try_fold(0, |bits, name| {
        Some(
            bits | match name.as_str()? {
                "orders" => ORDERS,
                "trades" => TRADES,
                "balances" => BALANCES,
                "positions" => POSITIONS | POSITION_REASON,
                "trading_account" => ACCOUNT,
                _ => return None,
            },
        )
    })
}

pub(super) fn initial(frame: &[u8]) -> Option<u8> {
    let auth: serde_json::Value = serde_json::from_slice(frame).ok()?;
    auth.get("channels")
        .map_or(Some(ALL_CHANNELS & !TRADES), mask)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    #[serde(rename = "type")]
    action: String,
    request_id: String,
    channels: serde_json::Value,
}

pub(super) fn is_control(frame: &[u8]) -> bool {
    if !frame.windows(9).any(|w| w == b"subscribe") {
        return false;
    }
    serde_json::from_slice::<serde_json::Value>(frame)
        .is_ok_and(|value| matches!(value["type"].as_str(), Some("subscribe" | "unsubscribe")))
}

pub(super) fn change(frame: &[u8], current: u8) -> Option<(u8, Vec<u8>)> {
    let request: Change = serde_json::from_slice(frame).ok()?;
    let bits = mask(&request.channels)?;
    let next = match request.action.as_str() {
        "subscribe" => current | bits,
        "unsubscribe" => current & !bits,
        _ => return None,
    };
    let mut response = vec![ws_sbe::SUBSCRIPTION_ACK];
    serde_json::to_writer(
        &mut response,
        &serde_json::json!({"request_id":request.request_id,"mask":next & ALL_CHANNELS}),
    )
    .ok()?;
    Some((next, response))
}

impl Gateway {
    // Serialize only control changes for this user. Never acquire this lock for orders or events.
    pub(super) async fn configure(&self, kind: FrameKind, route: RequestRoute, bits: u8) -> bool {
        let sub = &self.subscriptions;
        let uid = route.user_id();
        let id = route.connection_id();
        let lock = sub.locks.entry(uid).or_default().clone();
        let guard = lock.lock().await;
        if kind == FrameKind::SessionClose {
            // The socket task may have been cancelled during an open or subscription change.
            sub.pending.remove(&id);
        }
        let (old, new) = {
            let mut members = sub.members.entry(uid).or_default();
            let old = members.iter().fold(0, |m, r| m | r.1);
            members.retain(|r| r.0 != id);
            if kind == FrameKind::SubscriptionSet {
                members.push((id, bits));
            }
            let remaining = members.iter().fold(0, |m, r| m | r.1);
            (
                old,
                if kind == FrameKind::SessionOpen {
                    remaining | bits
                } else {
                    remaining
                },
            )
        };
        let (old, new) = (old & ALL_CHANNELS, new & ALL_CHANNELS);
        if kind == FrameKind::SubscriptionSet && old == new {
            return true;
        }
        let revision = sub.revision.fetch_add(1, Ordering::Relaxed) + 1;
        let control = RequestRoute::new(self.id, self.epoch, id, revision, uid).unwrap();
        let (tx, mut rx) = oneshot::channel();
        sub.pending.insert(
            id,
            Pending {
                route: control,
                mask: new,
                open: (kind == FrameKind::SessionOpen).then_some(bits),
                done: tx,
            },
        );
        let started = Instant::now();
        let success = loop {
            self.submit(kind, control, vec![new]);
            if let Ok(result) = tokio::time::timeout(Duration::from_millis(250), &mut rx).await {
                break result.is_ok();
            }
            if started.elapsed() > Duration::from_secs(5) && kind != FrameKind::SessionClose {
                sub.pending.remove(&id);
                break false;
            }
        };
        sub.members.remove_if(&uid, |_, v| v.is_empty());
        drop(guard);
        sub.locks.remove_if(&uid, |_, v| Arc::strong_count(v) == 2);
        success
    }

    pub(super) fn applied(&self, frame: &Frame<'_>) {
        let route = frame.route();
        let [mask, generation @ ..] = frame.payload() else {
            return;
        };
        let Ok(bytes) = generation.try_into() else {
            return;
        };
        if let Some((_, p)) = self
            .subscriptions
            .pending
            .remove_if(&route.connection_id(), |_, p| {
                p.route == route && *mask == p.mask
            })
        {
            let Ok(shard) = self.shards.owner(route.user_id()) else {
                return;
            };
            self.observe(shard, u64::from_le_bytes(bytes));
            if let Some(bits) = p.open {
                // Queue AUTH_OK before making this socket visible to the next event.
                self.reply(route, ws_sbe::encode_auth_ok(route.user_id()));
                self.subscriptions
                    .members
                    .entry(route.user_id())
                    .or_default()
                    .push((route.connection_id(), bits));
            }
            let _ = p.done.send(());
        }
    }

    pub(super) fn fanout(&self, frame: &Frame<'_>) {
        let route = frame.route();
        let user = route.user_id();
        if route.gateway_id() != self.id
            || route.gateway_epoch() != self.epoch
            || user_service::is_revoked(user)
        {
            return;
        }
        let bit = channel(frame.payload());
        let Some(members) = self.subscriptions.members.get(&user) else {
            return;
        };
        let payload = axum::body::Bytes::copy_from_slice(frame.payload());
        for &(id, bits) in members.iter() {
            if bits & bit == 0 {
                continue;
            }
            let trace = if id == route.connection_id() {
                frame.trace_id()
            } else {
                0
            };
            let private = if bits & POSITION_REASON == 0
                && payload.first() == Some(&ws_sbe::PERP_POSITION_UPDATE)
                && payload.len() == 52
            {
                payload.slice(..51)
            } else {
                payload.clone()
            };
            self.deliver(id, user, private, 0, trace);
        }
    }

    pub(super) fn heartbeat(&self, frame: &Frame<'_>) {
        let route = frame.route();
        if route.gateway_id() != self.id || route.gateway_epoch() != self.epoch {
            return;
        }
        let Ok(bytes) = frame.payload().try_into() else {
            return;
        };
        let generation = u64::from_le_bytes(bytes);
        let shard = (route.connection_id() - 1) as u16;
        self.observe(shard, generation);
    }

    fn observe(&self, shard: u16, generation: u64) {
        if self
            .subscriptions
            .health
            .insert(shard, (generation, Instant::now()))
            .is_some_and(|(old, _)| old != generation)
        {
            self.disconnect_shard(shard);
        }
    }

    fn disconnect_shard(&self, shard: u16) {
        self.connections
            .retain(|_, conn| self.shards.owner(conn.user_id) != Ok(shard));
    }

    pub(super) async fn monitor(self: Arc<Self>, shards: u16) {
        loop {
            for shard in 0..shards {
                let route =
                    RequestRoute::service(self.id, self.epoch, u64::from(shard) + 1).unwrap();
                let _ = self.commands.push(Command {
                    shard,
                    kind: FrameKind::Heartbeat,
                    route,
                    payload: Vec::new(),
                    trace_id: 0,
                });
                if self
                    .subscriptions
                    .health
                    .get(&shard)
                    .is_some_and(|h| h.1.elapsed() > Duration::from_secs(4))
                {
                    self.disconnect_shard(shard);
                }
            }
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            self.connections
                .retain(|_, c| c.expires > now && !user_service::is_revoked(c.user_id) && session_policy::allowed(c.user_id,&c.credential));
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_position_mode_survives_optional_reason_filtering() {
        for gateway_id in [1, 2] {
            let mut gateway = crate::tests::bare_gateway();
            gateway.id = gateway_id;
            let mut receivers = Vec::new();
            for id in [1, 2] {
                let (tx, rx) = mpsc::channel(2);
                gateway.connections.insert(id, Connection {
                    expires: u64::MAX, credential: Credential::Legacy, _authorization: None,
                    user_id: 7, outgoing: tx, _lifetime: watch::channel(()).0,
                });
                receivers.push(rx);
            }
            gateway.subscriptions.members.insert(7, vec![(1, POSITIONS), (2, POSITIONS | POSITION_REASON)]);
            let route = RequestRoute::new(gateway_id, 1, 1, 1, 7).unwrap();
            let mut frame = [0; 52];
            frame[0] = ws_sbe::PERP_POSITION_UPDATE;
            frame[50] = 2;
            frame[51] = 1;
            for len in [51, 52] {
                gateway.fanout(&Frame::new(FrameKind::UserEvent, route, &frame[..len]).unwrap());
                assert_eq!(receivers[0].try_recv().unwrap().payload, &frame[..51]);
                assert_eq!(receivers[1].try_recv().unwrap().payload, &frame[..len]);
            }
        }
    }

    #[test]
    fn channels_are_scoped_to_authenticated_user() {
        assert!(!is_control(
            br#"{"type":"place_order","client_order_id":"subscribe"}"#
        ));
        assert_eq!(initial(br#"{"channels":[]}"#), Some(0));
        assert_eq!(initial(br#"{}"#), Some(ALL_CHANNELS & !TRADES));
        assert!(
            change(
                br#"{"type":"subscribe","user_id":2,"channels":["orders"],"request_id":"1"}"#,
                0
            )
            .is_none()
        );
        assert!(
            change(
                br#"{"type":"subscribe","channels":["all"],"request_id":"1"}"#,
                0
            )
            .is_none()
        );
        let req = br#"{"type":"unsubscribe","channels":["orders"],"request_id":"2"}"#;
        assert_eq!(change(req, ORDERS | TRADES).unwrap().0, TRADES);
    }

    #[test]
    fn explicit_positions_enable_the_reason_without_changing_the_channel_mask() {
        let defaults = initial(br#"{}"#).unwrap();
        let (next, ack) = change(
            br#"{"type":"subscribe","request_id":"p","channels":["positions"]}"#,
            defaults,
        )
        .unwrap();
        assert_eq!(next, defaults | POSITION_REASON);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&ack[1..]).unwrap()["mask"],
            defaults
        );
        assert_eq!(
            initial(br#"{"channels":["positions"]}"#),
            Some(POSITIONS | POSITION_REASON)
        );
    }

    #[tokio::test]
    async fn close_retries_after_full_command_queue_and_ignores_old_confirmation() {
        let gateway = crate::tests::bare_gateway();
        let route = RequestRoute::new(1, 1, 7, 1, 42).unwrap();
        gateway.subscriptions.members.insert(42, vec![(7, ORDERS)]);
        for _ in 0..4 {
            assert!(gateway.submit(FrameKind::OrderCommand, route, vec![1]));
        }
        let drain = async {
            tokio::task::yield_now().await;
            for _ in 0..4 {
                assert_eq!(
                    gateway.commands.pop().unwrap().kind,
                    FrameKind::OrderCommand
                );
            }
            let close = loop {
                if let Some(cmd) = gateway.commands.pop() {
                    break cmd;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            };
            assert_eq!(close.kind, FrameKind::SessionClose);
            assert_eq!(close.payload, [0]);
            let old = RequestRoute::new(1, 2, 7, close.route.request_id(), 42).unwrap();
            let bytes = [0; 9];
            gateway.applied(&Frame::new(FrameKind::SubscriptionApplied, old, &bytes).unwrap());
            assert!(gateway.subscriptions.pending.contains_key(&7));
            gateway
                .applied(&Frame::new(FrameKind::SubscriptionApplied, close.route, &bytes).unwrap());
        };
        tokio::time::timeout(Duration::from_secs(2), async {
            assert!(tokio::join!(gateway.configure(FrameKind::SessionClose, route, 0), drain).0);
        })
        .await
        .unwrap();
        assert!(gateway.subscriptions.members.is_empty());
        assert!(gateway.subscriptions.pending.is_empty());
    }
}
