use crate::codes::coded_enum;

coded_enum! {
    Side {
        Buy = 1 => "buy",
        Sell = 2 => "sell",
    }
}

impl Side {
    pub fn opposite(self) -> Side {
        match self {
            Side::Buy => Side::Sell,
            Side::Sell => Side::Buy,
        }
    }
}

coded_enum! {
    OrderType {
        Limit = 1 => "limit",
        Market = 2 => "market",
    }
}

coded_enum! {
    #[allow(clippy::upper_case_acronyms)]
    TimeInForce {
        GTC = 1 => "gtc",
        IOC = 2 => "ioc",
        FOK = 3 => "fok",
        PostOnly = 4 => "post_only",
    }
}

coded_enum! {
    OrderSource {
        ApiRest = 1 => "api_rest",
        ApiWs = 2 => "api_ws",
        Trigger = 3 => "trigger",
        Liquidation = 4 => "liquidation",
        Adl = 5 => "adl",
        Admin = 6 => "admin",
    }
}

coded_enum! {
    TriggerDirection {
        Rising = 1 => "rising",
        Falling = 2 => "falling",
    }
}

coded_enum! {
    OrderStatus {
        Pending = 1 => "pending",
        Open = 2 => "open",
        PartiallyFilled = 3 => "partially_filled",
        Filled = 4 => "filled",
        Canceled = 5 => "canceled",
        Rejected = 6 => "rejected",
        Untriggered = 7 => "untriggered",
    }
}

/// Codes of the statuses the engine holds or may hold (`is_live`).
pub const LIVE_STATUS_CODES: [u8; 3] = [1, 2, 3];

impl OrderStatus {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            OrderStatus::Filled | OrderStatus::Canceled | OrderStatus::Rejected
        )
    }

    pub fn is_live(self) -> bool {
        matches!(
            self,
            OrderStatus::Pending | OrderStatus::Open | OrderStatus::PartiallyFilled
        )
    }
}

coded_enum! {
    /// Why an order ended up canceled (1..=9) or rejected (20..=45).
    OrderReason {
        UserCanceled = 1 => "user_canceled",
        AdminCanceled = 2 => "admin_canceled",
        IocRemainder = 3 => "ioc_remainder",
        FokNotFilled = 4 => "fok_not_filled",
        PostOnlyWouldTake = 5 => "post_only_would_take",
        LiquidationCanceled = 6 => "liquidation_canceled",
        InstrumentDelisted = 7 => "instrument_delisted",
        ReduceOnlyCanceled = 8 => "reduce_only_canceled",
        Triggered = 9 => "triggered",
        InvalidSymbol = 20 => "invalid_symbol",
        InstrumentNotTrading = 21 => "instrument_not_trading",
        InvalidSide = 22 => "invalid_side",
        InvalidOrderType = 23 => "invalid_order_type",
        InvalidPrice = 24 => "invalid_price",
        InvalidQuantity = 25 => "invalid_quantity",
        BelowMinNotional = 26 => "below_min_notional",
        AboveMaxOrderQty = 27 => "above_max_order_qty",
        PriceOutOfBand = 28 => "price_out_of_band",
        InvalidClientOrderId = 29 => "invalid_client_order_id",
        DuplicateClientOrderId = 30 => "duplicate_client_order_id",
        InsufficientMargin = 31 => "insufficient_margin",
        PositionLimit = 32 => "position_limit",
        OpenInterestLimit = 33 => "open_interest_limit",
        TooManyOpenOrders = 34 => "too_many_open_orders",
        ReduceOnlyWouldIncrease = 35 => "reduce_only_would_increase",
        AccountRestricted = 36 => "account_restricted",
        NoMarkPrice = 37 => "no_mark_price",
        RateLimited = 38 => "rate_limited",
        SystemBusy = 39 => "system_busy",
        EngineSymbolMismatch = 40 => "engine_symbol_mismatch",
        EngineUnavailable = 41 => "engine_unavailable",
        CircuitBreaker = 42 => "circuit_breaker",
        OrderNotLive = 43 => "order_not_live",
        MarginModeRequired = 44 => "margin_mode_required",
        InvalidMarginMode = 45 => "invalid_margin_mode",
    }
}

impl OrderReason {
    /// The terminal status this reason implies: Canceled for codes below 20, else Rejected.
    pub fn status(self) -> OrderStatus {
        if self.code() < 20 {
            OrderStatus::Canceled
        } else {
            OrderStatus::Rejected
        }
    }
}

coded_enum! {
    /// Engine-to-OMS order update kind.
    OrderUpdateKind {
        Accepted = 1 => "accepted",
        Filled = 2 => "filled",
        PartialFill = 3 => "partial_fill",
        Canceled = 4 => "canceled",
        Rejected = 5 => "rejected",
        TakerExecution = 6 => "taker_execution",
        CancelRejected = 7 => "cancel_rejected",
    }
}

coded_enum! {
    /// Kind of a persisted matching event; `Trade = 6` is only valid here.
    MatchingEventKind {
        Accepted = 1 => "accepted",
        Filled = 2 => "filled",
        PartialFill = 3 => "partial_fill",
        Canceled = 4 => "canceled",
        Rejected = 5 => "rejected",
        Trade = 6 => "trade",
    }
}

/// Order flag bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct OrderFlags(pub u8);

impl OrderFlags {
    pub const REDUCE_ONLY: u8 = 0x01;

    pub fn with_margin_mode(self, mode: crate::MarginKind) -> Self {
        Self((self.0 & !0x06) | ((mode as u8) << 1))
    }

    pub fn margin_mode(self) -> Option<crate::MarginKind> {
        crate::MarginKind::from_code((self.0 >> 1) & 3)
    }

    pub fn reduce_only(self) -> bool {
        self.0 & Self::REDUCE_ONLY != 0
    }
}

/// The terms an order was entered with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OrderTerms {
    pub order_type: OrderType,
    pub time_in_force: TimeInForce,
    pub flags: OrderFlags,
    pub source: OrderSource,
}

/// Client-chosen order id: 1..=32 bytes of `[0-9A-Za-z_\-.:]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ClientOrderId {
    len: u8,
    bytes: [u8; 32],
}

impl ClientOrderId {
    pub const MAX_LEN: usize = 32;

    pub fn parse(s: &str) -> Result<ClientOrderId, OrderReason> {
        let b = s.as_bytes();
        let valid = !b.is_empty()
            && b.len() <= Self::MAX_LEN
            && b.iter()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b':'));
        if !valid {
            return Err(OrderReason::InvalidClientOrderId);
        }
        let mut bytes = [0u8; 32];
        bytes[..b.len()].copy_from_slice(b);
        Ok(ClientOrderId {
            len: b.len() as u8,
            bytes,
        })
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len as usize]
    }

    pub fn as_str(&self) -> &str {
        // parse() admits ASCII only
        std::str::from_utf8(self.as_bytes()).unwrap_or("")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    macro_rules! check_table {
        ($ty:ident, [$(($v:ident, $c:expr, $n:expr)),+ $(,)?]) => {{
            $(
                assert_eq!($ty::$v.code(), $c);
                assert_eq!($ty::from_code($c), Some($ty::$v));
                assert_eq!($ty::$v.name(), $n);
                assert_eq!($ty::from_name($n), Some($ty::$v));
            )+
        }};
    }

    #[test]
    fn order_codes_are_stable() {
        check_table!(Side, [(Buy, 1, "buy"), (Sell, 2, "sell")]);
        check_table!(OrderType, [(Limit, 1, "limit"), (Market, 2, "market")]);
        check_table!(
            TimeInForce,
            [
                (GTC, 1, "gtc"),
                (IOC, 2, "ioc"),
                (FOK, 3, "fok"),
                (PostOnly, 4, "post_only")
            ]
        );
        check_table!(
            OrderSource,
            [
                (ApiRest, 1, "api_rest"),
                (ApiWs, 2, "api_ws"),
                (Trigger, 3, "trigger"),
                (Liquidation, 4, "liquidation"),
                (Adl, 5, "adl"),
                (Admin, 6, "admin"),
            ]
        );
        check_table!(
            TriggerDirection,
            [(Rising, 1, "rising"), (Falling, 2, "falling")]
        );
        check_table!(
            OrderStatus,
            [
                (Pending, 1, "pending"),
                (Open, 2, "open"),
                (PartiallyFilled, 3, "partially_filled"),
                (Filled, 4, "filled"),
                (Canceled, 5, "canceled"),
                (Rejected, 6, "rejected"),
                (Untriggered, 7, "untriggered"),
            ]
        );
        check_table!(
            OrderReason,
            [
                (UserCanceled, 1, "user_canceled"),
                (AdminCanceled, 2, "admin_canceled"),
                (IocRemainder, 3, "ioc_remainder"),
                (FokNotFilled, 4, "fok_not_filled"),
                (PostOnlyWouldTake, 5, "post_only_would_take"),
                (LiquidationCanceled, 6, "liquidation_canceled"),
                (InstrumentDelisted, 7, "instrument_delisted"),
                (ReduceOnlyCanceled, 8, "reduce_only_canceled"),
                (Triggered, 9, "triggered"),
                (InvalidSymbol, 20, "invalid_symbol"),
                (InstrumentNotTrading, 21, "instrument_not_trading"),
                (InvalidSide, 22, "invalid_side"),
                (InvalidOrderType, 23, "invalid_order_type"),
                (InvalidPrice, 24, "invalid_price"),
                (InvalidQuantity, 25, "invalid_quantity"),
                (BelowMinNotional, 26, "below_min_notional"),
                (AboveMaxOrderQty, 27, "above_max_order_qty"),
                (PriceOutOfBand, 28, "price_out_of_band"),
                (InvalidClientOrderId, 29, "invalid_client_order_id"),
                (DuplicateClientOrderId, 30, "duplicate_client_order_id"),
                (InsufficientMargin, 31, "insufficient_margin"),
                (PositionLimit, 32, "position_limit"),
                (OpenInterestLimit, 33, "open_interest_limit"),
                (TooManyOpenOrders, 34, "too_many_open_orders"),
                (ReduceOnlyWouldIncrease, 35, "reduce_only_would_increase"),
                (AccountRestricted, 36, "account_restricted"),
                (NoMarkPrice, 37, "no_mark_price"),
                (RateLimited, 38, "rate_limited"),
                (SystemBusy, 39, "system_busy"),
                (EngineSymbolMismatch, 40, "engine_symbol_mismatch"),
                (EngineUnavailable, 41, "engine_unavailable"),
                (CircuitBreaker, 42, "circuit_breaker"),
                (OrderNotLive, 43, "order_not_live"),
                (MarginModeRequired, 44, "margin_mode_required"),
                (InvalidMarginMode, 45, "invalid_margin_mode"),
            ]
        );
        check_table!(
            OrderUpdateKind,
            [
                (Accepted, 1, "accepted"),
                (Filled, 2, "filled"),
                (PartialFill, 3, "partial_fill"),
                (Canceled, 4, "canceled"),
                (Rejected, 5, "rejected"),
                (TakerExecution, 6, "taker_execution"),
                (CancelRejected, 7, "cancel_rejected"),
            ]
        );
        check_table!(
            MatchingEventKind,
            [
                (Accepted, 1, "accepted"),
                (Filled, 2, "filled"),
                (PartialFill, 3, "partial_fill"),
                (Canceled, 4, "canceled"),
                (Rejected, 5, "rejected"),
                (Trade, 6, "trade"),
            ]
        );

        for z in [0u8, 255] {
            assert_eq!(Side::from_code(z), None);
            assert_eq!(OrderType::from_code(z), None);
            assert_eq!(TimeInForce::from_code(z), None);
            assert_eq!(OrderSource::from_code(z), None);
            assert_eq!(TriggerDirection::from_code(z), None);
            assert_eq!(OrderStatus::from_code(z), None);
            assert_eq!(OrderReason::from_code(z), None);
            assert_eq!(OrderUpdateKind::from_code(z), None);
            assert_eq!(MatchingEventKind::from_code(z), None);
        }
        // gaps inside the reason table and just past the last code
        for z in [10u8, 19, 46] {
            assert_eq!(OrderReason::from_code(z), None);
        }
        assert_eq!(OrderUpdateKind::from_code(8), None);
        assert_eq!(MatchingEventKind::from_code(7), None);
        assert_eq!(OrderStatus::from_code(8), None);
        // names are exact, lowercase
        assert_eq!(OrderStatus::from_name("PARTIALLY_FILLED"), None);
        assert_eq!(Side::from_name(""), None);
        assert_eq!(Side::from_name("Buy"), None);
        assert_eq!(TimeInForce::from_name("GTC"), None);
    }

    #[test]
    fn side_opposite() {
        assert_eq!(Side::Buy.opposite(), Side::Sell);
        assert_eq!(Side::Sell.opposite(), Side::Buy);
    }

    #[test]
    fn reason_ranges_imply_status() {
        assert_eq!(OrderReason::IocRemainder.status(), OrderStatus::Canceled);
        assert_eq!(OrderReason::Triggered.status(), OrderStatus::Canceled);
        assert_eq!(OrderReason::InvalidSymbol.status(), OrderStatus::Rejected);
        assert_eq!(OrderReason::CircuitBreaker.status(), OrderStatus::Rejected);
        for c in 1u8..=255 {
            if let Some(r) = OrderReason::from_code(c) {
                let want = if c <= 9 {
                    OrderStatus::Canceled
                } else {
                    OrderStatus::Rejected
                };
                assert_eq!(r.status(), want, "reason {}", r.name());
            }
        }
    }

    #[test]
    fn status_terminality() {
        use OrderStatus::*;
        for s in [Filled, Canceled, Rejected] {
            assert!(s.is_terminal(), "{}", s.name());
            assert!(!s.is_live(), "{}", s.name());
        }
        for s in [Pending, Open, PartiallyFilled] {
            assert!(!s.is_terminal(), "{}", s.name());
            assert!(s.is_live(), "{}", s.name());
        }
        assert!(!Untriggered.is_terminal());
        assert!(!Untriggered.is_live());
        let live: Vec<u8> = (0u8..=255)
            .filter(|c| OrderStatus::from_code(*c).is_some_and(|s| s.is_live()))
            .collect();
        assert_eq!(live, LIVE_STATUS_CODES.to_vec());
    }

    #[test]
    fn order_flags_and_terms() {
        assert_eq!(OrderFlags::REDUCE_ONLY, 0x01);
        for mode in crate::MarginKind::ALL {
            let flags = OrderFlags(OrderFlags::REDUCE_ONLY).with_margin_mode(mode);
            assert_eq!(flags.margin_mode(), Some(mode));
            assert!(flags.reduce_only());
        }
        assert_eq!(OrderFlags(0).margin_mode(), None);
        assert_eq!(OrderFlags(6).margin_mode(), None);
        assert!(OrderFlags(OrderFlags::REDUCE_ONLY).reduce_only());
        assert!(OrderFlags(0xFF).reduce_only());
        assert!(!OrderFlags(0).reduce_only());
        assert!(!OrderFlags(0xFE).reduce_only());
        let t = OrderTerms {
            order_type: OrderType::Limit,
            time_in_force: TimeInForce::GTC,
            flags: OrderFlags(0),
            source: OrderSource::ApiRest,
        };
        let u = t; // Copy
        assert_eq!(t, u);
    }

    #[test]
    fn client_order_id_rules() {
        assert_eq!(
            ClientOrderId::parse("abc-1.2:x_Y").unwrap().as_str(),
            "abc-1.2:x_Y"
        );
        assert_eq!(ClientOrderId::parse("abc").unwrap().as_bytes(), b"abc");
        assert!(ClientOrderId::parse("a").is_ok());
        assert!(ClientOrderId::parse(&"a".repeat(32)).is_ok());
        assert_eq!(ClientOrderId::MAX_LEN, 32);
        for bad in ["", &"a".repeat(33), "é", "a b", "a/b"] {
            assert_eq!(
                ClientOrderId::parse(bad),
                Err(OrderReason::InvalidClientOrderId)
            );
        }
        let a = ClientOrderId::parse("x1").unwrap();
        assert_eq!(a, ClientOrderId::parse("x1").unwrap());
        assert_ne!(a, ClientOrderId::parse("x2").unwrap());
    }
}
