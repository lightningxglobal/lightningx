use crate::codes::coded_enum;

coded_enum! {
    /// Which side of a trade an order was: the resting order (maker) or
    /// the incoming one (taker).
    Liquidity {
        Maker = 1 => "maker",
        Taker = 2 => "taker",
    }
}

/// Fee rates are integer millionths: `fee_atoms = notional_atoms × rate /
/// FEE_RATE_SCALE` (design D6). Negative rates are maker rebates.
pub const FEE_RATE_SCALE: i64 = 1_000_000;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn liquidity_codes_are_stable() {
        for (v, c, n) in [
            (Liquidity::Maker, 1, "maker"),
            (Liquidity::Taker, 2, "taker"),
        ] {
            assert_eq!(v.code(), c);
            assert_eq!(Liquidity::from_code(c), Some(v));
            assert_eq!(v.name(), n);
            assert_eq!(Liquidity::from_name(n), Some(v));
        }
        assert_eq!(Liquidity::from_code(0), None);
        assert_eq!(Liquidity::from_code(3), None);
        assert_eq!(FEE_RATE_SCALE, 1_000_000);
    }
}
