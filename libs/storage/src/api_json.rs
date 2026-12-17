//! Customer JSON for stored orders (D2): enums as names, amounts as
//! decimal strings, ids as strings, times as Unix milliseconds. The OMS and
//! the query service both serialize order rows with [`order_json`].

use lightning_domain::money::AmountAtoms;
use lightning_domain::user::models::{DbFill, DbOrder};
use lightning_model::{
    Liquidity, OrderFlags, OrderReason, OrderSource, OrderStatus, OrderType, Side, TimeInForce,
    TriggerDirection,
};
use serde_json::{Value, json};
use smallvec::SmallVec;

/// The name of a stored enum code; None for a code the model does not know.
fn name<T>(
    code: i16,
    from_code: fn(u8) -> Option<T>,
    name: fn(T) -> &'static str,
) -> Option<&'static str> {
    u8::try_from(code).ok().and_then(from_code).map(name)
}

fn decimal(atoms: i64) -> String {
    AmountAtoms::from_atoms(atoms).to_decimal_string()
}

/// One order as customers see it. No `user_id`, no freeze price.
pub fn order_json(o: &DbOrder) -> Value {
    json!({
        "order_id": o.id.to_string(),
        "client_order_id": o.client_order_id,
        "symbol": o.symbol,
        "side": name(o.side, Side::from_code, Side::name),
        "type": name(o.order_type, OrderType::from_code, OrderType::name),
        "time_in_force": name(o.time_in_force, TimeInForce::from_code, TimeInForce::name),
        "margin_mode": u8::try_from(o.flags).ok().and_then(|f| OrderFlags(f).margin_mode()),
        "reduce_only": u8::try_from(o.flags).is_ok_and(|f| OrderFlags(f).reduce_only()),
        "source": name(o.source, OrderSource::from_code, OrderSource::name),
        "price": o.price_atoms.map(decimal),
        "quantity": decimal(o.quantity_atoms),
        "filled_quantity": decimal(o.filled_atoms),
        "trigger_price": o.trigger_price_atoms.map(decimal),
        "trigger_direction": o.trigger_direction.and_then(|d| name(d, TriggerDirection::from_code, TriggerDirection::name)),
        "parent_order_id": o.parent_order_id.map(|id| id.to_string()),
        "status": name(o.status, OrderStatus::from_code, OrderStatus::name),
        "reason": o.reason.and_then(|r| name(r, OrderReason::from_code, OrderReason::name)),
        "created_at": o.created_at.timestamp_millis(),
        "updated_at": o.updated_at.timestamp_millis(),
    })
}

/// One fill (one side of a trade) as customers see it. Fees are charged in
/// the margin asset. No `user_id`.
pub fn fill_json(f: &DbFill, client_order_id: Option<&str>) -> Value {
    json!({
        "trade_id": f.trade_id.to_string(),
        "margin_mode": f.margin_mode.and_then(|v| u8::try_from(v).ok()).and_then(lightning_model::MarginKind::from_code),
        "symbol": f.symbol,
        "order_id": f.order_id.to_string(),
        "client_order_id": client_order_id,
        "side": name(f.side, Side::from_code, Side::name),
        "liquidity": name(f.liquidity, Liquidity::from_code, Liquidity::name),
        "price": decimal(f.price_atoms),
        "quantity": decimal(f.quantity_atoms),
        "fee": decimal(f.fee_atoms),
        "fee_asset": crate::pg::transfer_repository::TRANSFER_ASSET,
        "realized_pnl": decimal(f.realized_pnl_atoms),
        "time": f.created_at.timestamp_millis(),
    })
}

/// The status codes a `status=` filter selects: `open` = live (1, 2, 3),
/// `history` = terminal (4, 5, 6), any `OrderStatus` name = that code.
/// None for anything else (the caller answers 400).
pub fn parse_status_filter(s: &str) -> Option<SmallVec<[i16; 3]>> {
    match s {
        "open" => Some(SmallVec::from_buf([1, 2, 3])),
        "history" => Some(SmallVec::from_buf([4, 5, 6])),
        name => {
            OrderStatus::from_name(name).map(|st| SmallVec::from_slice(&[i16::from(st.code())]))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn row() -> DbOrder {
        DbOrder {
            id: 42,
            user_id: 7,
            trading_account_no: 0,
            symbol: "BTC_USDT".into(),
            side: 2,
            order_type: 1,
            time_in_force: 4,
            flags: 5,
            source: 3,
            price_atoms: Some(6_500_000_000_000),
            quantity_atoms: 1_000_000,
            filled_atoms: 250_000,
            trigger_price_atoms: Some(6_400_050_000_000),
            trigger_direction: Some(2),
            parent_order_id: Some(41),
            status: 3,
            reason: None,
            client_order_id: Some("abc-1".into()),
            created_at: chrono::Utc.timestamp_millis_opt(1_700_000_000_123).unwrap(),
            updated_at: chrono::Utc.timestamp_millis_opt(1_700_000_000_456).unwrap(),
        }
    }

    #[test]
    fn order_json_has_exactly_the_customer_keys() {
        let v = order_json(&row());
        assert_eq!(
            v,
            json!({
                "order_id": "42",
                "client_order_id": "abc-1",
                "symbol": "BTC_USDT",
                "side": "sell",
                "type": "limit",
                "time_in_force": "post_only",
                "reduce_only": true,
                "margin_mode": "isolated",
                "source": "trigger",
                "price": "65000",
                "quantity": "0.01",
                "filled_quantity": "0.0025",
                "trigger_price": "64000.5",
                "trigger_direction": "falling",
                "parent_order_id": "41",
                "status": "partially_filled",
                "reason": null,
                "created_at": 1_700_000_000_123i64,
                "updated_at": 1_700_000_000_456i64,
            })
        );
        assert!(v.get("user_id").is_none());
    }

    #[test]
    fn fill_json_has_exactly_the_customer_keys() {
        let f = DbFill {
            margin_mode: None,
            symbol: "BTC_USDT".into(),
            trade_id: 9_007_199_254_740_993,
            liquidity: 1,
            order_id: 42,
            user_id: 7,
            trading_account_no: 0,
            side: 1,
            price_atoms: 6_500_000_000_000,
            quantity_atoms: 250_000,
            fee_atoms: -16_250,
            realized_pnl_atoms: 150_000_000,
            created_at: chrono::Utc.timestamp_millis_opt(1_700_000_000_123).unwrap(),
        };
        let v = fill_json(&f, Some("abc-1"));
        assert_eq!(
            v,
            json!({
                "trade_id": "9007199254740993",
                "symbol": "BTC_USDT",
                "order_id": "42",
                "client_order_id": "abc-1",
                "side": "buy",
                "liquidity": "maker",
                "price": "65000",
                "quantity": "0.0025",
                "fee": "-0.0001625",
                "fee_asset": "USDT",
                "margin_mode": null,
                "realized_pnl": "1.5",
                "time": 1_700_000_000_123i64,
            })
        );
        assert!(fill_json(&f, None)["client_order_id"].is_null());
    }

    #[test]
    fn order_json_nulls_and_reason_names() {
        let mut o = row();
        o.price_atoms = None;
        o.trigger_price_atoms = None;
        o.trigger_direction = None;
        o.parent_order_id = None;
        o.client_order_id = None;
        o.flags = 0;
        o.status = 5;
        o.reason = Some(9);
        let v = order_json(&o);
        for key in [
            "price",
            "trigger_price",
            "trigger_direction",
            "parent_order_id",
            "client_order_id",
        ] {
            assert!(v[key].is_null(), "{key} must be null");
        }
        assert_eq!(v["reduce_only"], false);
        assert_eq!(v.get("margin_mode"), Some(&Value::Null));
        assert_eq!(v["status"], "canceled");
        assert_eq!(v["reason"], "triggered");
    }

    #[test]
    fn status_filter_aliases_names_and_refusals() {
        assert_eq!(parse_status_filter("open").unwrap().as_slice(), &[1, 2, 3]);
        assert_eq!(
            parse_status_filter("history").unwrap().as_slice(),
            &[4, 5, 6]
        );
        assert_eq!(parse_status_filter("untriggered").unwrap().as_slice(), &[7]);
        assert_eq!(
            parse_status_filter("partially_filled").unwrap().as_slice(),
            &[3]
        );
        for bad in ["", "CANCELED", "cancelled", "3", "open "] {
            assert!(
                parse_status_filter(bad).is_none(),
                "{bad:?} must be refused"
            );
        }
    }
}
