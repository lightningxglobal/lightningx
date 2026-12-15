use super::*;
use catalog_event::Payload;

fn source(version: u64) -> Snapshot {
    Snapshot::new(Catalog {
        version,
        assets: vec![Asset {
            asset_id: 1,
            code: "BTC".into(),
            name: "Bitcoin".into(),
            scale: 8,
            active: true,
            ..Default::default()
        }],
        instruments: vec![],
    })
    .unwrap()
}

fn update(version: u64) -> CatalogEvent {
    CatalogEvent {
        version,
        event_type: CatalogEventType::AssetUpdated as i32,
        payload: Some(Payload::Asset(Asset {
            asset_id: 1,
            code: "BTC".into(),
            name: format!("v{version}"),
            scale: 8,
            active: true,
            ..Default::default()
        })),
    }
}

#[test]
fn snapshots_are_immutable_and_cannot_skip_versions() {
    let initial = source(1);
    let next = initial.advance(&update(2)).unwrap();
    assert_eq!(initial.asset(1).unwrap().name, "Bitcoin");
    assert_eq!(next.asset_by_code("BTC").unwrap().name, "v2");
    assert!(initial.advance(&update(3)).is_err());
    assert!(
        initial
            .advance(&CatalogEvent {
                event_type: 999,
                ..update(2)
            })
            .is_err()
    );
    assert!(
        initial
            .advance(&CatalogEvent {
                event_type: CatalogEventType::InstrumentListed as i32,
                ..update(2)
            })
            .is_err()
    );
}

#[test]
fn slow_worker_does_not_duplicate_updates_or_drop_old_tables() {
    let (mut group, mut workers) =
        WorkerGroup::new(&source(1), 2, 1, |s, _| Ok(s.version())).unwrap();
    assert!(group.try_deliver(&source(2), &update(2)).unwrap());
    assert!(workers[0].poll_at(2));
    assert!(!group.try_deliver(&source(3), &update(3)).unwrap());
    assert!(!workers[0].poll());
    assert_eq!(group.applied_version(2), 1);
    assert!(workers[1].poll());
    assert!(group.try_deliver(&source(3), &update(3)).unwrap());
    assert!(!workers[0].poll_at(4));
    assert!(workers[0].poll_at(3));
    assert_eq!(*workers[0].current(), 3);
    assert_eq!(group.applied_version(3), 2);
    assert!(workers[1].poll());
    assert_eq!(group.applied_version(3), 3);
}

#[test]
fn invalid_identity_and_configuration_are_rejected() {
    let mut data = source(1).catalog().clone();
    data.assets.push(data.assets[0].clone());
    assert!(Snapshot::new(data.clone()).is_err());
    data.assets[1].asset_id = 2;
    assert!(Snapshot::new(data).is_err());
    assert!(WorkerGroup::new(&source(1), 1, 0, |_, _| Ok(())).is_err());
    let mut config = CatalogConfig {
        grpc_endpoints: vec!["http://localhost:45002".into()],
        reconnect_interval_ms: 1,
        version_check_interval_ms: 100,
        redpanda: RedpandaConfig {
            brokers: vec!["localhost:9092".into()],
            topic: "events".into(),
        },
    };
    config.validate().unwrap();
    config.version_check_interval_ms = 0;
    assert!(config.validate().is_err());
    config.version_check_interval_ms = 100;
    config.redpanda.topic.clear();
    assert!(config.validate().is_err());
}

#[test]
fn busy_workers_apply_every_version_and_return_old_tables_to_the_producer() {
    use std::thread;
    struct Table(u64, thread::ThreadId);
    impl Drop for Table {
        fn drop(&mut self) {
            assert_eq!(thread::current().id(), self.1);
        }
    }
    let (mut group, workers) = WorkerGroup::new(&source(1), 2, 2, |s, _| {
        Ok(Table(s.version(), thread::current().id()))
    })
    .unwrap();
    let handles = workers
        .into_iter()
        .map(|mut worker| {
            thread::spawn(move || {
                let mut expected = 1;
                while expected < 1001 {
                    if worker.poll() {
                        expected += 1;
                    }
                    assert_eq!(worker.current().0, expected);
                    std::hint::spin_loop();
                }
                worker
            })
        })
        .collect::<Vec<_>>();
    for v in 2..=1001 {
        let next = source(v);
        let event = update(v);
        while !group.try_deliver(&next, &event).unwrap() {
            thread::yield_now();
        }
    }
    for h in handles {
        drop(h.join().unwrap());
    }
    group.reclaim();
    assert_eq!(group.applied_version(1001), 1001);
}
