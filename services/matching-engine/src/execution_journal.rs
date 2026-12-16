use lightning_matching_core::recovery::execution_log::Record;
use lightning_transport::aeron::aeron_channels::TRADE_STREAM;
use lightning_transport::aeron::aeron_transport::{AeronOrderUpdatePublisher, AeronTradePublisher};
use lightning_transport::wire::sbe::{self, TradeNotification};
use lightning_transport::{
    InboundMsg, OrderUpdateMsg, TradePublisher, TransportError,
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
        trace: &mut lightning_transport::trace::UpdateTrace,
    ) -> Result<(), TransportError> {
        match self {
            Self::OrderUpdate(stream, message) => {
                let index = super::response_stream_index(*stream, order_publishers.len());
                order_publishers[index].publish_traced(message, trace)
            }
            Self::Trade(trade) => trade_publisher.publish(trade),
        }
    }
}

/// Whether the events a replayed command produced match the recorded ones:
/// same count, same stream per pair, bytes equal. One codec upgrade is
/// accepted: a TAKER_EXECUTION recorded by an engine that predates the taker
/// trade id (slot zero) matches the same frame carrying its id. The paired
/// trade event on TRADE_STREAM still compares byte for byte, so the id stays
/// checked.
///
/// That is why an old log replays without a wipe only if its recorded
/// `TradeNotification.sequence` equals the engine's trade sequence: older
/// engines published a per-boot counter from 0, which equals it only
/// because an execution log is always replayed from genesis (the counter
/// advanced through the replay too). A log whose recorded trade ids came
/// from anything else diverges on TRADE_STREAM and must be cleared.
pub fn replay_matches(recorded: &[(i32, Vec<u8>)], produced: &[(i32, Vec<u8>)]) -> bool {
    recorded.len() == produced.len()
        && recorded
            .iter()
            .zip(produced)
            .all(|((rec_stream, rec), (new_stream, new))| {
                rec_stream == new_stream
                    && (rec == new
                        || (*rec_stream != TRADE_STREAM && (taker_trade_id_added(rec, new) || absent_cancel_upgraded(rec, new))))
            })
}

/// Prior to explicit cancel rejection, a missing order produced CANCELED(0).
/// Only permit that exact historical frame and its corresponding new reply.
fn absent_cancel_upgraded(recorded: &[u8], produced: &[u8]) -> bool {
    let Some(old) = sbe::decode_order_update(recorded) else { return false };
    let encode = |m: OrderUpdateMsg| Event::OrderUpdate(0, m.with_sequence(old.sequence)).encode().1;
    recorded == encode(OrderUpdateMsg::cancelled(old.order_id, 0, old.participant_id, 0.0, old.timestamp))
        && produced == encode(OrderUpdateMsg::cancel_rejected(
            old.order_id, old.participant_id, lightning_model::OrderReason::OrderNotLive, old.timestamp,
        ))
}

/// `new` is `recorded` (a TAKER_EXECUTION without a trade id) with its trade
/// id written into frame bytes 64..72 (body 56..64).
fn taker_trade_id_added(recorded: &[u8], new: &[u8]) -> bool {
    let is_update = |frame: &[u8]| {
        sbe::decode_header(frame).is_some_and(|h| { h.template_id } == sbe::TEMPLATE_ORDER_UPDATE)
    };
    if recorded.len() != new.len() || !is_update(recorded) || !is_update(new) {
        return false;
    }
    let (Some(old), Some(upgraded)) = (
        sbe::decode_order_update(recorded),
        sbe::decode_order_update(new),
    ) else {
        return false;
    };
    let (true, None, Some(id)) = (
        old.kind() == Some(lightning_model::OrderUpdateKind::TakerExecution),
        old.taker_trade_id(),
        upgraded.taker_trade_id(),
    ) else {
        return false;
    };
    recorded[..64] == new[..64] && new[64..72] == id.to_le_bytes() && recorded[72..] == new[72..]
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

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_transport::OrderUpdateMsg;

    /// `OLD_ORDER_UPDATE_FRAMES[5]` of transport's `wire_compat_golden`: a
    /// TAKER_EXECUTION from 4a14f3f (taker 0x11, maker 0x55, sequence 7),
    /// trade id slot (frame bytes 64..72) zero.
    const OLD_TAKER_EXECUTION: &str = "48000f0001000000060000000000000007000000000000001100000000000000550000000000000033000000000000000000000000205940000000000000004000000000000000004400000000000000";

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn update(msg: OrderUpdateMsg) -> (i32, Vec<u8>) {
        Event::OrderUpdate(200, msg.with_sequence(7)).encode()
    }

    fn taker(trade_id: u64) -> (i32, Vec<u8>) {
        update(OrderUpdateMsg::taker_execution(
            0x11, 0x55, 0x33, 100.5, 2.0, 0x44, trade_id,
        ))
    }

    #[test]
    fn old_taker_execution_matches_the_new_frame_with_its_trade_id() {
        let old = vec![(200, unhex(OLD_TAKER_EXECUTION))];
        assert!(replay_matches(&old, &[taker(9)]));
        assert!(
            replay_matches(&[taker(9)], &[taker(9)]),
            "new log, same engine"
        );
    }

    #[test]
    fn a_recorded_trade_id_must_be_reproduced() {
        assert!(!replay_matches(&[taker(9)], &[taker(10)]));
        assert!(
            !replay_matches(&[taker(9)], &[taker(0)]),
            "new log, old engine"
        );
    }

    #[test]
    fn any_other_byte_difference_diverges() {
        let old = vec![(200, unhex(OLD_TAKER_EXECUTION))];
        let mut other_maker = taker(9);
        other_maker.1[32] ^= 1; // client_order_id (maker) low byte
        assert!(!replay_matches(&old, &[other_maker]));
        let mut other_stream = taker(9);
        other_stream.0 = 201;
        assert!(!replay_matches(&old, &[other_stream]));
        // On the trade stream bytes must always be equal.
        let on_trade_stream = vec![(TRADE_STREAM, unhex(OLD_TAKER_EXECUTION))];
        assert!(!replay_matches(
            &on_trade_stream,
            &[(TRADE_STREAM, taker(9).1)]
        ));
        assert!(!replay_matches(&old, &[taker(9), taker(10)]), "event count");
    }

    #[test]
    fn replay_upgrades_only_absent_cancels_for_the_same_order() {
        let old = update(OrderUpdateMsg::cancelled(7, 0, 9, 0.0, 1));
        let reject = |id| update(OrderUpdateMsg::cancel_rejected(id, 9, lightning_model::OrderReason::OrderNotLive, 1));
        assert!(replay_matches(&[old.clone()], &[reject(7)]));
        assert!(!replay_matches(&[old], &[reject(8)]));
        assert!(!replay_matches(&[update(OrderUpdateMsg::cancelled(7, 0, 9, 1.0, 1))], &[reject(7)]));
    }

    #[test]
    fn other_kinds_with_a_different_remaining_qty_diverge() {
        let pairs = [
            (OrderUpdateMsg::accepted(1, 2, 3, 4), 1.0),
            (OrderUpdateMsg::filled(1, 2, 3, 1.0, 1.0, 4), 1.0),
            (OrderUpdateMsg::partial_fill(1, 2, 3, 1.0, 1.0, 0.0, 4), 1.0),
            (OrderUpdateMsg::cancelled(1, 2, 3, 1.0, 4), 1.0),
            (
                OrderUpdateMsg::rejected(2, 3, lightning_model::OrderReason::PriceOutOfBand, 4),
                1.0,
            ),
        ];
        for (msg, remaining) in pairs {
            let mut changed = msg;
            changed.remaining_qty = remaining;
            assert!(replay_matches(&[update(msg)], &[update(msg)]));
            assert!(
                !replay_matches(&[update(msg)], &[update(changed)]),
                "kind {}",
                { msg.kind }
            );
        }
    }
}
