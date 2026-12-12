use rdkafka::consumer::{BaseConsumer, Consumer};
use rdkafka::producer::{BaseProducer, BaseRecord, Producer};
use rdkafka::{ClientConfig, Offset, TopicPartitionList};
use redpandalink::{
    Error, PartitionErrorKind, Publisher, PublisherConfig, Subscriber, SubscriberConfig, Target,
};
use std::collections::BTreeMap;
use std::thread;
use std::time::{Duration, Instant};

fn wait_for<T>(mut read: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(value) = read() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for Redpanda");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "requires an empty two-partition Redpanda topic with max.message.bytes=65536"]
fn round_trip_and_recover() {
    let brokers = std::env::var("REDPANDALINK_TEST_BROKERS").unwrap();
    let topic = std::env::var("REDPANDALINK_TEST_TOPIC").unwrap();
    let group = format!("{topic}-test");
    let target = |partition| Target {
        topic: topic.clone(),
        partition,
    };
    let mut publisher = Publisher::new(PublisherConfig {
        brokers: vec![brokers.clone()],
        streams: BTreeMap::from([(0x1234, target(0)), (9, target(1))]),
        delivery_timeout: Duration::from_secs(5),
        warn_watermark: 1024 * 1024,
    })
    .unwrap();

    publisher
        .append_owned(0x1234, 7, vec![0; 2 * 1024 * 1024])
        .unwrap();
    wait_for(|| (publisher.stats().skipped == 1).then_some(()));
    publisher.append(0x1234, 7, &[0, 255, 1]).unwrap();
    publisher.append(9, 8, &[]).unwrap();
    wait_for(|| (publisher.stats().delivered == 2).then_some(()));
    // This is below the client's size limit and above the topic's limit.
    publisher
        .append_owned(0x1234, 7, vec![0; 256 * 1024])
        .unwrap();
    wait_for(|| (publisher.stats().skipped == 2).then_some(()));

    let raw: BaseProducer = ClientConfig::new()
        .set("bootstrap.servers", &brokers)
        .create()
        .unwrap();
    raw.send(
        BaseRecord::<[u8], [u8]>::to(&topic)
            .partition(0)
            .payload(b"missing key and headers"),
    )
    .unwrap();
    raw.flush(Duration::from_secs(5)).unwrap();
    publisher.append(0x1234, 7, b"after corruption").unwrap();
    publisher.append(9, 8, b"other partition").unwrap();
    wait_for(|| (publisher.stats().delivered == 4).then_some(()));
    assert_eq!(publisher.stats().skipped, 2);
    assert_eq!(publisher.close(Duration::from_secs(5)).unwrap().records, 0);

    let config = |start| SubscriberConfig {
        brokers: vec![brokers.clone()],
        topic: topic.clone(),
        group: group.clone(),
        start,
        high_water_bytes: 1,
        low_water_bytes: 0,
    };
    assert!(matches!(
        Subscriber::new(config(BTreeMap::from([(0, 99)]))),
        Err(Error::OffsetOutOfRange { .. })
    ));
    let mut subscriber = Subscriber::new(config(BTreeMap::from([(0, 0), (1, 0)]))).unwrap();
    assert!(matches!(
        subscriber.commit(0, 0),
        Err(Error::InvalidCommit { .. })
    ));
    wait_for(|| subscriber.stats().paused.then_some(()));

    let observer: BaseConsumer = ClientConfig::new()
        .set("bootstrap.servers", &brokers)
        .set("group.id", &group)
        .set("enable.auto.commit", "false")
        .create()
        .unwrap();
    let mut partition = TopicPartitionList::new();
    partition.add_partition(&topic, 1);
    let committed = || {
        observer
            .committed_offsets(partition.clone(), Duration::from_secs(5))
            .unwrap()
            .find_partition(&topic, 1)
            .unwrap()
            .offset()
    };
    assert_eq!(committed(), Offset::Invalid);

    let mut by_offset = BTreeMap::new();
    for _ in 0..3 {
        let msg = wait_for(|| subscriber.poll());
        by_offset.insert(
            (msg.partition, msg.offset),
            (msg.stream, msg.kind, msg.value),
        );
    }
    assert_eq!(
        by_offset,
        BTreeMap::from([
            ((0, 0), (0x1234, 7, vec![0, 255, 1])),
            ((1, 0), (9, 8, vec![])),
            ((1, 1), (9, 8, b"other partition".to_vec())),
        ])
    );
    assert!(subscriber.stats().resumes >= 1);
    let errors = wait_for(|| {
        let errors = subscriber.take_errors();
        (!errors.is_empty()).then_some(errors)
    });
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].partition, 0);
    assert_eq!(errors[0].offset, 1);
    assert_eq!(errors[0].kind, PartitionErrorKind::Framing);
    assert_eq!(committed(), Offset::Invalid);
    subscriber.commit(1, 1).unwrap();
    assert_eq!(committed(), Offset::Offset(2));
    assert!(matches!(
        subscriber.commit(1, 0),
        Err(Error::InvalidCommit { .. })
    ));
    subscriber.close().unwrap();
    let mut replay = Subscriber::new(config(BTreeMap::from([(1, 1)]))).unwrap();
    assert_eq!(wait_for(|| replay.poll()).value, b"other partition");
    assert!(matches!(
        replay.commit(1, 0),
        Err(Error::InvalidCommit { .. })
    ));
    replay.close().unwrap();
}

#[test]
#[ignore = "requires a local TCP listener"]
fn close_reports_unconfirmed_records() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut publisher = Publisher::new(PublisherConfig {
        brokers: vec![listener.local_addr().unwrap().to_string()],
        streams: BTreeMap::from([(
            1,
            Target {
                topic: "unconfirmed".into(),
                partition: 0,
            },
        )]),
        delivery_timeout: Duration::from_secs(30),
        warn_watermark: 0,
    })
    .unwrap();
    publisher.append(1, 0, b"pending").unwrap();
    assert_eq!(
        publisher.close(Duration::from_millis(50)).unwrap(),
        redpandalink::Remaining {
            records: 1,
            bytes: 7,
        }
    );
}

#[test]
#[ignore = "requires an empty one-partition Redpanda topic in REDPANDALINK_TEST_LAST_TOPIC"]
fn last_record_reports_the_tail_without_touching_group_offsets() {
    let brokers = std::env::var("REDPANDALINK_TEST_BROKERS").unwrap();
    let topic = std::env::var("REDPANDALINK_TEST_LAST_TOPIC").unwrap();
    let hosts = vec![brokers.clone()];
    let probe = || redpandalink::last_record(&hosts, &topic, 0, Duration::from_secs(10));
    assert!(probe().unwrap().is_none(), "the topic must start empty");

    let mut publisher = Publisher::new(PublisherConfig {
        brokers: hosts.clone(),
        streams: BTreeMap::from([(
            5,
            Target {
                topic: topic.clone(),
                partition: 0,
            },
        )]),
        delivery_timeout: Duration::from_secs(5),
        warn_watermark: 0,
    })
    .unwrap();
    for n in 0u8..3 {
        publisher.append(5, 1, &[n; 8]).unwrap();
    }
    wait_for(|| (publisher.stats().delivered == 3).then_some(()));
    let tail = probe().unwrap().unwrap();
    assert_eq!((tail.offset, tail.stream, tail.kind), (2, 5, 1));
    assert_eq!(tail.value, vec![2; 8]);

    // A probe is not a reader: a group that never committed has no position.
    let group: BaseConsumer = ClientConfig::new()
        .set("bootstrap.servers", &brokers)
        .set("group.id", format!("{topic}-untouched"))
        .create()
        .unwrap();
    let mut asked = TopicPartitionList::new();
    asked.add_partition(&topic, 0);
    let committed = group.committed_offsets(asked, Duration::from_secs(5)).unwrap();
    assert_eq!(committed.elements()[0].offset(), Offset::Invalid);
    publisher.close(Duration::from_secs(5)).unwrap();
}
