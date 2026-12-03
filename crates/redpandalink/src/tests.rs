use super::publisher::{DeliveryOutcome, classify_delivery};
use super::wire::{decode, encode};
use rdkafka::error::{KafkaError, RDKafkaErrorCode};

#[test]
fn matches_go_wire_format() {
    let frame = encode(0x1234, 7, b"123456789");
    assert_eq!(frame.key, [0x12, 0x34]);
    assert_eq!(frame.kind, [7]);
    assert_eq!(frame.crc, [0xe3, 0x06, 0x92, 0x83]);
    let headers = [
        ("rp-kind", Some(frame.kind.as_slice())),
        ("rp-crc", Some(frame.crc.as_slice())),
    ];
    assert_eq!(
        decode(Some(&frame.key), b"123456789", headers),
        Ok((0x1234, 7))
    );
    assert_eq!(
        decode(Some(&frame.key), b"123456788", headers),
        Err(super::PartitionErrorKind::Checksum)
    );
}

#[test]
fn retains_local_queue_full_and_skips_final_delivery_error() {
    assert_eq!(
        classify_delivery(&KafkaError::MessageProduction(RDKafkaErrorCode::QueueFull)),
        DeliveryOutcome::Retain
    );
    assert_eq!(
        classify_delivery(&KafkaError::MessageProduction(
            RDKafkaErrorCode::MessageTimedOut
        )),
        DeliveryOutcome::Skip
    );
}
