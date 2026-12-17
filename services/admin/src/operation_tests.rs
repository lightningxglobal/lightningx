use super::*;

#[test]
fn operation_identity_covers_method_target_and_parameters() {
    let a = json!({"reason":"scheduled","body":{"enabled":true,"id":4}});
    let same = json!({"body":{"id":4,"enabled":true},"reason":"scheduled"});
    let id = fingerprint("POST", "assets", &a);
    assert_eq!(id, fingerprint("POST", "assets", &same));
    assert_ne!(id, fingerprint("PUT", "assets", &a));
    assert_ne!(id, fingerprint("POST", "assets/2", &a));
    assert_ne!(
        id,
        fingerprint("POST", "assets", &json!({"reason":"other"}))
    );
}

#[test]
fn catalog_authority_is_per_action() {
    use axum::http::Method;
    assert_eq!(
        catalog::permission(&Method::POST, "instruments/4/resume"),
        Some("trading.resume")
    );
    assert_eq!(
        catalog::permission(&Method::POST, "instruments/4/halt"),
        Some("trading.halt")
    );
    assert_eq!(
        catalog::permission(&Method::POST, "instruments/4/unknown"),
        None
    );
    assert_eq!(
        catalog::permission(&Method::POST, "assets"),
        Some("instrument.asset.register")
    );
    assert_eq!(
        catalog::permission(&Method::PUT, "assets/2"),
        Some("instrument.asset.register")
    );
}
