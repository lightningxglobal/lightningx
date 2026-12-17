use super::*;
use lightning_catalog::{Asset, Instrument, Rules};

fn draft() -> Instrument {
    Instrument {
        symbol: "ABC_USDT".into(),
        display_name: "ABC".into(),
        underlying_asset_id: 1,
        quote_asset_id: 2,
        settlement_asset_id: 2,
        margin_asset_id: 2,
        qty_unit: "BASE_ASSET".into(),
        multiplier: "1".into(),
        multiplier_asset_id: 1,
        product_type: "PERPETUAL".into(),
        payoff_type: "LINEAR".into(),
        price_scale: 2,
        qty_scale: 6,
        matcher_instance_id: Some(1),
        lifecycle: "PRELISTED".into(),
        trading_mode: "HALTED".into(),
        rules: Some(Rules {
            tick_size: "0.05".into(),
            min_price: "0.1".into(),
            limit_qty_step: "0.001".into(),
            limit_min_qty: "0.002".into(),
            market_qty_step: "0.001".into(),
            market_min_qty: "0.001".into(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn quantity_and_price_grids_are_exact() {
    let mut i = draft();
    assert!(validate::rules(&i).is_ok());
    i.rules.as_mut().unwrap().limit_min_qty = "0.0015".into();
    assert!(validate::rules(&i).is_err());
    i.rules.as_mut().unwrap().limit_min_qty = "0.001".into();
    i.rules.as_mut().unwrap().max_price = Some("1.01".into());
    assert!(validate::rules(&i).is_err());
}

#[test]
fn lifecycle_requires_halt_before_delisting_and_cannot_relist() {
    let mut i = draft();
    assert!(transition(&mut i, "resume").is_err());
    transition(&mut i, "list").unwrap();
    assert_eq!(i.trading_mode, "OPEN");
    assert!(transition(&mut i, "delist").is_err());
    for op in ["close-only", "resume", "halt", "delist"] {
        transition(&mut i, op).unwrap();
    }
    assert_eq!(i.lifecycle, "DELISTED");
    assert!(transition(&mut i, "list").is_err());
}

#[test]
fn asset_precision_and_codes_are_checked() {
    let mut a = Asset {
        code: "ABC".into(),
        name: "ABC".into(),
        scale: 8,
        display_scale: 9,
        ..Default::default()
    };
    assert!(validate::asset(&a).is_err());
    a.display_scale = 4;
    assert!(validate::asset(&a).is_ok());
    a.code = "abc".into();
    assert!(validate::asset(&a).is_err());
}

#[test]
fn invalid_tiers_and_funding_are_rejected() {
    let mut i = draft();
    i.risk_tiers.push(RiskTier {
        tier: 1,
        max_notional: "100".into(),
        max_leverage: 10,
        initial_margin_rate: "0.1".into(),
        maintenance_margin_rate: "0.2".into(),
        maintenance_margin_deduction: "0".into(),
    });
    assert!(validate::rules(&i).is_err());
    i.risk_tiers[0].maintenance_margin_rate = "0.05".into();
    assert!(validate::rules(&i).is_ok());
    i.funding = Some(Funding::default());
    assert!(validate::rules(&i).is_err());
}

#[test]
fn unsupported_products_and_disabled_assets_cannot_list() {
    let mut i = draft();
    let mut assets = [
        Asset {
            code: "ABC".into(),
            asset_id: 1,
            active: true,
            scale: 8,
            ..Default::default()
        },
        Asset {
            code: "USDT".into(),
            asset_id: 2,
            active: true,
            scale: 8,
            ..Default::default()
        },
    ];
    assert!(validate::definition(&i, &assets).is_ok());
    assets[1].active = false;
    assert!(validate::definition(&i, &assets).is_err());
    assets[1].active = true;
    i.payoff_type = "INVERSE".into();
    assert!(validate::definition(&i, &assets).is_err());
    i.matcher_instance_id = None;
    assert!(transition(&mut i, "list").is_err());
}

#[test]
fn catalog_operation_id_and_version_are_paired() {
    let mut h = axum::http::HeaderMap::new();
    assert!(receipt::identity(&h).unwrap().is_none());
    h.insert("x-operation-id", "bad".parse().unwrap());
    assert!(receipt::identity(&h).is_err());
    h.insert(
        "x-operation-id",
        "1234567890abcdef1234567890abcdef".parse().unwrap(),
    );
    assert!(receipt::identity(&h).is_err());
    h.insert("x-catalog-version", "3".parse().unwrap());
    assert_eq!(receipt::identity(&h).unwrap().unwrap().1, 3);
}
