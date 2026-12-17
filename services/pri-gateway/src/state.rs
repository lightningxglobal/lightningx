use super::*;

pub(super) struct Command {
    pub(super) shard: u16,
    pub(super) kind: FrameKind,
    pub(super) route: RequestRoute,
    pub(super) payload: Vec<u8>,
    /// Latency-trace id; 0 = untraced.
    pub(super) trace_id: i64,
}

/// A frame queued for one WebSocket, with the trace id of the request it answers.
pub(super) struct Reply {
    pub(super) request_id: u64,
    pub(super) payload: axum::body::Bytes,
    pub(super) trace_id: i64,
}

/// Source of trace ids for this gateway process.
pub(super) static TRACE_SEQ: AtomicU64 = AtomicU64::new(0);

pub(super) struct RestPending {
    pub(super) route: RequestRoute,
    pub(super) reply: oneshot::Sender<Vec<u8>>,
}

#[derive(Debug)]
pub(super) enum WsControl {
    Pong(Vec<u8>),
    ProtocolPong,
    Final(Vec<u8>),
}

pub(super) struct Connection {
    pub(super) _authorization: Option<lightning_authorization::Subscription>,
    pub(super) expires: u64,
    pub(super) credential: Credential,
    pub(super) user_id: i64,
    pub(super) outgoing: mpsc::Sender<Reply>,
    pub(super) _lifetime: watch::Sender<()>,
}

pub(super) struct Gateway {
    pub(super) subscriptions: subscriptions::Subscriptions,
    pub(super) id: u16,
    pub(super) epoch: u64,
    pub(super) shards: OmsShardMap,
    pub(super) next_connection: AtomicU64,
    pub(super) commands: ArrayQueue<Command>,
    pub(super) connections: DashMap<u64, Connection>,
    pub(super) pending_rest: DashMap<u64, RestPending>,
    pub(super) admission: catalog::Admission,
    pub(super) api_keys: Option<sqlx::PgPool>,
}

impl Gateway {
    pub(super) fn submit(&self, kind: FrameKind, route: RequestRoute, payload: Vec<u8>) -> bool {
        self.submit_traced(kind, route, payload, 0)
    }

    pub(super) fn submit_traced(
        &self, kind: FrameKind, route: RequestRoute, payload: Vec<u8>, trace_id: i64,
    ) -> bool {
        let Ok(shard) = self.shards.owner(route.user_id()) else {
            return false;
        };
        self.commands
            .push(Command {
                shard,
                kind,
                route,
                payload,
                trace_id,
            })
            .is_ok()
    }

    pub(super) fn reply(&self, route: RequestRoute, payload: Vec<u8>) {
        self.reply_traced(route, payload, 0)
    }

    pub(super) fn reply_traced(&self, route: RequestRoute, payload: Vec<u8>, trace_id: i64) {
        if route.gateway_id() != self.id || route.gateway_epoch() != self.epoch {
            return;
        }
        self.deliver(
            route.connection_id(),
            route.user_id(),
            payload.into(),
            route.request_id(),
            trace_id,
        );
    }

    pub(super) fn deliver(&self, id: u64, user: i64, payload: axum::body::Bytes, request_id: u64, trace_id: i64) {
        let remove = self.connections.get(&id).is_some_and(|connection| {
            if connection.user_id != user {
                return false;
            }
            // Before the hand-off: the writer task may write the reply before this thread
            // returns from `try_send`.
            if trace_id != 0 && !(trace::order_timings() && payload.first() == Some(&ws_sbe::ORDER_SUBMITTED)) {
                trace::record(trace::MS_GW_REPLY_QUEUED, trace_id);
            }
            match connection.outgoing.try_send(Reply { payload, trace_id, request_id }) {
                Ok(()) => false,
                Err(mpsc::error::TrySendError::Closed(_)) => true,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    tracing::warn!(target: LOG_TARGET, connection = id, "Gateway reply queue full");
                    true
                }
            }
        });
        if remove {
            self.connections.remove(&id);
        }
    }

    pub(super) fn complete_rest(&self, route: RequestRoute, payload: Vec<u8>) {
        let id = route.connection_id();
        if let Some((_, request)) = self
            .pending_rest
            .remove_if(&id, |_, request| request.route.accepts_reply(route))
        {
            let _ = request.reply.send(payload);
        }
    }

    pub(super) fn send_commands(
        &self,
        pending: &mut Option<Command>,
        mut send: impl FnMut(u16, &Frame<'_>) -> Result<(), AeronError>,
    ) -> Result<bool> {
        let mut did_work = false;
        for _ in 0..64 {
            let Some(command) = pending.take().or_else(|| self.commands.pop()) else {
                break;
            };
            trace::record(trace::MS_GW_CMD_POPPED, command.trace_id);
            let frame = Frame::new(command.kind, command.route, &command.payload)?
                .with_trace_id(command.trace_id);
            match send(command.shard, &frame) {
                Ok(()) => trace::record(trace::MS_GW_OMS_SENT, command.trace_id),
                Err(AeronError::BackPressured) => {
                    *pending = Some(command);
                    break;
                }
                Err(error) => {
                    tracing::debug!(target: LOG_TARGET, %error, shard = command.shard, "OMS command not sent");
                    if command.kind == FrameKind::RestRequest {
                        self.pending_rest.remove(&command.route.connection_id());
                    } else if command.kind == FrameKind::OrderCommand {
                        let error = if ws_sbe::CLIENT_PLACE_ORDER
                            == command.payload.get(1).copied().unwrap_or(0)
                        {
                            // Refused before OMS gave it an id.
                            unsent_order_rejection(&command.payload)
                        } else {
                            ws_sbe::encode_error("OMS transport unavailable")
                        };
                        self.reply(command.route, error);
                    }
                }
            }
            did_work = true;
        }
        Ok(did_work)
    }
}

/// The reply to a binary place order the gateway could not send to the
/// OMS: ORDER_REJECTED system_busy, echoing the frame's client order id
/// (a non-zero u64, as its decimal string). `payload` is
/// `[format][CLIENT_PLACE_ORDER frame]`.
fn unsent_order_rejection(payload: &[u8]) -> Vec<u8> {
    let coid = payload
        .get(1..)
        .and_then(ws_sbe::decode_client_place_order)
        .map(|(coid, ..)| coid)
        .filter(|&coid| coid != 0)
        .and_then(|coid| lightning_model::ClientOrderId::parse(&coid.to_string()).ok());
    ws_sbe::encode_order_rejected(lightning_model::OrderReason::SystemBusy, coid.as_ref())
}

#[cfg(test)]
mod unsent_order_tests {
    use super::*;

    #[test]
    fn unsent_order_rejection_echoes_the_client_order_id() {
        let mut payload = vec![0u8];
        payload.extend_from_slice(&ws_sbe::encode_client_place_order(
            51000, "BTC_USDT", 1, 1, 100, 1, lightning_model::MarginKind::Cross, false));
        let (reason, coid) =
            ws_sbe::decode_order_rejected(&unsent_order_rejection(&payload)).unwrap();
        assert_eq!(reason, lightning_model::OrderReason::SystemBusy);
        assert_eq!(
            coid.map(|c| c.as_str().to_owned()),
            Some("51000".to_owned())
        );

        let mut no_coid = vec![0u8];
        no_coid.extend_from_slice(&ws_sbe::encode_client_place_order(
            0, "BTC_USDT", 1, 1, 100, 1, lightning_model::MarginKind::Cross, false));
        assert_eq!(
            ws_sbe::decode_order_rejected(&unsent_order_rejection(&no_coid)),
            Some((lightning_model::OrderReason::SystemBusy, None)),
        );
    }
}
