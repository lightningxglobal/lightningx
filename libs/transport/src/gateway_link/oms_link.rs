use crate::aeron::aeron_channels::order_update_stream_for_desk;
use thiserror::Error;

// Version 3 adds the 8-byte trace id after the payload length. Gateway and OMS
// must be upgraded together; a version-2 peer refuses these frames.
const VERSION: u8 = 3;
pub(super) const HEADER_LEN: usize = 48;
pub const MAX_PAYLOAD: usize = 64 * 1024;
pub const MAX_REST_PAYLOAD: usize = 1024 * 1024;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum RouteError {
    #[error("OMS shard count must be 1–100")]
    ShardCount,
    #[error("user ID must be positive")]
    UserId,
    #[error("invalid request route")]
    InvalidRoute,
    #[error("unsupported OMS frame version: {0}")]
    Version(u8),
    #[error("unsupported OMS frame kind: {0}")]
    Kind(u8),
    #[error("invalid OMS frame length")]
    Length,
}

#[derive(Clone, Copy)]
pub struct OmsShardMap {
    count: u16,
}

impl OmsShardMap {
    pub fn new(count: u16) -> Result<Self, RouteError> {
        if !(1..=100).contains(&count) {
            return Err(RouteError::ShardCount);
        }
        Ok(Self { count })
    }

    pub fn owner(self, user_id: i64) -> Result<u16, RouteError> {
        let user_id = u64::try_from(user_id).map_err(|_| RouteError::UserId)?;
        if user_id == 0 {
            return Err(RouteError::UserId);
        }
        Ok((user_id % u64::from(self.count)) as u16)
    }
}

pub fn oms_command_stream(shard: u16) -> i32 {
    20_000 + i32::from(shard)
}

pub fn gateway_reply_stream(gateway_id: u16) -> i32 {
    100_000 + i32::from(gateway_id)
}

pub fn oms_matching_reply_stream(shard: u16) -> i32 {
    order_update_stream_for_desk(shard)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RequestRoute {
    gateway_id: u16,
    gateway_epoch: u64,
    connection_id: u64,
    request_id: u64,
    user_id: i64,
}

impl RequestRoute {
    pub fn new(
        gateway_id: u16,
        gateway_epoch: u64,
        connection_id: u64,
        request_id: u64,
        user_id: i64,
    ) -> Result<Self, RouteError> {
        if user_id <= 0 {
            return Err(RouteError::UserId);
        }
        if gateway_epoch == 0 || connection_id == 0 || request_id == 0 {
            return Err(RouteError::InvalidRoute);
        }
        Ok(Self {
            gateway_id,
            gateway_epoch,
            connection_id,
            request_id,
            user_id,
        })
    }

    pub fn service(
        gateway_id: u16,
        gateway_epoch: u64,
        connection_id: u64,
    ) -> Result<Self, RouteError> {
        let mut route = Self::new(gateway_id, gateway_epoch, connection_id, 1, 1)?;
        route.user_id = 0;
        Ok(route)
    }

    pub fn request_id(self) -> u64 {
        self.request_id
    }

    pub fn gateway_id(self) -> u16 {
        self.gateway_id
    }

    pub fn gateway_epoch(self) -> u64 {
        self.gateway_epoch
    }

    pub fn connection_id(self) -> u64 {
        self.connection_id
    }

    pub fn user_id(self) -> i64 {
        self.user_id
    }

    pub fn accepts_reply(self, route: Self) -> bool {
        self == route
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum FrameKind {
    OrderCommand = 1,
    RequestReply = 2,
    PrivateEvent = 3,
    SessionOpen = 4,
    SessionClose = 5,
    RestRequest = 6,
    RestReply = 7,
    SubscriptionSet = 8,
    SubscriptionApplied = 9,
    UserEvent = 10,
    Heartbeat = 11,
}

impl TryFrom<u8> for FrameKind {
    type Error = RouteError;

    fn try_from(kind: u8) -> Result<Self, Self::Error> {
        match kind {
            1 => Ok(Self::OrderCommand),
            2 => Ok(Self::RequestReply),
            3 => Ok(Self::PrivateEvent),
            4 => Ok(Self::SessionOpen),
            5 => Ok(Self::SessionClose),
            6 => Ok(Self::RestRequest),
            7 => Ok(Self::RestReply),
            8 => Ok(Self::SubscriptionSet),
            9 => Ok(Self::SubscriptionApplied),
            10 => Ok(Self::UserEvent),
            11 => Ok(Self::Heartbeat),
            _ => Err(RouteError::Kind(kind)),
        }
    }
}

pub struct Frame<'a> {
    kind: FrameKind,
    route: RequestRoute,
    payload: &'a [u8],
    /// Latency-trace id minted by the gateway; 0 = untraced.
    trace_id: i64,
}

impl<'a> Frame<'a> {
    pub fn new(
        kind: FrameKind,
        route: RequestRoute,
        payload: &'a [u8],
    ) -> Result<Self, RouteError> {
        let rest = matches!(kind, FrameKind::RestRequest | FrameKind::RestReply);
        if !rest && kind != FrameKind::Heartbeat && route.user_id == 0 {
            return Err(RouteError::UserId);
        }
        let limit = if rest { MAX_REST_PAYLOAD } else { MAX_PAYLOAD };
        if payload.len() > limit {
            return Err(RouteError::Length);
        }
        Ok(Self {
            kind,
            route,
            payload,
            trace_id: 0,
        })
    }

    pub fn with_trace_id(mut self, trace_id: i64) -> Self {
        self.trace_id = trace_id;
        self
    }

    pub fn trace_id(&self) -> i64 {
        self.trace_id
    }

    pub fn kind(&self) -> FrameKind {
        self.kind
    }

    pub fn route(&self) -> RequestRoute {
        self.route
    }

    pub fn payload(&self) -> &'a [u8] {
        self.payload
    }

    pub fn encoded_len(&self) -> usize {
        HEADER_LEN + self.payload.len()
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = vec![0; self.encoded_len()];
        self.encode_into(&mut bytes);
        bytes
    }

    pub(super) fn encode_into(&self, bytes: &mut [u8]) {
        let (header, payload) = bytes.split_at_mut(HEADER_LEN);
        self.encode_header(header);
        payload.copy_from_slice(self.payload);
    }

    pub(super) fn encode_header(&self, bytes: &mut [u8]) {
        let route = self.route;
        bytes[0] = VERSION;
        bytes[1] = self.kind as u8;
        bytes[2..4].copy_from_slice(&route.gateway_id.to_le_bytes());
        bytes[4..12].copy_from_slice(&route.gateway_epoch.to_le_bytes());
        bytes[12..20].copy_from_slice(&route.connection_id.to_le_bytes());
        bytes[20..28].copy_from_slice(&route.request_id.to_le_bytes());
        bytes[28..36].copy_from_slice(&route.user_id.to_le_bytes());
        bytes[36..40].copy_from_slice(&(self.payload.len() as u32).to_le_bytes());
        bytes[40..48].copy_from_slice(&self.trace_id.to_le_bytes());
    }

    pub(super) fn length_from_header(bytes: &[u8]) -> Option<usize> {
        let header = bytes.first_chunk::<HEADER_LEN>()?;
        if header[0] != VERSION {
            return None;
        }
        let kind = FrameKind::try_from(header[1]).ok()?;
        let len = u32::from_le_bytes(header[36..40].try_into().unwrap()) as usize;
        let limit = match kind {
            FrameKind::RestRequest | FrameKind::RestReply => MAX_REST_PAYLOAD,
            _ => MAX_PAYLOAD,
        };
        (len <= limit).then_some(HEADER_LEN + len)
    }

    pub fn decode(bytes: &'a [u8]) -> Result<Self, RouteError> {
        let (header, payload) = bytes
            .split_first_chunk::<HEADER_LEN>()
            .ok_or(RouteError::Length)?;
        if header[0] != VERSION {
            return Err(RouteError::Version(header[0]));
        }
        let kind = FrameKind::try_from(header[1])?;
        let payload_len = u32::from_le_bytes(header[36..40].try_into().unwrap()) as usize;
        if payload.len() != payload_len {
            return Err(RouteError::Length);
        }

        let gateway = u16::from_le_bytes([header[2], header[3]]);
        let epoch = u64::from_le_bytes(header[4..12].try_into().unwrap());
        let connection = u64::from_le_bytes(header[12..20].try_into().unwrap());
        let request = u64::from_le_bytes(header[20..28].try_into().unwrap());
        let user = i64::from_le_bytes(header[28..36].try_into().unwrap());
        let route = if user == 0 && request == 1 {
            RequestRoute::service(gateway, epoch, connection)?
        } else {
            RequestRoute::new(gateway, epoch, connection, request, user)?
        };
        let trace_id = i64::from_le_bytes(header[40..48].try_into().unwrap());
        Ok(Self::new(kind, route, payload)?.with_trace_id(trace_id))
    }
}

pub const ORDERS: u8 = 1;
pub const TRADES: u8 = 2;
pub const BALANCES: u8 = 4;
pub const ACCOUNT: u8 = 8;
pub const POSITIONS: u8 = 16;
pub const ALL_CHANNELS: u8 = ORDERS | TRADES | BALANCES | ACCOUNT | POSITIONS;

pub fn channel(payload: &[u8]) -> u8 {
    use crate::wire::ws_sbe::*;
    match payload.first().copied() {
        Some(ORDER_UPDATE | CANCEL_REJECTED) => ORDERS,
        Some(PRIVATE_TRADE) => TRADES,
        Some(BALANCE_UPDATE) => BALANCES,
        Some(TRADING_ACCOUNT_UPDATE) => ACCOUNT,
        Some(POSITION_UPDATE | PERP_POSITION_UPDATE) => POSITIONS,
        _ => 0,
    }
}

#[cfg(test)]
mod subscription_tests {
    use super::*;
    #[test]
    fn private_events_are_not_request_replies() {
        use crate::wire::ws_sbe::*;
        assert_eq!(channel(&[ORDER_SUBMITTED]), 0);
        assert_eq!(channel(&[ORDER_UPDATE]), ORDERS);
        assert_eq!(channel(&[CANCEL_REJECTED]), ORDERS);
        assert_eq!(channel(&[PRIVATE_TRADE]), TRADES);
        assert_eq!(channel(&[PERP_POSITION_UPDATE]), POSITIONS);
        let route = RequestRoute::service(1, 42, 1).unwrap();
        let bytes = Frame::new(FrameKind::Heartbeat, route, &[])
            .unwrap()
            .encode();
        assert_eq!(Frame::decode(&bytes).unwrap().route(), route);
    }
}
