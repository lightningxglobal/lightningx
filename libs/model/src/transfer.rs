/// Defines a `#[repr(u8)]` enum with stable numeric codes and snake_case names.
/// Codes are never renumbered or reused.
macro_rules! coded_enum {
    ($(#[$m:meta])* $name:ident { $($variant:ident = $code:literal => $text:literal),+ $(,)? }) => {
        $(#[$m])*
        #[repr(u8)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $name {
            $($variant = $code),+
        }

        impl $name {
            pub fn code(self) -> u8 {
                self as u8
            }

            pub fn from_code(code: u8) -> Option<Self> {
                match code {
                    $($code => Some(Self::$variant),)+
                    _ => None,
                }
            }

            pub fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }
        }
    };
}

coded_enum! {
    /// Which way funds move between the funding and trading accounts.
    TransferDirection {
        ToTrading = 1 => "to_trading",
        ToFunding = 2 => "to_funding",
    }
}

coded_enum! {
    TransferStatus {
        Pending = 1 => "pending",
        Done = 2 => "done",
        Rejected = 3 => "rejected",
    }
}

coded_enum! {
    TransferRejectReason {
        InsufficientFunding = 1 => "insufficient_funding",
        InsufficientTransferable = 2 => "insufficient_transferable",
        AccountRestricted = 3 => "account_restricted",
        InvalidAmount = 4 => "invalid_amount",
        UnknownAccount = 5 => "unknown_account",
        NoMarkPrice = 6 => "no_mark_price",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TradingAccountNo;

    #[test]
    fn codes_are_stable() {
        let dirs = [(TransferDirection::ToTrading, 1, "to_trading"), (TransferDirection::ToFunding, 2, "to_funding")];
        for (v, c, n) in dirs {
            assert_eq!(v.code(), c);
            assert_eq!(TransferDirection::from_code(c), Some(v));
            assert_eq!(v.name(), n);
        }
        let st = [(TransferStatus::Pending, 1, "pending"), (TransferStatus::Done, 2, "done"), (TransferStatus::Rejected, 3, "rejected")];
        for (v, c, n) in st {
            assert_eq!(v.code(), c);
            assert_eq!(TransferStatus::from_code(c), Some(v));
            assert_eq!(v.name(), n);
        }
        let rr = [
            (TransferRejectReason::InsufficientFunding, 1, "insufficient_funding"),
            (TransferRejectReason::InsufficientTransferable, 2, "insufficient_transferable"),
            (TransferRejectReason::AccountRestricted, 3, "account_restricted"),
            (TransferRejectReason::InvalidAmount, 4, "invalid_amount"),
            (TransferRejectReason::UnknownAccount, 5, "unknown_account"),
            (TransferRejectReason::NoMarkPrice, 6, "no_mark_price"),
        ];
        for (v, c, n) in rr {
            assert_eq!(v.code(), c);
            assert_eq!(TransferRejectReason::from_code(c), Some(v));
            assert_eq!(v.name(), n);
        }
        for z in [0u8, 200] {
            assert_eq!(TransferDirection::from_code(z), None);
            assert_eq!(TransferStatus::from_code(z), None);
            assert_eq!(TransferRejectReason::from_code(z), None);
        }
        assert_eq!(TradingAccountNo::DEFAULT, TradingAccountNo(0));
        assert_eq!(TradingAccountNo::default(), TradingAccountNo::DEFAULT);
    }
}
