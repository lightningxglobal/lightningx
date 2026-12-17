use super::*;

#[test]
fn admin_factor_is_bound_to_the_operator_and_single_use() {
    let seed = b"12345678901234567890";
    let key = [42; 32];
    let sealed = credentials::seal(&key, "alice", seed).unwrap();
    assert!(credentials::open(&key, "bob", &sealed).is_err());
    let plain = credentials::open(&key, "alice", &sealed).unwrap();
    assert_eq!(credentials::matching_step(&plain, "287082", 1, -1), Some(1));
    assert_eq!(credentials::matching_step(&plain, "287082", 1, 1), None);
}

#[test]
fn viewer_cannot_escalate_by_supplying_a_write_role_name() {
    let view = roles::effective(&[serde_json::json!({"base":"read","iam":"read"})]).unwrap();
    assert!(view.permissions.contains("iam.read"));
    assert!(!view.permissions.contains("iam.write"));
    assert!(roles::effective(&[serde_json::json!({"iam":"super-admin"})]).is_err());
}

#[test]
fn built_in_roles_use_valid_tiers() {
    for (name, grants) in &roles::CATALOG.roles {
        roles::effective(std::slice::from_ref(grants)).unwrap_or_else(|e| panic!("{name}: {e}"));
    }
}
fn allowed(method: &Method, path: &str) -> bool {
    catalog::permission(method, path).is_some()
}
use axum::http::Method;
#[test]
fn admin_only_forwards_catalog_writes() {
    assert!(allowed(&Method::POST, "instruments/1/close-only"));
    assert!(allowed(&Method::PUT, "instruments/2/risk-tiers"));
    assert!(allowed(&Method::POST, "assets"));
    for path in [
        "instruments/../halt",
        "instruments/1/delete",
        "debug",
        "assets/0",
        "instruments/1/../../x",
    ] {
        assert!(!allowed(&Method::POST, path));
    }
    assert!(!allowed(&Method::DELETE, "instruments/1"));
}

#[test]
fn administrative_catalog_retains_delisted_instruments_and_exact_ticks() {
    let mut c = lightning_catalog::Catalog {
        version: 17,
        ..Default::default()
    };
    c.instruments.push(lightning_catalog::Instrument {
        instrument_id: 7,
        lifecycle: "DELISTED".into(),
        rules: Some(lightning_catalog::Rules {
            tick_size: "0.00000001".into(),
            ..Default::default()
        }),
        ..Default::default()
    });
    let view = catalog::view(&c, true);
    assert_eq!(view["items"][0]["status"], "delisted");
    assert_eq!(view["items"][0]["tick"], "0.00000001");
    assert_eq!(view["catalog"]["instruments"][0]["instrument_id"], 7);
    assert_eq!(view["release_id"], "17");
}
