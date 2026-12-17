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

#[tokio::test]
#[ignore = "needs isolated ADMIN_TEST_DATABASE_URL"]
async fn refresh_progress_without_duplicate_audit() {
    let pool = PgPool::connect(&std::env::var("ADMIN_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("../migrations/001_console.sql"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("../migrations/002_operations.sql"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql("INSERT INTO admin_operators(name,password_hash,factor) VALUES ('drill','disabled','test');
        INSERT INTO admin_operations(operation_id,operator,idem_key,fingerprint,action,target,reason,ticket,state)
        VALUES('abc','drill','key','test','matcher.write','matchers/btc/role/a/1/','test','','pending')").execute(&pool).await.unwrap();
    let mut record = Record {
        operation_id: "abc".into(),
        target: String::new(),
        fingerprint: vec![],
        state: "pending".into(),
        receipt: None,
    };
    finish(&pool, &mut record, "unknown", None).await.unwrap();
    let progress = json!({"phase":"replace_old"});
    finish(&pool, &mut record, "unknown", Some(progress.clone()))
        .await
        .unwrap();
    finish(&pool, &mut record, "unknown", None).await.unwrap();
    assert_eq!(record.receipt, Some(progress));
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM admin_audit_events WHERE operation_id='abc'"
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        1
    );
    sqlx::raw_sql("DELETE FROM admin_audit_events WHERE operation_id='abc'; DELETE FROM admin_operations WHERE operation_id='abc'; DELETE FROM admin_operators WHERE name='drill'").execute(&pool).await.unwrap();
}
