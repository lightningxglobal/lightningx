use super::*;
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
