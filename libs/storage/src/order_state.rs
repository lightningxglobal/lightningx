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

    /// Temporary (deleted with this type in Tasks 5/8): the `orders.status`
    /// code the old status string is stored as since migration 040. The
    /// old PENDING was written once the engine took the order (it rests,
    /// unfilled) and TRADING once it had a fill.
    pub const fn model_status(self) -> OrderStatus {
        match self {
            Self::Pending => OrderStatus::Open,
            Self::Trading => OrderStatus::PartiallyFilled,
            Self::Completed => OrderStatus::Filled,
            Self::Canceled => OrderStatus::Canceled,
            Self::Rejected => OrderStatus::Rejected,
        }
    }

    /// `model_status` as the stored SMALLINT.
    pub const fn db_code(self) -> i16 {
        self.model_status() as u8 as i16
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

/// WS status of a maker after a fill, from its stored `orders.status` code.
pub const fn maker_ws_status_from_db_status(status: i16) -> WsOrderStatus {
    if status == OrderStatus::Filled as u8 as i16 {
        WsOrderStatus::Filled
    } else {
        WsOrderStatus::PartialFill
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_model::OrderReason;

    #[test]
    fn maker_status_follows_the_stored_code() {
        assert_eq!(maker_ws_status_from_db_status(4), WsOrderStatus::Filled);
        assert_eq!(maker_ws_status_from_db_status(3), WsOrderStatus::PartialFill);
    }

    #[test]
    fn old_statuses_are_stored_as_model_codes() {
        let cases = [
            (DbOrderStatus::Pending, OrderStatus::Open, 2),
            (DbOrderStatus::Trading, OrderStatus::PartiallyFilled, 3),
            (DbOrderStatus::Completed, OrderStatus::Filled, 4),
            (DbOrderStatus::Canceled, OrderStatus::Canceled, 5),
            (DbOrderStatus::Rejected, OrderStatus::Rejected, 6),
        ];
        for (old, status, code) in cases {
            assert_eq!((old.model_status(), old.db_code()), (status, code), "{old:?}");
        }
    }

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
