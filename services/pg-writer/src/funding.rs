//! A partition may not cross a funding boundary until all shards have
//! supplied the positions preceding that same settlement.
use anyhow::{Result, ensure};
use lightning_transport::wire::persist_event::PersistFrame;
use std::collections::BTreeMap;

#[derive(Default)]
pub struct Boundary {
    frames: BTreeMap<i32, (PersistFrame, i64)>,
}

impl Boundary {
    pub fn arrive(
        &mut self,
        partitions: &[i32],
        p: i32,
        end: i64,
        frame: PersistFrame,
    ) -> Result<Option<PersistFrame>> {
        if let Some((first, _)) = self.frames.values().next() {
            ensure!(
                first.payload == frame.payload,
                "inconsistent funding boundaries on partition {p}"
            );
        }
        ensure!(
            self.frames.insert(p, (frame, end)).is_none(),
            "partition {p} crossed a pending funding boundary"
        );
        Ok((self.frames.len() == partitions.len()).then(|| self.frames[&partitions[0]].0))
    }

    pub fn release(&mut self, topic: usize, pending: &mut redpandalink::persist::Offsets) {
        for (&p, &(_, end)) in &self.frames {
            pending.insert((topic, p), end);
        }
        self.frames.clear();
    }

    pub fn report(&self, partitions: &[i32]) {
        if let Some((frame, _)) = self.frames.values().next() {
            let missing: Vec<_> = partitions
                .iter()
                .filter(|p| !self.frames.contains_key(p))
                .collect();
            let boundary = frame.as_funding_settled().unwrap().settled_at_ms;
            tracing::warn!(?missing, boundary, "waiting for OMS funding boundaries");
        }
    }
}

// A crash after SQL commit can leave only some Kafka offsets committed.
pub async fn settled(pg: &sqlx::PgPool, frame: &PersistFrame) -> Result<bool> {
    let f = frame.as_funding_settled().unwrap();
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM funding_history
        WHERE instrument_id=$1 AND settled_at=to_timestamp($2::double precision / 1000.0))",
    )
    .bind(i32::from(f.instrument_id))
    .bind(f.settled_at_ms)
    .fetch_one(pg)
    .await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_transport::wire::persist_event::FundingSettledPayload;

    #[test]
    fn lagging_partition_closes_boundary_and_releases_offsets_together() {
        let mut b = Boundary::default();
        let mut f = PersistFrame::funding_settled(FundingSettledPayload {
            instrument_id: 1,
            rate_e9: 1,
            mark_price_ticks: 10,
            notional_scale: 1,
            settled_at_ms: 7,
            next_settlement_at_ms: 8,
        });
        f.publisher_id = 1;
        assert!(b.arrive(&[8, 2], 2, 31, f).unwrap().is_none());
        f.publisher_id = 0;
        let mut other = f;
        other.payload[0] = 2;
        assert!(b.arrive(&[8, 2], 8, 12, other).is_err());
        let primary = b.arrive(&[8, 2], 8, 12, f).unwrap().unwrap();
        assert_eq!({ primary.publisher_id }, 0);
        let mut pending = BTreeMap::new();
        b.release(3, &mut pending);
        assert_eq!(pending, BTreeMap::from([((3, 2), 31), ((3, 8), 12)]));
    }
}
