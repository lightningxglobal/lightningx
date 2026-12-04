use lightning_exchange_runtime::aeron_channels::TRADE_STREAM;
use lightning_exchange_runtime::aeron_transport::{AeronOrderUpdatePublisher, AeronTradePublisher};
use lightning_exchange_runtime::matching::execution_log::Record;
use lightning_exchange_runtime::sbe::{self, TradeNotification};
use lightning_exchange_runtime::transport::{
    InboundMsg, OrderUpdateMsg, OrderUpdatePublisher, TradePublisher, TransportError,
};

pub enum Event {
    OrderUpdate(i32, OrderUpdateMsg),
    Trade(TradeNotification),
}

impl Event {
    pub fn encode(&self) -> (i32, Vec<u8>) {
        let mut bytes = [0; 80];
        let (stream, length) = match self {
            Self::OrderUpdate(stream, message) => (
                *stream,
                sbe::encode_order_update(message, &mut bytes).unwrap(),
            ),
            Self::Trade(trade) => (
                TRADE_STREAM,
                sbe::encode_trade_notification(trade, &mut bytes).unwrap(),
            ),
        };
        (stream, bytes[..length].to_vec())
    }

    pub fn publish(
        &self,
        order_publishers: &mut [AeronOrderUpdatePublisher],
        trade_publisher: &mut AeronTradePublisher,
    ) -> Result<(), TransportError> {
        match self {
            Self::OrderUpdate(stream, message) => {
                let index = super::response_stream_index(*stream, order_publishers.len());
                order_publishers[index].publish(message)
            }
            Self::Trade(trade) => trade_publisher.publish(trade),
        }
    }
}

pub fn encode_command(message: &InboundMsg, timestamp: u64) -> Option<(u64, Vec<u8>)> {
    let mut bytes = [0; 80];
    bytes[..8].copy_from_slice(&timestamp.to_le_bytes());
    let (base, flag, length) = match message {
        InboundMsg::NewOrder(order) => (
            order.client_order_id,
            0,
            sbe::encode_new_order(order, &mut bytes[8..]).ok()?,
        ),
        InboundMsg::CancelOrder(order) => (
            order.order_id,
            1,
            sbe::encode_cancel_order(order, &mut bytes[8..]).ok()?,
        ),
    };
    let key = base.checked_mul(2)?.checked_add(flag)?;
    Some((key, bytes[..length + 8].to_vec()))
}

pub fn decode_command(record: &Record) -> Option<(u64, InboundMsg)> {
    let (timestamp, command) = record.command.split_first_chunk::<8>()?;
    let template = sbe::decode_header(command)?.template_id;
    let message = match template {
        sbe::TEMPLATE_NEW_ORDER => InboundMsg::NewOrder(sbe::decode_new_order(command)?),
        sbe::TEMPLATE_CANCEL_ORDER => InboundMsg::CancelOrder(sbe::decode_cancel_order(command)?),
        _ => return None,
    };
    let timestamp = u64::from_le_bytes(*timestamp);
    let (key, _) = encode_command(&message, timestamp)?;
    (record.command_id == key).then_some((timestamp, message))
}
