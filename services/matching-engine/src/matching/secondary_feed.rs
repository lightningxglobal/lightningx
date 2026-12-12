//! Input of a secondary matcher on another machine: the WAL batches the primary
//! copies to Redpanda (see `wal_publisher`). Records come out one at a time and go
//! through the same cursor rule as every other sequenced source.

use super::wal_publisher::decode_header;
use super::{InboundMsg, replica};
use redpandalink::{Subscriber, SubscriberConfig};
use std::collections::VecDeque;
use std::io;
use std::path::Path;

type Record = (u64, u64, InboundMsg);

pub(super) struct RedpandaFeed {
    subscriber: Subscriber,
    queue: VecDeque<Record>,
    max_epoch: u64,
    /// (first sequence, last sequence, Redpanda offset) of the most recent batches.
    batches: VecDeque<(u64, u64, i64)>,
}

fn bad(message: impl Into<String>) -> io::Error { io::Error::new(io::ErrorKind::InvalidData, message.into()) }

/// Split one batch into records; fails on a damaged record or a sequence break.
pub(super) fn decode_batch(value: &[u8]) -> io::Result<(u64, Vec<Record>)> {
    let (epoch, first, count) = decode_header(value).ok_or_else(|| bad("not a WAL batch"))?;
    let mut rest = &value[24..];
    let mut records = Vec::with_capacity(count as usize);
    while let Some((&len, tail)) = rest.split_first() {
        let n = usize::from(len);
        if !matches!(len, 48 | 88) || tail.len() < n + 4 { return Err(bad("damaged WAL batch record")); }
        let (body, after) = tail.split_at(n);
        if crc32c::crc32c(body).to_le_bytes() != after[..4] { return Err(bad("WAL batch checksum mismatch")); }
        let record = replica::decode(body).ok_or_else(|| bad("invalid WAL batch command"))?;
        if record.0 != first + records.len() as u64 { return Err(bad("WAL batch sequence break")); }
        records.push(record);
        rest = &after[4..];
    }
    if records.len() != count as usize { return Err(bad("WAL batch record count mismatch")); }
    Ok((epoch, records))
}

impl RedpandaFeed {
    pub(super) fn open(brokers: Vec<String>, topic: String, group: String, start_offset: i64) -> io::Result<Self> {
        let subscriber = Subscriber::new(SubscriberConfig {
            brokers, topic, group, start: [(0, start_offset)].into(),
            high_water_bytes: 64 << 20, low_water_bytes: 16 << 20,
        }).map_err(io::Error::other)?;
        Ok(Self { subscriber, queue: VecDeque::new(), max_epoch: 0, batches: VecDeque::new() })
    }

    pub(super) fn next(&mut self) -> io::Result<Option<Record>> {
        if let Some(record) = self.queue.pop_front() { return Ok(Some(record)); }
        if let Some(error) = self.subscriber.take_errors().into_iter().next() { return Err(io::Error::other(format!("{error:?}"))); }
        let Some(message) = self.subscriber.poll() else { return Ok(None) };
        let (epoch, records) = decode_batch(&message.value)?;
        if epoch < self.max_epoch { return Err(bad(format!("batch from epoch {epoch} after {}", self.max_epoch))); }
        self.max_epoch = epoch;
        if let (Some(first), Some(last)) = (records.first(), records.last()) {
            self.batches.push_back((first.0, last.0, message.offset));
            if self.batches.len() > 64 { self.batches.pop_front(); }
        }
        self.queue.extend(records);
        Ok(self.queue.pop_front())
    }

    /// Highest epoch seen in the topic so far.
    pub(super) fn max_epoch(&self) -> u64 { self.max_epoch }

    /// Offset of the batch holding `seq`, to resume from after a snapshot at `seq`.
    pub(super) fn offset_for(&self, seq: u64) -> Option<i64> {
        self.batches.iter().rev().find(|(first, last, _)| *first <= seq && seq <= *last).map(|b| b.2)
    }
}

fn offset_file(dir: &Path) -> std::path::PathBuf { dir.join("redpanda.offset") }

/// Written after a snapshot is safely on disk: the offset to restart reading from.
pub(super) fn save_offset(dir: &Path, seq: u64, offset: i64) -> io::Result<()> {
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&seq.to_le_bytes());
    bytes[8..].copy_from_slice(&offset.to_le_bytes());
    let tmp = dir.join("redpanda.offset.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::File::open(&tmp)?.sync_all()?;
    std::fs::rename(tmp, offset_file(dir))?;
    std::fs::File::open(dir)?.sync_all()
}

/// (snapshot sequence, offset) saved last, if any.
pub(super) fn load_offset(dir: &Path) -> io::Result<Option<(u64, i64)>> {
    match std::fs::read(offset_file(dir)) {
        Ok(bytes) if bytes.len() == 16 => Ok(Some((u64::from_le_bytes(bytes[..8].try_into().unwrap()),
            i64::from_le_bytes(bytes[8..].try_into().unwrap())))),
        Ok(_) => Err(bad("damaged redpanda.offset")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::wal::Frame;
    use super::super::wal_publisher::encode_header;
    use lightning_transport::wire::sbe::CancelOrderRequest;

    fn batch(epoch: u64, first: u64, count: u64) -> Vec<u8> {
        let mut value = Vec::new();
        encode_header(epoch, first, count as u32, &mut value);
        for seq in first..first + count {
            Frame::new(seq, 10 + seq, &InboundMsg::CancelOrder(CancelOrderRequest {
                order_id: seq, participant_id: 1, response_stream_id: 2, _pad: [0; 4] })).append_record(&mut value);
        }
        value
    }

    #[test]
    fn a_batch_decodes_into_contiguous_records() {
        let (epoch, records) = decode_batch(&batch(5, 7, 4)).unwrap();
        assert_eq!((epoch, records.iter().map(|r| r.0).collect::<Vec<_>>()), (5, vec![7, 8, 9, 10]));
        assert_eq!(records[0].1, 17);
    }

    #[test]
    fn damaged_or_inconsistent_batches_are_rejected() {
        let mut crc = batch(1, 1, 3);
        let n = crc.len();
        crc[n - 2] ^= 1;
        assert!(decode_batch(&crc).is_err());
        let mut short = batch(1, 1, 3);
        short.truncate(short.len() - 10);
        assert!(decode_batch(&short).is_err());
        let mut count = batch(1, 1, 3);
        count[20] = 4;
        assert!(decode_batch(&count).is_err());
        let mut first = batch(1, 1, 3);
        first[12] = 2; // header says the batch starts at 2 but the records start at 1
        assert!(decode_batch(&first).is_err());
        assert!(decode_batch(&[0; 10]).is_err());
    }

    #[test]
    fn the_resume_offset_survives_a_restart() {
        let dir = std::env::temp_dir().join(format!("sec-offset-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        assert_eq!(load_offset(&dir).unwrap(), None);
        save_offset(&dir, 120, 9).unwrap();
        save_offset(&dir, 250, 14).unwrap();
        assert_eq!(load_offset(&dir).unwrap(), Some((250, 14)));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
