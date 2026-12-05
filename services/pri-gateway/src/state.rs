use super::*;

pub(super) struct Command {
    pub(super) shard: u16,
    pub(super) kind: FrameKind,
    pub(super) route: RequestRoute,
    pub(super) payload: Vec<u8>,
}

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
    pub(super) user_id: i64,
    pub(super) outgoing: mpsc::Sender<Vec<u8>>,
    pub(super) _lifetime: watch::Sender<()>,
}

pub(super) struct Gateway {
    pub(super) id: u16,
    pub(super) epoch: u64,
    pub(super) shards: OmsShardMap,
    pub(super) next_connection: AtomicU64,
    pub(super) commands: ArrayQueue<Command>,
    pub(super) connections: DashMap<u64, Connection>,
    pub(super) pending_rest: DashMap<u64, RestPending>,
    pub(super) api_keys: Option<sqlx::PgPool>,
}

impl Gateway {
    pub(super) fn submit(&self, kind: FrameKind, route: RequestRoute, payload: Vec<u8>) -> bool {
        let Ok(shard) = self.shards.owner(route.user_id()) else {
            return false;
        };
        self.commands
            .push(Command {
                shard,
                kind,
                route,
                payload,
            })
            .is_ok()
    }

    pub(super) fn reply(&self, route: RequestRoute, payload: Vec<u8>) {
        if route.gateway_id() != self.id || route.gateway_epoch() != self.epoch {
            return;
        }
        let id = route.connection_id();
        let remove = self.connections.get(&id).is_some_and(|connection| {
            if connection.user_id != route.user_id() {
                return false;
            }
            match connection.outgoing.try_send(payload) {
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
            let frame = Frame::new(command.kind, command.route, &command.payload)?;
            match send(command.shard, &frame) {
                Ok(()) => {}
                Err(AeronError::BackPressured) => {
                    *pending = Some(command);
                    break;
                }
                Err(error) => {
                    tracing::debug!(target: LOG_TARGET, %error, shard = command.shard, "OMS command not sent");
                    if command.kind == FrameKind::RestRequest {
                        self.pending_rest.remove(&command.route.connection_id());
                    } else if command.kind != FrameKind::SessionClose {
                        let error = if command.kind == FrameKind::SessionOpen {
                            ws_sbe::encode_auth_error("OMS transport unavailable")
                        } else if ws_sbe::CLIENT_PLACE_ORDER
                            == command.payload.get(1).copied().unwrap_or(0)
                        {
                            // Refused before OMS gave it an id.
                            ws_sbe::encode_order_rejected(lightning_model::OrderReason::SystemBusy, None)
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
