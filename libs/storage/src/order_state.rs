use lightning_matching_core::engine::PlaceOrderResult;
use lightning_model::{OrderStatus, OrderUpdateKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum DbOrderStatus {
    Pending = 0,
    Trading = 1,
    Completed = 2,
    Canceled = 3,
    Rejected = 4,
}

impl DbOrderStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "PENDING",
            Self::Trading => "TRADING",
            Self::Completed => "COMPLETED",
            Self::Canceled => "CANCELED",
            Self::Rejected => "REJECTED",
        }
    }

    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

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

pub const OPEN_DB_STATUSES: &[&str] = &[
    DbOrderStatus::Pending.as_str(),
    DbOrderStatus::Trading.as_str(),
];
pub const HISTORY_DB_STATUSES: &[&str] = &[
    DbOrderStatus::Completed.as_str(),
    DbOrderStatus::Canceled.as_str(),
    DbOrderStatus::Rejected.as_str(),
];

pub const fn db_status_from_update_kind(kind: OrderUpdateKind) -> DbOrderStatus {
    match kind {
        OrderUpdateKind::Accepted => DbOrderStatus::Pending,
        OrderUpdateKind::PartialFill => DbOrderStatus::Trading,
        OrderUpdateKind::Filled => DbOrderStatus::Completed,
        OrderUpdateKind::Canceled => DbOrderStatus::Canceled,
        OrderUpdateKind::Rejected | OrderUpdateKind::TakerExecution => DbOrderStatus::Rejected,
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

// Temporary (deleted in Tasks 5/8): these keep the DB / WS status of the
// in-process engine path exactly as before the model statuses. They take the
// whole result because a partially filled IOC and a zero-fill IOC are both
// `Canceled`; only `filled_lots` tells the old PartiallyFilled from Rejected.
pub fn db_status_from_engine(result: &PlaceOrderResult) -> DbOrderStatus {
    match result.status {
        OrderStatus::Open => DbOrderStatus::Pending,
        OrderStatus::PartiallyFilled => DbOrderStatus::Trading,
        OrderStatus::Filled => DbOrderStatus::Completed,
        OrderStatus::Canceled if result.filled_lots > 0 => DbOrderStatus::Trading,
        // The engine never reports Pending / Rejected / Untriggered.
        OrderStatus::Canceled
        | OrderStatus::Rejected
        | OrderStatus::Pending
        | OrderStatus::Untriggered => DbOrderStatus::Rejected,
    }
}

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

pub const fn maker_ws_status_from_db_status(status: &str) -> WsOrderStatus {
    match status.as_bytes() {
        b"COMPLETED" => WsOrderStatus::Filled,
        b"TRADING" => WsOrderStatus::PartialFill,
        _ => WsOrderStatus::PartialFill,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_model::OrderReason;

    #[test]
    fn maps_aeron_update_kind_to_db_and_ws_status() {
        assert_eq!(
            db_status_from_update_kind(OrderUpdateKind::Accepted),
            DbOrderStatus::Pending
        );
        assert_eq!(
            db_status_from_update_kind(OrderUpdateKind::PartialFill),
            DbOrderStatus::Trading
        );
        assert_eq!(
            ws_status_from_update_kind(OrderUpdateKind::PartialFill).as_str(),
            "PARTIAL"
        );
        assert_eq!(
            ws_status_from_update_kind(OrderUpdateKind::Canceled),
            WsOrderStatus::Canceled
        );
        assert_eq!(db_status_from_update_kind(OrderUpdateKind::Filled), DbOrderStatus::Completed);
        assert_eq!(db_status_from_update_kind(OrderUpdateKind::Rejected), DbOrderStatus::Rejected);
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

    // Until Tasks 5/8 replace these mappers, the DB / WS status of every
    // engine outcome must stay what the old Accepted / PartiallyFilled /
    // Filled / Rejected statuses produced.
    #[test]
    fn maps_engine_result_to_db_and_ws_status_as_before() {
        let cases = [
            // GTC / PostOnly rests untouched (old Accepted)
            (engine_result(OrderStatus::Open, 0), DbOrderStatus::Pending, WsOrderStatus::Open),
            // GTC partial, rests (old PartiallyFilled)
            (
                engine_result(OrderStatus::PartiallyFilled, 3),
                DbOrderStatus::Trading,
                WsOrderStatus::PartialFill,
            ),
            // fully filled (old Filled)
            (engine_result(OrderStatus::Filled, 5), DbOrderStatus::Completed, WsOrderStatus::Filled),
            // IOC / market partial, remainder dropped (old PartiallyFilled)
            (
                engine_result(OrderStatus::Canceled, 3),
                DbOrderStatus::Trading,
                WsOrderStatus::PartialFill,
            ),
            // IOC / market / FOK / PostOnly without fill (old Rejected)
            (engine_result(OrderStatus::Canceled, 0), DbOrderStatus::Rejected, WsOrderStatus::Rejected),
        ];
        for (result, db, ws) in cases {
            assert_eq!(db_status_from_engine(&result), db, "{result:?}");
            assert_eq!(ws_status_from_engine(&result), ws, "{result:?}");
        }
    }
}
