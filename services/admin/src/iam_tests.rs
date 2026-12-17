use super::*;

#[test]
fn custom_roles_cannot_grant_iam_or_reserved_features() {
    for id in ["iam", "later.read", "not-a-feature"] {
        assert!(custom(&json!([{"id":id,"tier":"write"}])).is_err());
    }
    assert!(custom(&json!([{"id":"risk.view","tier":"read"}])).is_ok());
    assert!(custom(&json!([{"id":"risk.view","tier":"write"}])).is_err());
}

#[test]
fn invalid_or_global_sources_are_rejected() {
    for bad in ["bad", "0.0.0.0/0", "::/0", "10.0.0.0/33"] {
        assert!(sources(&[bad.to_string()]).is_err());
    }
    assert!(sources(&[]).is_err());
    assert!(sources(&["127.0.0.1".into(), "10.1.0.0/16".into()]).is_ok());
}

#[test]
fn operator_names_are_addressable_and_old_uppercase_logins_remain_manageable() {
    assert!(addressable("Admin"));
    assert!(!name_ok("Admin"));
    assert!(name_ok("alice.ops"));
    for bad in [".", "..", "x/y", ""] {
        assert!(!addressable(bad));
    }
}
