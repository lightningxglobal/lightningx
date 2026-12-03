use crate::aeron_channels::order_update_stream_for_desk;
use thiserror::Error;

const VERSION: u8 = 1;
const HEADER_LEN: usize = 38;
pub const MAX_PAYLOAD: usize = 1024;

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
            _ => Err(RouteError::Kind(kind)),
        }
    }
}

pub struct Frame<'a> {
    kind: FrameKind,
    route: RequestRoute,
    payload: &'a [u8],
}

impl<'a> Frame<'a> {
    pub fn new(
        kind: FrameKind,
        route: RequestRoute,
        payload: &'a [u8],
    ) -> Result<Self, RouteError> {
        if payload.len() > MAX_PAYLOAD {
            return Err(RouteError::Length);
        }
        Ok(Self {
            kind,
            route,
            payload,
        })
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
        let route = self.route;
        bytes[0] = VERSION;
        bytes[1] = self.kind as u8;
        bytes[2..4].copy_from_slice(&route.gateway_id.to_le_bytes());
        bytes[4..12].copy_from_slice(&route.gateway_epoch.to_le_bytes());
        bytes[12..20].copy_from_slice(&route.connection_id.to_le_bytes());
        bytes[20..28].copy_from_slice(&route.request_id.to_le_bytes());
        bytes[28..36].copy_from_slice(&route.user_id.to_le_bytes());
        bytes[36..38].copy_from_slice(&(self.payload.len() as u16).to_le_bytes());
        bytes[HEADER_LEN..].copy_from_slice(self.payload);
    }

    pub fn decode(bytes: &'a [u8]) -> Result<Self, RouteError> {
        let (header, payload) = bytes
            .split_first_chunk::<HEADER_LEN>()
            .ok_or(RouteError::Length)?;
        if header[0] != VERSION {
            return Err(RouteError::Version(header[0]));
        }
        let kind = FrameKind::try_from(header[1])?;
        let payload_len = u16::from_le_bytes([header[36], header[37]]) as usize;
        if payload.len() != payload_len {
            return Err(RouteError::Length);
        }

        let route = RequestRoute::new(
            u16::from_le_bytes([header[2], header[3]]),
            u64::from_le_bytes(header[4..12].try_into().unwrap()),
            u64::from_le_bytes(header[12..20].try_into().unwrap()),
            u64::from_le_bytes(header[20..28].try_into().unwrap()),
            i64::from_le_bytes(header[28..36].try_into().unwrap()),
        )?;
        Self::new(kind, route, payload)
    }
}
