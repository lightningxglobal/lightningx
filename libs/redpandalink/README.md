# redpandalink

A Rust library crate for Redpanda backup streams in the matching Cargo workspace. It shares the Go
`matching/internal/redpandalink` record format. The Kafka key is the stream ID
as a two-byte big-endian integer. The value contains the original payload.
`rp-kind` carries one kind byte and `rp-crc` carries the big-endian CRC32C of
the value. Route each stream to the same topic and partition in both languages.

## Publishing

```rust
use redpandalink::{Publisher, PublisherConfig, Target};
use std::collections::BTreeMap;
use std::time::Duration;

let mut publisher = Publisher::new(PublisherConfig {
    brokers: vec!["127.0.0.1:9092".into()],
    streams: BTreeMap::from([(
        1,
        Target { topic: "matching-backup".into(), partition: 0 },
    )]),
    delivery_timeout: Duration::from_secs(10),
    warn_watermark: 32 * 1024 * 1024,
})?;
publisher.append(1, 7, b"encoded event")?;
let remaining = publisher.close(Duration::from_secs(10))?;
if remaining.records != 0 {
    eprintln!("{} deliveries remain unconfirmed", remaining.records);
}
# Ok::<(), redpandalink::Error>(())
```

Append queues the record in memory. `append_owned` moves an existing
`Vec<u8>` into the queue. `append` copies the input into a new buffer. The
publisher uses a growable segmented queue, while the Go implementation
packs frames into reusable byte chunks. Create topics and partitions before
assigning stream routes.

The publisher worker uses Kafka idempotent delivery with `acks=all` and a
finite delivery timeout. Local queue saturation keeps the record pending
for another enqueue attempt. Terminal send errors are printed to stderr with
topic, partition, stream, and kind. The worker skips the record, increments
`PublisherStats::skipped`, and continues. An ambiguous terminal timeout
can leave the actual broker outcome unknown. The crate does not resubmit
that record after the final callback.

The publisher queue uses process memory. Monitor backlog and terminal
failures when using the link for backup. `close` reports records without a
terminal result when its drain finishes or its deadline is reached. A zero
remaining count can include records that reached a terminal error.

## Consuming and resuming

Create a `Subscriber` with each partition's first offset to read. Set it
from the caller's durable applied checkpoint plus one, or from the first
available Kafka offset for a fresh reader. Startup validates each requested
offset against the broker's current log bounds. Each subscription should
use a dedicated consumer group for its committed offsets.

Poll to get validated records. Persist the business state and the last
applied offset together, then call `commit(partition, offset)` off the
hot path. The commit stores the next broker offset. Commits are explicit
and the configured start offset controls replay.

The subscriber pauses and resumes intake at its queue byte watermarks.
The watermark includes the record's in-memory metadata, including for
empty payloads. A malformed frame, checksum failure, or offset gap halts
the affected partition and is exposed through `take_errors`. Other
partitions continue. The worker also detects a log start beyond the
next expected offset and repeated observations of a missing partition
or a regressed log end. Topic recreation detection uses log bounds and
metadata, so a recreation under the same name can escape detection when
the new log already covers the old cursor. Use a fresh topic name for
a replacement backup log.

## Finding where a stream stopped

`last_record(&brokers, topic, partition, timeout)` returns the newest record of a
partition, or `None` if it is empty. A publisher that restarts uses it to learn
how far the broker has accepted its stream. The probe assigns the partition
directly and never commits, so it does not move any consumer group's offsets.
A last record that fails framing or its CRC returns `Error::BadRecord`.

## Building and testing

The crate builds its bundled librdkafka with CMake and a C compiler. Run
the following commands from the repository root. Cargo uses the root
workspace lockfile.
Consumers in the repository can add
`redpandalink = { path = "libs/redpandalink" }` to their manifest.

```sh
cargo test --locked -p redpandalink
```

For the integration tests, create an empty topic with two partitions
and `max.message.bytes=65536`. Use a fresh topic each run.

```sh
rpk topic create rust-link-test --partitions 2 --replicas 1 \
  --topic-config max.message.bytes=65536
REDPANDALINK_TEST_BROKERS=127.0.0.1:9092 \
REDPANDALINK_TEST_TOPIC=rust-link-test \
  cargo test --locked -p redpandalink \
  --test redpanda -- --ignored --nocapture
```
