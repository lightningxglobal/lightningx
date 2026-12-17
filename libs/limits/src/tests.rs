use super::*;
use serde_json::json;
fn policy() -> Policy {
    Policy::parse(&json!({"version":1,"trusted_proxies":["127.0.0.1"],"deny":["10.0.0.0/8","::1"],"users":{"3":["192.168.0.0/16"],"4":[]},"keys":{(key_id("demo")):["192.168.1.1"]},
 "order_rate_limit":{"enabled":true,"default":{"orders_10s":64,"orders_60s":80},"tiers":{"vip":{"orders_10s":80,"orders_60s":90}},"user_tiers":{"3":"vip","5":"vip"},"overrides":[{"user_id":5,"orders_10s":2,"orders_60s":4}]}}).to_string()).unwrap()
}
#[test]
fn windows() {
    let p = policy();
    let mut w = Book::default();
    assert!(w.admit(&p, 1, 64, 61));
    assert!(!w.admit(&p, 1, 1, 69));
    assert!(!w.admit(&p, 1, 64, 70));
    assert!(w.admit(&p, 1, 16, 70));
    assert!(!w.admit(&p, 1, 1, 80));
    assert!(!w.admit(&p, 1, 1, 59));
    assert!(w.admit(&p, 1, 64, 120));
    assert!(w.admit(&p, 3, 80, 120));
    assert!(!w.admit(&p, 5, 3, 120));
    assert!(w.admit(&p, 5, 2, 120));
    assert_eq!(std::mem::size_of::<Window>(), 16);
}
#[test]
fn ip() {
    let p = policy();
    let key = key_id("demo");
    let check = |ip: &str, u, k| p.allows(ip.parse().unwrap(), u, k);
    assert!(!check("::ffff:10.0.0.1", None, None));
    assert!(!check("::1", None, None));
    assert!(!check("192.168.1.1", Some(4), None));
    assert!(check("192.168.1.2", Some(3), None));
    assert!(!check("192.168.1.2", Some(3), Some(&key)));
    assert!(check("192.168.1.1", Some(3), Some(&key)));
    let mut h = axum::http::HeaderMap::new();
    assert!(p.source("127.0.0.1".parse().unwrap(), &h).is_none());
    h.insert("x-real-ip", "192.168.1.1".parse().unwrap());
    assert_eq!(
        p.source("10.0.0.1".parse().unwrap(), &h)
            .unwrap()
            .to_string(),
        "10.0.0.1"
    );
    assert_eq!(
        p.source("127.0.0.1".parse().unwrap(), &h)
            .unwrap()
            .to_string(),
        "192.168.1.1"
    );
}

#[test]
fn handoff_keeps_usage_under_new_policy() {
    let mut b = Book::default();
    assert!(b.admit(&policy(), 1, 32, 61));
    assert!(b.admit(&policy(), 2, 40, 61));
    let mut restored = Book::default();
    restored
        .extend_owned(
            serde_json::from_slice(&serde_json::to_vec(&b).unwrap()).unwrap(),
            |_| true,
        )
        .unwrap();
    let mut parts = restored.partition(2, |uid| uid as usize % 2);
    let lower=Policy::parse(r#"{"version":2,"order_rate_limit":{"enabled":true,"default":{"orders_10s":33,"orders_60s":80}}}"#).unwrap();
    assert!(!parts[0].admit(&lower, 2, 1, 61));
    assert!(parts[1].admit(&lower, 1, 1, 61));
    assert!(!parts[1].admit(&lower, 1, 1, 61));
}

#[test]
fn invalid_policy() {
    for raw in [
        r#"{"version":0}"#,
        r#"{"version":1,"deny":["bad"]}"#,
        r#"{"version":1,"keys":{"plaintext":[]}}"#,
        r#"{"version":1,"order_rate_limit":{"enabled":true,"default":{"orders_10s":0,"orders_60s":1}}}"#,
    ] {
        assert!(Policy::parse(raw).is_err());
    }
}

#[test]
#[ignore = "run separately in release mode"]
fn bench_admission() {
    use std::{hint::black_box, time::Instant};
    let mut p = policy();
    p.orders.default = Some(Rate {
        orders_10s: u32::MAX,
        orders_60s: u32::MAX,
    });
    let mut b = Book::default();
    let mut w = Window::default();
    for users in [1, 65536] {
        for n in [1, 64] {
            let mut run =
                |i: u64| black_box(b.admit(&p, 100 + (i % users) as i64, n, black_box(61)));
            for i in 0..users {
                assert!(run(i));
            }
            let start = Instant::now();
            for i in 0..1_000_000 {
                assert!(run(i));
            }
            println!(
                "users={users} batch={n} lookup+count={}ns",
                start.elapsed().as_nanos() as f64 / 1e6
            );
        }
    }
    let start = Instant::now();
    for _ in 0..1_000_000 {
        assert!(black_box(&mut w).take(black_box(61), 1, p.orders.default.unwrap()));
    }
    println!("count={}ns", start.elapsed().as_nanos() as f64 / 1e6);
}

#[test]
fn independent_cancel_windows_survive_handoff() {
    let p = Policy::parse(&json!({"version":1,
        "order_rate_limit":{"enabled":true,"default":{"orders_10s":1,"orders_60s":1}},
        "cancel_rate_limit":{"enabled":true,"default":{"orders_10s":2,"orders_60s":3},
            "overrides":[{"user_id":8,"orders_10s":4,"orders_60s":5}]},
        "cancel_all_rate_limit":{"enabled":true,"default":{"orders_10s":1,"orders_60s":1}}
    }).to_string()).unwrap();
    let mut b = Book::default();
    assert!(b.admit(&p, 7, 1, 60));
    assert!(!b.admit(&p, 7, 1, 61));
    assert_eq!(b.cancel(&p,7,3,61,false),Some(false));
    assert_eq!(b.cancel(&p,7,2,61,false),Some(true));
    assert_eq!(b.cancel(&p,8,4,61,false),Some(true));
    assert_eq!(b.cancel(&p,8,1,62,false),Some(false));
    assert_eq!(b.cancel(&p,7,1,61,true),Some(true));
    let mut b:Book=serde_json::from_str(&serde_json::to_string(&b).unwrap()).unwrap();
    assert_eq!(b.cancel(&p,7,1,62,true),Some(false));
    assert_eq!(b.cancel(&p,7,1,62,false),Some(false));
    assert_eq!(b.cancel(&p,7,1,70,false),Some(true));
    assert_eq!(b.cancel(&p,7,1,71,false),Some(false));
    assert_eq!(b.cancel(&p,7,1,120,false),Some(true));
    let mut old:Book=serde_json::from_str(r#"{"7":{"short":6,"long":1,"a":1,"b":1}}"#).unwrap();
    assert!(!old.admit(&p,7,1,61));
    assert_eq!(old.cancel(&p,7,2,61,false),Some(true));
}
