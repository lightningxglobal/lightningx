//! Order terms of an entry request: the request's `order_type` (and the WS
//! `time_in_force`) mapped onto the model's type / time-in-force pair.

use lightning_model::{OrderFlags, OrderReason, OrderSource, OrderTerms, OrderType, TimeInForce};

/// `"limit" | "gtc"` → limit GTC, `"ioc"` / `"fok"` / `"post_only"` → limit
/// with that time-in-force, `"market"` → market IOC. A WS `time_in_force`
/// (`ioc`, `fok`, `post_only`, `gtc`; any case) overrides the GTC of a plain
/// limit; any other value leaves it GTC. Any other `order_type` is
/// `InvalidOrderType`.
pub fn order_terms_from_request(
    order_type: &str,
    time_in_force: Option<&str>,
    reduce_only: bool,
    source: OrderSource,
) -> Result<OrderTerms, OrderReason> {
    let (order_type, time_in_force) = match order_type {
        "limit" | "gtc" => {
            let tif = [TimeInForce::IOC, TimeInForce::FOK, TimeInForce::PostOnly]
                .into_iter()
                .find(|tif| time_in_force.is_some_and(|name| name.eq_ignore_ascii_case(tif.name())))
                .unwrap_or(TimeInForce::GTC);
            (OrderType::Limit, tif)
        }
        "ioc" => (OrderType::Limit, TimeInForce::IOC),
        "fok" => (OrderType::Limit, TimeInForce::FOK),
        "post_only" => (OrderType::Limit, TimeInForce::PostOnly),
        "market" => (OrderType::Market, TimeInForce::IOC),
        _ => return Err(OrderReason::InvalidOrderType),
    };
    let flags = OrderFlags(if reduce_only {
        OrderFlags::REDUCE_ONLY
    } else {
        0
    });
    Ok(OrderTerms {
        order_type,
        time_in_force,
        flags,
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terms(
        order_type: OrderType,
        time_in_force: TimeInForce,
        flags: u8,
        source: OrderSource,
    ) -> OrderTerms {
        OrderTerms {
            order_type,
            time_in_force,
            flags: OrderFlags(flags),
            source,
        }
    }

    #[test]
    fn order_types_map_to_type_and_time_in_force() {
        use OrderSource::{ApiRest, ApiWs};
        use OrderType::{Limit, Market};
        use TimeInForce::{FOK, GTC, IOC, PostOnly};
        let cases = [
            ("limit", Limit, GTC),
            ("gtc", Limit, GTC),
            ("ioc", Limit, IOC),
            ("fok", Limit, FOK),
            ("post_only", Limit, PostOnly),
            ("market", Market, IOC),
        ];
        for (name, order_type, tif) in cases {
            assert_eq!(
                order_terms_from_request(name, None, false, ApiRest),
                Ok(terms(order_type, tif, 0, ApiRest)),
                "{name}"
            );
        }
        assert_eq!(
            order_terms_from_request("market", None, true, ApiWs),
            Ok(terms(Market, IOC, OrderFlags::REDUCE_ONLY, ApiWs)),
        );
    }

    #[test]
    fn ws_time_in_force_overrides_a_plain_limit_only() {
        use OrderSource::ApiWs;
        let tif = |order_type, tif| {
            order_terms_from_request(order_type, Some(tif), false, ApiWs).map(|t| t.time_in_force)
        };
        assert_eq!(tif("limit", "ioc"), Ok(TimeInForce::IOC));
        assert_eq!(tif("limit", "FOK"), Ok(TimeInForce::FOK));
        assert_eq!(tif("gtc", "post_only"), Ok(TimeInForce::PostOnly));
        assert_eq!(tif("limit", "gtc"), Ok(TimeInForce::GTC));
        assert_eq!(
            tif("limit", "bogus"),
            Ok(TimeInForce::GTC),
            "as before: an unknown value is ignored"
        );
        assert_eq!(
            tif("market", "gtc"),
            Ok(TimeInForce::IOC),
            "market is always IOC"
        );
        assert_eq!(tif("fok", "ioc"), Ok(TimeInForce::FOK));
    }

    #[test]
    fn unknown_order_type_is_invalid_order_type() {
        for name in ["", "stop", "LIMIT", "trigger-market", "liq-buy"] {
            assert_eq!(
                order_terms_from_request(name, None, false, OrderSource::ApiRest),
                Err(OrderReason::InvalidOrderType),
                "{name:?}",
            );
        }
    }
}
