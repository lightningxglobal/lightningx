//! Decoding of inbound order-wire codes into model types, and the reject
//! reason for each engine error. Pure functions: safe on the matching thread.

use lightning_matching_core::error::MatchingEngineError;
use lightning_model::{OrderReason, Side, TimeInForce};
use lightning_transport::NewOrderRequest;

/// Side and time-in-force of a new order. Unknown codes are rejected, never
/// defaulted: an old OMS sends buy as 0, which must not become a sell.
#[inline]
pub(crate) fn decode_new_order(req: &NewOrderRequest) -> Result<(Side, TimeInForce), OrderReason> {
    let side = Side::from_code(req.side).ok_or(OrderReason::InvalidSide)?;
    let tif = TimeInForce::from_code(req.time_in_force).ok_or(OrderReason::InvalidOrderType)?;
    Ok((side, tif))
}

/// Reject reason reported when `place_order` returns an error.
#[inline]
pub(crate) fn engine_error_reason(e: &MatchingEngineError) -> OrderReason {
    match e {
        MatchingEngineError::InvalidPrice(_) => OrderReason::InvalidPrice,
        MatchingEngineError::InvalidQuantity(_) => OrderReason::InvalidQuantity,
        MatchingEngineError::InvalidTimeInForce => OrderReason::InvalidOrderType,
        _ => OrderReason::SystemBusy,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(side: u8, time_in_force: u8) -> NewOrderRequest {
        NewOrderRequest {
            client_order_id: 1,
            participant_id: 2,
            price_ticks: 100,
            quantity_lots: 1,
            side,
            time_in_force,
            response_stream_id: 0,
            reduce_only: 0,
            _pad: [0; 9],
            symbol: [0; 16],
        }
    }

    #[test]
    fn decode_new_order_maps_codes() {
        assert_eq!(decode_new_order(&request(1, 1)), Ok((Side::Buy, TimeInForce::GTC)));
        assert_eq!(decode_new_order(&request(2, 4)), Ok((Side::Sell, TimeInForce::PostOnly)));
        assert_eq!(decode_new_order(&request(1, 2)), Ok((Side::Buy, TimeInForce::IOC)));
        assert_eq!(decode_new_order(&request(2, 3)), Ok((Side::Sell, TimeInForce::FOK)));
    }

    #[test]
    fn decode_new_order_rejects_unknown_side_and_tif() {
        // Side 0 was "buy" on the old wire; it must never default to a side now.
        assert_eq!(decode_new_order(&request(0, 1)), Err(OrderReason::InvalidSide));
        assert_eq!(decode_new_order(&request(3, 1)), Err(OrderReason::InvalidSide));
        assert_eq!(decode_new_order(&request(1, 0)), Err(OrderReason::InvalidOrderType));
        assert_eq!(decode_new_order(&request(1, 5)), Err(OrderReason::InvalidOrderType));
        // An unknown side is reported before an unknown TIF.
        assert_eq!(decode_new_order(&request(0, 0)), Err(OrderReason::InvalidSide));
    }

    #[test]
    fn engine_error_reasons() {
        assert_eq!(engine_error_reason(&MatchingEngineError::InvalidPrice(0)), OrderReason::InvalidPrice);
        assert_eq!(engine_error_reason(&MatchingEngineError::InvalidQuantity(0)), OrderReason::InvalidQuantity);
        assert_eq!(engine_error_reason(&MatchingEngineError::InvalidTimeInForce), OrderReason::InvalidOrderType);
        assert_eq!(engine_error_reason(&MatchingEngineError::OrderPoolExhausted), OrderReason::SystemBusy);
        assert_eq!(engine_error_reason(&MatchingEngineError::DuplicateOrderId(5)), OrderReason::SystemBusy);
    }
}
