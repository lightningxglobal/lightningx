//! Decoding of inbound order-wire codes into model types, and the reject
//! reason for each engine error. Pure functions: safe on the matching thread.

use lightning_matching_core::error::MatchingEngineError;
use lightning_model::{OrderReason, Side, TimeInForce};
use lightning_transport::{NewOrderRequest, side_from_wire, tif_from_wire};

/// Side and time-in-force of a new order. Bytes outside the wire code set
/// (side 0/1, TIF 0..=3) are rejected, never defaulted.
#[inline]
pub(crate) fn decode_new_order(req: &NewOrderRequest) -> Result<(Side, TimeInForce), OrderReason> {
    let side = side_from_wire(req.side).ok_or(OrderReason::InvalidSide)?;
    if crate::catalog::denied(req.time_in_force) {
        return Err(OrderReason::InstrumentNotTrading);
    }
    let tif = tif_from_wire(req.time_in_force).ok_or(OrderReason::InvalidOrderType)?;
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
    use lightning_transport::OrderUpdateMsg;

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
        assert_eq!(
            decode_new_order(&request(0, 0)),
            Ok((Side::Buy, TimeInForce::GTC))
        );
        assert_eq!(
            decode_new_order(&request(1, 3)),
            Ok((Side::Sell, TimeInForce::PostOnly))
        );
        assert_eq!(
            decode_new_order(&request(0, 1)),
            Ok((Side::Buy, TimeInForce::IOC))
        );
        assert_eq!(
            decode_new_order(&request(1, 2)),
            Ok((Side::Sell, TimeInForce::FOK))
        );
    }

    #[test]
    fn decode_new_order_rejects_unknown_side_and_tif() {
        // Bytes no OMS version sends: rejected, never defaulted to a side / GTC.
        assert_eq!(
            decode_new_order(&request(2, 0)),
            Err(OrderReason::InvalidSide)
        );
        assert_eq!(
            decode_new_order(&request(255, 0)),
            Err(OrderReason::InvalidSide)
        );
        assert_eq!(
            decode_new_order(&request(0, 4)),
            Err(OrderReason::InvalidOrderType)
        );
        assert_eq!(
            decode_new_order(&request(0, 255)),
            Err(OrderReason::InvalidOrderType)
        );
        // An unknown side is reported before an unknown TIF.
        assert_eq!(
            decode_new_order(&request(2, 4)),
            Err(OrderReason::InvalidSide)
        );
    }

    /// Frames the a04960b OMS sent (captured with its `encode_new_order`):
    /// the new engine reads them as the same orders.
    #[test]
    fn old_oms_frames_decode_to_the_same_orders() {
        let frames: [(Side, TimeInForce, &str); 8] = [
            (
                Side::Buy,
                TimeInForce::GTC,
                "400001000100000008070605040302012a00000000000000404b4c00000000007b000000000000000000e9030000000000000000000000004254435f555344540000000000000000",
            ),
            (
                Side::Buy,
                TimeInForce::IOC,
                "400001000100000008070605040302012a00000000000000404b4c00000000007b000000000000000001e9030000000000000000000000004254435f555344540000000000000000",
            ),
            (
                Side::Buy,
                TimeInForce::FOK,
                "400001000100000008070605040302012a00000000000000404b4c00000000007b000000000000000002e9030000000000000000000000004254435f555344540000000000000000",
            ),
            (
                Side::Buy,
                TimeInForce::PostOnly,
                "400001000100000008070605040302012a00000000000000404b4c00000000007b000000000000000003e9030000000000000000000000004254435f555344540000000000000000",
            ),
            (
                Side::Sell,
                TimeInForce::GTC,
                "400001000100000008070605040302012a00000000000000404b4c00000000007b000000000000000100e9030000000000000000000000004254435f555344540000000000000000",
            ),
            (
                Side::Sell,
                TimeInForce::IOC,
                "400001000100000008070605040302012a00000000000000404b4c00000000007b000000000000000101e9030000000000000000000000004254435f555344540000000000000000",
            ),
            (
                Side::Sell,
                TimeInForce::FOK,
                "400001000100000008070605040302012a00000000000000404b4c00000000007b000000000000000102e9030000000000000000000000004254435f555344540000000000000000",
            ),
            (
                Side::Sell,
                TimeInForce::PostOnly,
                "400001000100000008070605040302012a00000000000000404b4c00000000007b000000000000000103e9030000000000000000000000004254435f555344540000000000000000",
            ),
        ];
        for (side, tif, hex) in frames {
            let bytes: Vec<u8> = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
                .collect();
            let req = lightning_transport::wire::sbe::decode_new_order(&bytes).expect("old frame");
            assert_eq!(decode_new_order(&req), Ok((side, tif)));
        }
    }

    #[test]
    fn engine_error_reasons() {
        assert_eq!(
            engine_error_reason(&MatchingEngineError::InvalidPrice(0)),
            OrderReason::InvalidPrice
        );
        assert_eq!(
            engine_error_reason(&MatchingEngineError::InvalidQuantity(0)),
            OrderReason::InvalidQuantity
        );
        assert_eq!(
            engine_error_reason(&MatchingEngineError::InvalidTimeInForce),
            OrderReason::InvalidOrderType
        );
        assert_eq!(
            engine_error_reason(&MatchingEngineError::OrderPoolExhausted),
            OrderReason::SystemBusy
        );
        assert_eq!(
            engine_error_reason(&MatchingEngineError::DuplicateOrderId(5)),
            OrderReason::SystemBusy
        );
    }

    /// Every reject path of the symbol thread publishes the code the
    /// a04960b engine published for it (old OMSes read the same byte).
    #[test]
    fn reject_paths_publish_the_old_engine_codes() {
        // Every path publishes the old coarse code plus the exact reason.
        let code = |reason: OrderReason| {
            let m = OrderUpdateMsg::rejected(1, 2, reason, 3);
            let (coarse, exact) = (m.reject_reason, m.exact_reason);
            assert_eq!(exact, reason.code(), "{reason:?}");
            assert_eq!(m.reject_order_reason(), Some(reason));
            coarse
        };
        assert_eq!(code(OrderReason::EngineSymbolMismatch), 4);
        assert_eq!(code(decode_new_order(&request(2, 0)).unwrap_err()), 2);
        assert_eq!(code(decode_new_order(&request(0, 4)).unwrap_err()), 2);
        assert_eq!(code(OrderReason::InvalidQuantity), 2);
        assert_eq!(code(OrderReason::CircuitBreaker), 10);
        assert_eq!(code(OrderReason::PriceOutOfBand), 7);
        assert_eq!(code(OrderReason::AboveMaxOrderQty), 8);
        assert_eq!(code(OrderReason::TooManyOpenOrders), 9);
        for e in [
            MatchingEngineError::InvalidPrice(0),
            MatchingEngineError::InvalidQuantity(0),
            MatchingEngineError::InvalidTimeInForce,
            MatchingEngineError::OrderPoolExhausted,
        ] {
            assert_eq!(code(engine_error_reason(&e)), 2, "{e:?}");
        }
        // Zero-fill IOC / market, FOK, PostOnly outcomes.
        for r in [
            OrderReason::IocRemainder,
            OrderReason::FokNotFilled,
            OrderReason::PostOnlyWouldTake,
        ] {
            assert_eq!(code(r), 3, "{r:?}");
        }
    }
}
