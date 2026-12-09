//! Account messages use the original encoding whenever one claim can carry them.
use crate::wire::{AccountFrame, InvalidAccountFrame, MAX_ACCOUNT_FRAME_BYTES};
use aeron_wrapper::{Error, Pub};
use std::collections::HashMap;

const CHUNK_HEADER: [u8; 8] = [26, 0, 6, 0, 81, 0, 1, 0];
const CHUNK_HEADER_BYTES: usize = 34;
pub const MIN_SNAPSHOT_CLAIM_BYTES: usize = CHUNK_HEADER_BYTES + 1;

pub fn claim_bytes(publication: &impl Pub, bytes: &[u8]) -> Result<(), Error> {
    publication.claim_and_write(bytes.len(), |buffer| buffer.copy_from_slice(bytes))
}

pub struct AccountClaims {
    bytes: Vec<u8>,
    header: [u8; CHUNK_HEADER_BYTES],
    offset: usize,
}

impl AccountClaims {
    pub fn new(frame: &AccountFrame, adl: bool) -> Result<Self, InvalidAccountFrame> {
        let bytes = frame.encode_with_adl_inputs(adl)?;
        let mut header = [0; CHUNK_HEADER_BYTES];
        header[..8].copy_from_slice(&CHUNK_HEADER);
        header[8..10].copy_from_slice(&frame.owner.to_le_bytes());
        header[10..18].copy_from_slice(&frame.owner_epoch.to_le_bytes());
        header[18..26].copy_from_slice(&frame.sequence.to_le_bytes());
        header[26..30].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
        Ok(Self { bytes, header, offset: 0 })
    }

    /// Retry from the first uncommitted segment when Aeron reports backpressure.
    pub fn publish(&mut self, publication: &impl Pub) -> Result<(), Error> {
        self.publish_with(publication.max_payload_length(), |header, body| {
            publication.claim_and_write(header.len() + body.len(), |buffer| {
                let (prefix, payload) = buffer.split_at_mut(header.len());
                prefix.copy_from_slice(header);
                payload.copy_from_slice(body);
            })
        })
    }

    fn publish_with(
        &mut self, max_payload: usize, mut send: impl FnMut(&[u8], &[u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if self.offset == self.bytes.len() { return Ok(()); }
        if self.offset == 0 && self.bytes.len() <= max_payload {
            send(&[], &self.bytes)?;
            self.offset = self.bytes.len();
            return Ok(());
        }
        let part_bytes = max_payload.saturating_sub(CHUNK_HEADER_BYTES);
        if part_bytes == 0 { return Err(Error::Fatal("Aeron claim cannot hold a snapshot segment".into())); }
        while self.offset < self.bytes.len() {
            let end = (self.offset + part_bytes).min(self.bytes.len());
            self.header[30..34].copy_from_slice(&(self.offset as u32).to_le_bytes());
            send(&self.header, &self.bytes[self.offset..end])?;
            self.offset = end;
        }
        Ok(())
    }
}

struct PartialSnapshot {
    cursor: (u64, u64), // Owner epoch and logical snapshot sequence.
    total: usize,
    bytes: Vec<u8>,
}

#[derive(Default)]
pub struct SnapshotAssembler {
    owners: Option<u16>,
    pending: HashMap<u16, PartialSnapshot>,
}

impl SnapshotAssembler {
    pub fn new(owners: Option<u16>) -> Self {
        Self { owners, pending: HashMap::new() }
    }

    pub fn discard_through(&mut self, owner: u16, epoch: u64, sequence: u64) {
        if self.pending.get(&owner).is_some_and(|partial| partial.cursor <= (epoch, sequence)) {
            self.pending.remove(&owner);
        }
    }

    pub fn receive(&mut self, bytes: &[u8]) -> Result<Option<AccountFrame>, InvalidAccountFrame> {
        if bytes.get(2..6) != Some(&CHUNK_HEADER[2..6]) {
            let account = AccountFrame::decode(bytes)?;
            self.discard_through(account.owner, account.owner_epoch, account.sequence);
            return Ok(Some(account));
        }
        if bytes.len() <= CHUNK_HEADER_BYTES || bytes[..8] != CHUNK_HEADER {
            return Err(InvalidAccountFrame);
        }
        let owner = u16::from_le_bytes(bytes[8..10].try_into().unwrap());
        let epoch = u64::from_le_bytes(bytes[10..18].try_into().unwrap());
        let sequence = u64::from_le_bytes(bytes[18..26].try_into().unwrap());
        let total = u32::from_le_bytes(bytes[26..30].try_into().unwrap()) as usize;
        let offset = u32::from_le_bytes(bytes[30..34].try_into().unwrap()) as usize;
        let part = &bytes[CHUNK_HEADER_BYTES..];
        if owner >= self.owners.unwrap_or(100) || epoch == 0 || sequence == 0
            || total > MAX_ACCOUNT_FRAME_BYTES || offset > total || part.len() > total - offset {
            return Err(InvalidAccountFrame);
        }
        let cursor = (epoch, sequence);
        if offset == 0 {
            if self.pending.get(&owner).is_some_and(|partial| partial.cursor > cursor) {
                return Ok(None);
            }
            self.pending.insert(owner, PartialSnapshot { cursor, total, bytes: Vec::new() });
        }
        let Some(partial) = self.pending.get_mut(&owner).filter(|partial| partial.cursor == cursor)
            else { return Ok(None) };
        if partial.total != total || partial.bytes.len() != offset {
            self.pending.remove(&owner);
            return Ok(None);
        }
        partial.bytes.extend_from_slice(part);
        if partial.bytes.len() != total { return Ok(None); }
        let partial = self.pending.remove(&owner).unwrap();
        let account = AccountFrame::decode(&partial.bytes)?;
        if (account.owner, account.owner_epoch, account.sequence) != (owner, epoch, sequence) {
            return Err(InvalidAccountFrame);
        }
        Ok(Some(account))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MarginMode, Position, PositionSide};

    fn account(owner: u16, sequence: u64, user_id: i64, positions: usize) -> AccountFrame {
        let positions = (0..positions).map(|i| Position {
            symbol: [i as u8; 16], mode: MarginMode::Cross, side: PositionSide::Long,
            qty_lots: 1, entry_ticks: 100, cost_atoms: Some(100), initial_margin_atoms: Some(10),
            notional_scale: 1_000_000, mark_ticks: Some(90), maintenance_atoms: 3,
            liquidation_remainder: None, bankruptcy_ticks: Some(93),
        }).collect();
        AccountFrame { owner, owner_epoch: 4, sequence, user_id, trading_account_no: 0,
            account_version: 50, cash_atoms: 200, used_margin_atoms: Some(70), positions }
    }

    fn messages(frame: &AccountFrame) -> Vec<Vec<u8>> {
        let mut messages = Vec::new();
        AccountClaims::new(frame, true).unwrap().publish_with(256, |header, body| {
            assert!(header.len() + body.len() <= 256);
            messages.push([header, body].concat());
            Ok(())
        }).unwrap();
        messages
    }

    #[test]
    fn keeps_short_wire_encoding_and_waits_for_complete_accounts_from_each_owner() {
        let a = account(0, 7, 8, 7);
        let b = account(1, 4, 7, 5);
        let short = account(0, 1, 2, 1);
        assert_eq!(messages(&short), [short.encode_with_adl_inputs(true).unwrap()]);
        let a_parts = messages(&a);
        let b_parts = messages(&b);
        assert!(a_parts.len() > 1 && b_parts.len() > 1);
        let mut receiver = SnapshotAssembler::default();
        assert!(receiver.receive(&b_parts[0]).unwrap().is_none());
        for (parts, expected, start) in [(&a_parts, &a, 0), (&b_parts, &b, 1)] {
            for part in &parts[start..parts.len()-1] {
                assert!(receiver.receive(part).unwrap().is_none());
            }
            let actual = receiver.receive(parts.last().unwrap()).unwrap().unwrap();
            assert_eq!(actual.encode_with_adl_inputs(true).unwrap(), expected.encode_with_adl_inputs(true).unwrap());
        }
    }

    #[test]
    fn missing_pieces_never_complete_and_offset_zero_restarts_after_disconnect() {
        let frame = account(1, 5, 7, 8);
        let pieces = messages(&frame);
        assert!(pieces.len() > 3);
        let mut receiver = SnapshotAssembler::default();
        assert!(receiver.receive(&pieces[0]).unwrap().is_none());
        for part in &pieces[2..] {
            assert!(receiver.receive(part).unwrap().is_none());
        }
        for part in &pieces[..pieces.len() - 1] {
            assert!(receiver.receive(part).unwrap().is_none());
        }
        let result = receiver.receive(pieces.last().unwrap()).unwrap().unwrap();
        assert_eq!(result.encode_with_adl_inputs(true).unwrap(), frame.encode_with_adl_inputs(true).unwrap());
    }

    #[test]
    fn backpressure_resumes_the_first_uncommitted_segment() {
        let frame = account(1, 5, 7, 8);
        let bytes = frame.encode_with_adl_inputs(true).unwrap();
        let mut sending = AccountClaims::new(&frame, true).unwrap();
        let mut receiver = SnapshotAssembler::default();
        let mut received = None;
        for _ in 0..messages(&frame).len() {
            let mut allowed = true;
            let result = sending.publish_with(256, |header, body| {
                if !std::mem::replace(&mut allowed, false) { return Err(Error::BackPressured); }
                received = receiver.receive(&[header, body].concat()).unwrap();
                Ok(())
            });
            assert!(result.is_ok() || matches!(result, Err(Error::BackPressured)));
        }
        assert_eq!(received.unwrap().encode_with_adl_inputs(true).unwrap(), bytes);
    }
}
