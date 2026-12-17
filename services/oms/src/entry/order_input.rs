//! A customer's new-order request as REST, WS JSON and WS binary deliver
//! it, and the checks every entry path runs on it before anything else.

use lightning_domain::money::AmountAtoms;
use lightning_domain::symbol_rules::FixedOrderShape;
use lightning_model::{ClientOrderId, OrderReason, OrderSource, OrderTerms, Side};
use serde_json::Value;

/// A customer price / quantity / amount field. Customer JSON carries these
/// only as decimal strings: a JSON number, or a string that is not a
/// decimal, is `Invalid`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Amount {
    Absent,
    Value(AmountAtoms),
    Invalid,
}

impl Amount {
    pub(crate) fn from_json(value: Option<&Value>) -> Amount {
        match value {
            None | Some(Value::Null) => Amount::Absent,
            Some(Value::String(s)) => Amount::from_str(s),
            Some(_) => Amount::Invalid,
        }
    }

    pub(crate) fn from_str(s: &str) -> Amount {
        AmountAtoms::from_decimal_str(s).map_or(Amount::Invalid, Amount::Value)
    }

    /// An optional field: `Err` only when present and not a decimal string.
    pub(crate) fn optional(self) -> Result<Option<AmountAtoms>, ()> {
        match self {
            Amount::Absent => Ok(None),
            Amount::Value(v) => Ok(Some(v)),
            Amount::Invalid => Err(()),
        }
    }
}

pub(crate) fn margin_mode(value: Option<&Value>) -> Result<lightning_model::MarginKind, OrderReason> {
    use lightning_model::MarginKind;
    match value {
        None => Err(OrderReason::MarginModeRequired),
        Some(value) => match value.as_str() {
            Some("cross") => Ok(MarginKind::Cross),
            Some("isolated") => Ok(MarginKind::Isolated),
            _ => Err(OrderReason::InvalidMarginMode),
        },
    }
}

/// A new order as a customer sent it.
#[derive(Debug, Clone)]
pub(crate) struct PlaceOrderInput {
    /// Raw; `Some("")` also stands for a client order id that was not a
    /// string (both are invalid).
    pub(crate) client_order_id: Option<String>,
    pub(crate) symbol: String,
    pub(crate) side: String,
    pub(crate) order_type: String,
    pub(crate) time_in_force: Option<String>,
    pub(crate) price: Amount,
    pub(crate) qty: Amount,
    pub(crate) reduce_only: bool,
    pub(crate) mode: Result<lightning_model::MarginKind, OrderReason>,
}

impl PlaceOrderInput {
    /// The client order id alone, for a rejection that comes before the
    /// rest is read. `Err` for an invalid one.
    pub(crate) fn client_order_id(&self) -> Result<Option<ClientOrderId>, OrderReason> {
        self.client_order_id
            .as_deref()
            .map(ClientOrderId::parse)
            .transpose()
    }

    /// One order of a WS `place_orders` batch (same fields as `place_order`).
    pub(crate) fn from_json(v: &Value) -> PlaceOrderInput {
        let text = |key: &str| v.get(key).and_then(Value::as_str).map(str::to_owned);
        PlaceOrderInput {
            client_order_id: v
                .get("client_order_id")
                .map(|c| c.as_str().unwrap_or("").to_owned()),
            symbol: text("symbol").unwrap_or_default(),
            side: text("side").unwrap_or_default(),
            order_type: text("order_type").unwrap_or_else(|| "limit".to_owned()),
            time_in_force: text("time_in_force").map(|s| s.to_ascii_lowercase()),
            price: Amount::from_json(v.get("price")),
            qty: Amount::from_json(v.get("qty").or_else(|| v.get("quantity"))),
            reduce_only: v.get("reduce_only").and_then(Value::as_bool).unwrap_or(false),
            mode: if v.get("reduce_only").is_some_and(|x| !x.is_boolean()) {
                Err(OrderReason::InvalidOrderType)
            } else {
                margin_mode(v.get("margin_mode"))
            },
        }
    }
}

/// An order that passed the request checks.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CheckedOrder {
    pub(crate) client_order_id: Option<ClientOrderId>,
    pub(crate) side: Side,
    pub(crate) terms: OrderTerms,
    pub(crate) shape: FixedOrderShape,
    pub(crate) qty: AmountAtoms,
}

/// The request checks shared by every entry path, in this order: client
/// order id, symbol, side, order type, price, quantity, grid and minimum
/// notional. A rejection carries the reason and the client order id when
/// that one was valid.
pub(crate) fn check_order(
    input: &PlaceOrderInput,
    source: OrderSource,
) -> Result<CheckedOrder, (OrderReason, Option<ClientOrderId>)> {
    let client_order_id = input.client_order_id().map_err(|reason| (reason, None))?;
    let reject = |reason| (reason, client_order_id);
    lightning_domain::symbol_rules::validate_symbol(&input.symbol).map_err(reject)?;
    if lightning_domain::symbol_rules::SymbolRules::try_for_symbol(&input.symbol).is_none() {
        return Err(reject(OrderReason::InvalidSymbol));
    }
    let side = Side::from_name(&input.side).ok_or(reject(OrderReason::InvalidSide))?;
    let mut terms = lightning_domain::order_terms::order_terms_from_request(
        &input.order_type,
        input.time_in_force.as_deref(),
        input.reduce_only,
        source,
    )
    .map_err(reject)?;
    let price = input
        .price
        .optional()
        .map_err(|()| reject(OrderReason::InvalidPrice))?;
    let Amount::Value(qty) = input.qty else {
        return Err(reject(OrderReason::InvalidQuantity));
    };
    let shape = lightning_domain::symbol_rules::normalize_order_shape(
        &input.symbol,
        &input.order_type,
        price,
        qty,
    )
    .map_err(reject)?;
    terms.flags = terms.flags.with_margin_mode(input.mode.map_err(reject)?);
    Ok(CheckedOrder {
        client_order_id,
        side,
        terms,
        shape,
        qty,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn input(v: Value) -> PlaceOrderInput {
        PlaceOrderInput::from_json(&v)
    }

    #[test]
    fn ws_requires_explicit_mode_and_preserves_isolated_close() {
        let mut v = json!({"symbol":"BTC_USDT","side":"sell","price":"50000","qty":"0.01"});
        let check = |v: &Value| check_order(&PlaceOrderInput::from_json(v), OrderSource::ApiWs);
        assert_eq!(check(&v).unwrap_err().0, OrderReason::MarginModeRequired);
        v["margin_mode"] = json!("portfolio");
        assert_eq!(check(&v).unwrap_err().0, OrderReason::InvalidMarginMode);
        v["margin_mode"] = json!("isolated");
        v["reduce_only"] = json!(true);
        let flags = check(&v).unwrap().terms.flags;
        assert_eq!(flags.margin_mode(), Some(lightning_model::MarginKind::Isolated));
        assert!(flags.reduce_only());
    }

    #[test]
    fn amounts_are_decimal_strings_only() {
        assert_eq!(Amount::from_json(None), Amount::Absent);
        assert_eq!(Amount::from_json(Some(&json!(null))), Amount::Absent);
        assert_eq!(
            Amount::from_json(Some(&json!("1.5"))),
            Amount::Value(AmountAtoms::from_atoms(150_000_000))
        );
        assert_eq!(Amount::from_json(Some(&json!(1.5))), Amount::Invalid);
        assert_eq!(Amount::from_json(Some(&json!("1.5x"))), Amount::Invalid);
        assert_eq!(Amount::from_json(Some(&json!(["1"]))), Amount::Invalid);
    }

    #[test]
    fn checks_run_in_order_and_keep_a_valid_client_order_id() {
        let ok = json!({"margin_mode":"cross","client_order_id": "k1", "symbol": "BTC_USDT", "side": "buy",
                        "order_type": "limit", "price": "50000", "qty": "0.01"});
        let order = check_order(&input(ok.clone()), OrderSource::ApiWs).unwrap();
        assert_eq!(order.shape.price_ticks, Some(5_000_000));
        assert_eq!(order.client_order_id.unwrap().as_str(), "k1");
        let coid = ClientOrderId::parse("k1").ok();
        let with = |key: &str, value: Value| {
            let mut v = ok.clone();
            v[key] = value;
            check_order(&input(v), OrderSource::ApiWs).unwrap_err()
        };
        assert_eq!(
            with("client_order_id", json!("a b")),
            (OrderReason::InvalidClientOrderId, None)
        );
        assert_eq!(
            with("client_order_id", json!(7)),
            (OrderReason::InvalidClientOrderId, None)
        );
        assert_eq!(
            with("symbol", json!("ZZZ_USDT")),
            (OrderReason::InvalidSymbol, coid)
        );
        assert_eq!(
            with("side", json!("long")),
            (OrderReason::InvalidSide, coid)
        );
        assert_eq!(
            with("order_type", json!("stop")),
            (OrderReason::InvalidOrderType, coid)
        );
        assert_eq!(
            with("price", json!(50000)),
            (OrderReason::InvalidPrice, coid)
        );
        assert_eq!(
            with("price", json!("50000.001")),
            (OrderReason::InvalidPrice, coid)
        );
        assert_eq!(
            with("qty", json!(0.01)),
            (OrderReason::InvalidQuantity, coid)
        );
        assert_eq!(
            with("qty", json!("0")),
            (OrderReason::InvalidQuantity, coid)
        );
        assert_eq!(
            with("qty", json!("0.00001")),
            (OrderReason::BelowMinNotional, coid)
        );
        let mut no_qty = ok.clone();
        no_qty.as_object_mut().unwrap().remove("qty");
        assert_eq!(
            check_order(&input(no_qty), OrderSource::ApiWs).unwrap_err(),
            (OrderReason::InvalidQuantity, coid)
        );
    }
}
