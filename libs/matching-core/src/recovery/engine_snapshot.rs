//! Engine snapshot serialization + PG persistence — T4.
//!
//! Wire format (little-endian, self-describing) — deliberately explicit
//! rather than dumping the `Order` memory layout (which has private
//! padding): a snapshot must survive struct-layout churn.
//!
//!   [u8;4] magic "ESN1"
//!   u64    next_order_id
//!   u64    trade_sequence
//!   u32    order_count
//!   order_count × {
//!     u64 id, u8 side(0=buy,1=sell), u8 tif(0..3), i64 price_ticks,
//!     i64 quantity_lots, u64 timestamp
//!   }

use crate::engine::EngineSnapshot;
use crate::order::{Order, Side, TimeInForce};

// ESN1 is shared by every engine version, in both directions: a rolled-back
// or older standby engine loads a snapshot a newer one wrote and vice versa.
// Side / TIF bytes are the order-wire codes (buy 0, sell 1; GTC 0 ..
// PostOnly 3), never the model codes. Do not change this layout.
const MAGIC: &[u8; 4] = b"ESN1";

pub fn serialize(snap: &EngineSnapshot) -> Vec<u8> {
    let mut out = Vec::with_capacity(24 + snap.orders.len() * 34);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&snap.next_order_id.to_le_bytes());
    out.extend_from_slice(&snap.trade_sequence.to_le_bytes());
    out.extend_from_slice(&(snap.orders.len() as u32).to_le_bytes());
    for o in &snap.orders {
        out.extend_from_slice(&o.id.to_le_bytes());
        out.push(match o.side {
            Side::Buy => 0,
            Side::Sell => 1,
        });
        out.push(match o.time_in_force {
            TimeInForce::GTC => 0,
            TimeInForce::IOC => 1,
            TimeInForce::FOK => 2,
            TimeInForce::PostOnly => 3,
        });
        out.extend_from_slice(&o.price_ticks.to_le_bytes());
        out.extend_from_slice(&o.quantity_lots.to_le_bytes());
        out.extend_from_slice(&o.timestamp.to_le_bytes());
    }
    out
}

pub fn deserialize(buf: &[u8]) -> Option<EngineSnapshot> {
    if buf.len() < 24 || &buf[0..4] != MAGIC {
        return None;
    }
    let next_order_id = u64::from_le_bytes(buf[4..12].try_into().ok()?);
    let trade_sequence = u64::from_le_bytes(buf[12..20].try_into().ok()?);
    let count = u32::from_le_bytes(buf[20..24].try_into().ok()?) as usize;
    let mut orders = Vec::with_capacity(count);
    let mut p = 24;
    for _ in 0..count {
        if p + 34 > buf.len() {
            return None;
        }
        let id = u64::from_le_bytes(buf[p..p + 8].try_into().ok()?);
        let side = match buf[p + 8] {
            0 => Side::Buy,
            1 => Side::Sell,
            _ => return None,
        };
        let tif = match buf[p + 9] {
            0 => TimeInForce::GTC,
            1 => TimeInForce::IOC,
            2 => TimeInForce::FOK,
            3 => TimeInForce::PostOnly,
            _ => return None,
        };
        let price_ticks = i64::from_le_bytes(buf[p + 10..p + 18].try_into().ok()?);
        let quantity_lots = i64::from_le_bytes(buf[p + 18..p + 26].try_into().ok()?);
        let timestamp = u64::from_le_bytes(buf[p + 26..p + 34].try_into().ok()?);
        orders.push(Order::new(
            id,
            side,
            price_ticks,
            quantity_lots,
            tif,
            timestamp,
        ));
        p += 34;
    }
    Some(EngineSnapshot {
        orders,
        next_order_id,
        trade_sequence,
    })
}

/// `engine_snapshots.position_kind` of a row whose journal position is the
/// end of the last order frame the engine applied: the only kind a restart
/// may resume from. Rows of kind 0 (the column default) were tagged with
/// the archive's recorded position, which can run ahead of or behind what
/// the engine applied; they are never loaded.
const APPLIED_FRAME_END: i16 = 1;

/// Persist a snapshot for `symbol` at journal `position` (the end of the
/// last order frame the engine applied), then prune all but the latest few
/// rows. Returns the new snapshot_seq.
pub async fn save(
    pool: &sqlx::PgPool,
    symbol: &str,
    snap: &EngineSnapshot,
    journal_recording_id: i64,
    journal_position: i64,
) -> anyhow::Result<i64> {
    let payload = serialize(snap);
    // Atomic: compute next seq AND insert in one statement to avoid a
    // race where two concurrent saves both SELECT the same MAX and then
    // both try to INSERT the same snapshot_seq.
    let seq: i64 = sqlx::query_scalar(
        "INSERT INTO engine_snapshots
            (instrument_id, snapshot_seq, journal_recording_id, journal_position,
             order_count, payload, position_kind)
         SELECT instrument_id_of($1), COALESCE(MAX(snapshot_seq), 0) + 1, $2, $3, $4, $5, $6
           FROM engine_snapshots WHERE instrument_id = instrument_id_of($1)
         RETURNING snapshot_seq",
    )
    .bind(symbol)
    .bind(journal_recording_id)
    .bind(journal_position)
    .bind(snap.orders.len() as i32)
    .bind(&payload)
    .bind(APPLIED_FRAME_END)
    .fetch_one(pool)
    .await?;
    sqlx::query("DELETE FROM engine_snapshots WHERE instrument_id = instrument_id_of($1) AND snapshot_seq <= $2 - 3")
        .bind(symbol)
        .bind(seq)
        .execute(pool)
        .await?;
    Ok(seq)
}

/// Load the latest snapshot for `symbol` tagged with an applied-frame
/// position: (snapshot, journal_recording_id, journal_position).
pub async fn load_latest(
    pool: &sqlx::PgPool,
    symbol: &str,
) -> anyhow::Result<Option<(EngineSnapshot, i64, i64)>> {
    let row: Option<(Vec<u8>, i64, i64)> = sqlx::query_as(
        "SELECT payload, journal_recording_id, journal_position
           FROM engine_snapshots
          WHERE instrument_id = instrument_id_of($1) AND position_kind = $2
          ORDER BY snapshot_seq DESC LIMIT 1",
    )
    .bind(symbol)
    .bind(APPLIED_FRAME_END)
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(|(payload, rec, pos)| deserialize(&payload).map(|s| (s, rec, pos))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_serialization() {
        let snap = EngineSnapshot {
            orders: vec![
                Order::new(1, Side::Buy, 49_000, 10, TimeInForce::GTC, 100),
                Order::new(2, Side::Sell, 50_000, 5, TimeInForce::GTC, 200),
                Order::new(3, Side::Buy, 48_500, 7, TimeInForce::PostOnly, 300),
            ],
            next_order_id: 42,
            trade_sequence: 99,
        };
        let bytes = serialize(&snap);
        let back = deserialize(&bytes).expect("round trips");
        assert_eq!(back.next_order_id, 42);
        assert_eq!(back.trade_sequence, 99);
        assert_eq!(back.orders.len(), 3);
        for (a, b) in snap.orders.iter().zip(&back.orders) {
            assert_eq!(a.id, b.id);
            assert_eq!(a.side, b.side);
            assert_eq!(a.price_ticks, b.price_ticks);
            assert_eq!(a.quantity_lots, b.quantity_lots);
            assert_eq!(a.timestamp, b.timestamp);
            assert_eq!(a.time_in_force, b.time_in_force);
        }
    }

    #[test]
    fn rejects_garbage() {
        assert!(deserialize(b"").is_none());
        assert!(deserialize(b"XXXX____________________").is_none());
        let mut b = serialize(&EngineSnapshot::default());
        b[20] = 0xE8;
        b[21] = 0x03;
        assert!(deserialize(&b).is_none());
    }

    /// Bytes produced by the ad66658 serializer for `golden_book()`.
    /// Old and new engines must read each other's snapshots (rollbacks,
    /// mixed-version standbys), so these bytes never change.
    const AD66658_SNAPSHOT: &str = "45534e310b000000000000002a00000000000000040000000700000000000000000068bf0000000000000a0000000000000064000000000000000800000000000000010338c7000000000000030000000000000065000000000000000900000000000000000174bd000000000000010000000000000066000000000000000a00000000000000010220cb00000000000002000000000000006700000000000000";

    fn golden_book() -> EngineSnapshot {
        EngineSnapshot {
            orders: vec![
                Order::new(7, Side::Buy, 49_000, 10, TimeInForce::GTC, 100),
                Order::new(8, Side::Sell, 51_000, 3, TimeInForce::PostOnly, 101),
                Order::new(9, Side::Buy, 48_500, 1, TimeInForce::IOC, 102),
                Order::new(10, Side::Sell, 52_000, 2, TimeInForce::FOK, 103),
            ],
            next_order_id: 11,
            trade_sequence: 42,
        }
    }

    fn unhex(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn serializes_exactly_the_ad66658_bytes() {
        assert_eq!(serialize(&golden_book()), unhex(AD66658_SNAPSHOT));
    }

    #[test]
    fn reads_an_ad66658_snapshot() {
        let snap = deserialize(&unhex(AD66658_SNAPSHOT)).expect("old snapshot loads");
        let want = golden_book();
        assert_eq!((snap.next_order_id, snap.trade_sequence), (11, 42));
        assert_eq!(snap.orders.len(), want.orders.len());
        for (got, want) in snap.orders.iter().zip(&want.orders) {
            assert_eq!(
                (
                    got.id,
                    got.side,
                    got.time_in_force,
                    got.price_ticks,
                    got.quantity_lots,
                    got.timestamp
                ),
                (
                    want.id,
                    want.side,
                    want.time_in_force,
                    want.price_ticks,
                    want.quantity_lots,
                    want.timestamp
                ),
            );
        }
    }
}
