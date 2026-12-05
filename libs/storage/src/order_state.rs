use lightning_matching_core::engine::PlaceOrderResult;
use lightning_model::{OrderStatus, OrderUpdateKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsOrderStatus {
    Open,
    Partial,
    PartialFill,
    Filled,
    Canceled,
    Rejected,
}

impl WsOrderStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "OPEN",
            Self::Partial => "PARTIAL",
            Self::PartialFill => "PARTIAL_FILL",
            Self::Filled => "FILLED",
            Self::Canceled => "CANCELED",
            Self::Rejected => "REJECTED",
        }
    }
}

pub const fn ws_status_from_update_kind(kind: OrderUpdateKind) -> WsOrderStatus {
    match kind {
        OrderUpdateKind::Accepted => WsOrderStatus::Open,
        OrderUpdateKind::PartialFill => WsOrderStatus::Partial,
        OrderUpdateKind::Filled => WsOrderStatus::Filled,
        OrderUpdateKind::Canceled => WsOrderStatus::Canceled,
        OrderUpdateKind::Rejected | OrderUpdateKind::TakerExecution => WsOrderStatus::Rejected,
    }
}

// Temporary (deleted in Task 8): the WS status of the in-process engine path
// exactly as before the model statuses. It takes the whole result because a
// partially filled IOC and a zero-fill IOC are both `Canceled`; only
// `filled_lots` tells the old PartiallyFilled from Rejected.
pub fn ws_status_from_engine(result: &PlaceOrderResult) -> WsOrderStatus {
    match result.status {
        OrderStatus::Open => WsOrderStatus::Open,
        OrderStatus::PartiallyFilled => WsOrderStatus::PartialFill,
        OrderStatus::Filled => WsOrderStatus::Filled,
        OrderStatus::Canceled if result.filled_lots > 0 => WsOrderStatus::PartialFill,
        OrderStatus::Canceled
        | OrderStatus::Rejected
        | OrderStatus::Pending
        | OrderStatus::Untriggered => WsOrderStatus::Rejected,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_model::OrderReason;

    #[test]
    fn maps_aeron_update_kind_to_ws_status() {
        assert_eq!(
            ws_status_from_update_kind(OrderUpdateKind::PartialFill).as_str(),
            "PARTIAL"
        );
        assert_eq!(
            ws_status_from_update_kind(OrderUpdateKind::Canceled),
            WsOrderStatus::Canceled
        );
        assert_eq!(ws_status_from_update_kind(OrderUpdateKind::Rejected), WsOrderStatus::Rejected);
    }

    fn engine_result(status: OrderStatus, filled_lots: i64) -> PlaceOrderResult {
        let reason = match status {
            OrderStatus::Canceled => Some(OrderReason::IocRemainder),
            _ => None,
        };
        PlaceOrderResult {
            order_id: 1,
            filled_lots,
            status,
            reason,
            fills: Default::default(),
        }
    }

    // Until Task 8 replaces this mapper, the WS status of every engine
    // outcome must stay what the old Accepted / PartiallyFilled / Filled /
    // Rejected statuses produced.
    #[test]
    fn maps_engine_result_to_ws_status_as_before() {
        let cases = [
            // GTC / PostOnly rests untouched (old Accepted)
            (engine_result(OrderStatus::Open, 0), WsOrderStatus::Open),
            // GTC partial, rests (old PartiallyFilled)
            (
                engine_result(OrderStatus::PartiallyFilled, 3),
                WsOrderStatus::PartialFill,
            ),
            // fully filled (old Filled)
            (engine_result(OrderStatus::Filled, 5), WsOrderStatus::Filled),
            // IOC / market partial, remainder dropped (old PartiallyFilled)
            (
                engine_result(OrderStatus::Canceled, 3),
                WsOrderStatus::PartialFill,
            ),
            // IOC / market / FOK / PostOnly without fill (old Rejected)
            (engine_result(OrderStatus::Canceled, 0), WsOrderStatus::Rejected),
        ];
        for (result, ws) in cases {
            assert_eq!(ws_status_from_engine(&result), ws, "{result:?}");
        }
    }
}
