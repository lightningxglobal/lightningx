//! Engine snapshot serialization + PG persistence — T4.
//!
//! Wire format (little-endian, self-describing) — deliberately explicit
//! rather than dumping the `Order` memory layout (which has private
//! padding): a snapshot must survive struct-layout churn.
//!
//!   [u8;4] magic "ESN2"
//!   u64    next_order_id
//!   u64    trade_sequence
//!   u32    order_count
//!   order_count × {
//!     u64 id, u8 side (model `Side` code), u8 tif (model `TimeInForce`
//!     code), i64 price_ticks,
//!     i64 quantity_lots, u64 timestamp
//!   }

use crate::engine::EngineSnapshot;
use crate::order::{Order, Side, TimeInForce};

// ESN2: side / TIF bytes are lightning-model codes (1-based). ESN1 used
// 0-based bytes and is refused (the deploy wipes snapshots).
const MAGIC: &[u8; 4] = b"ESN2";

pub fn serialize(snap: &EngineSnapshot) -> Vec<u8> {
    let mut out = Vec::with_capacity(24 + snap.orders.len() * 34);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&snap.next_order_id.to_le_bytes());
    out.extend_from_slice(&snap.trade_sequence.to_le_bytes());
    out.extend_from_slice(&(snap.orders.len() as u32).to_le_bytes());
    for o in &snap.orders {
        out.extend_from_slice(&o.id.to_le_bytes());
        out.push(o.side.code());
        out.push(o.time_in_force.code());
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
        let side = Side::from_code(buf[p + 8])?;
        let tif = TimeInForce::from_code(buf[p + 9])?;
        let price_ticks = i64::from_le_bytes(buf[p + 10..p + 18].try_into().ok()?);
        let quantity_lots = i64::from_le_bytes(buf[p + 18..p + 26].try_into().ok()?);
        let timestamp = u64::from_le_bytes(buf[p + 26..p + 34].try_into().ok()?);
        orders.push(Order::new(id, side, price_ticks, quantity_lots, tif, timestamp));
        p += 34;
    }
    Some(EngineSnapshot {
        orders,
        next_order_id,
        trade_sequence,
    })
}

/// Persist a snapshot for `symbol` at journal `position`, then prune all
/// but the latest few rows. Returns the new snapshot_seq.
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
            (symbol, snapshot_seq, journal_recording_id, journal_position,
             order_count, payload)
         SELECT $1, COALESCE(MAX(snapshot_seq), 0) + 1, $2, $3, $4, $5
           FROM engine_snapshots WHERE symbol = $1
         RETURNING snapshot_seq",
    )
    .bind(symbol)
    .bind(journal_recording_id)
    .bind(journal_position)
    .bind(snap.orders.len() as i32)
    .bind(&payload)
    .fetch_one(pool)
    .await?;
    sqlx::query(
        "DELETE FROM engine_snapshots WHERE symbol = $1 AND snapshot_seq <= $2 - 3",
    )
    .bind(symbol)
    .bind(seq)
    .execute(pool)
    .await?;
    Ok(seq)
}

/// Load the latest snapshot for `symbol`: (snapshot, journal_position).
/// (snapshot, journal_recording_id, journal_position) of the latest.
pub async fn load_latest(
    pool: &sqlx::PgPool,
    symbol: &str,
) -> anyhow::Result<Option<(EngineSnapshot, i64, i64)>> {
    let row: Option<(Vec<u8>, i64, i64)> = sqlx::query_as(
        "SELECT payload, journal_recording_id, journal_position
           FROM engine_snapshots
          WHERE symbol = $1 ORDER BY snapshot_seq DESC LIMIT 1",
    )
    .bind(symbol)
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
    fn snapshot_uses_model_codes_and_refuses_esn1() {
        let snap = EngineSnapshot {
            orders: vec![Order::new(7, Side::Buy, 49_000, 10, TimeInForce::GTC, 100)],
            next_order_id: 8,
            trade_sequence: 3,
        };
        let bytes = serialize(&snap);
        assert_eq!(&bytes[0..4], b"ESN2");
        // Order record starts after the 24-byte header: u64 id, then side, then TIF.
        assert_eq!(bytes[24 + 8], 1, "buy = model code 1");
        assert_eq!(bytes[24 + 9], 1, "gtc = model code 1");

        let sell = EngineSnapshot {
            orders: vec![Order::new(9, Side::Sell, 50_000, 1, TimeInForce::PostOnly, 1)],
            ..EngineSnapshot::default()
        };
        let sell_bytes = serialize(&sell);
        assert_eq!(sell_bytes[24 + 8], 2, "sell = model code 2");
        assert_eq!(sell_bytes[24 + 9], 4, "post_only = model code 4");

        // An old ESN1 buffer (otherwise well formed) is refused.
        let mut old = bytes.clone();
        old[0..4].copy_from_slice(b"ESN1");
        assert!(deserialize(&old).is_none());

        // Zero (the old buy / gtc byte) is not a valid code.
        let mut zero_side = bytes.clone();
        zero_side[24 + 8] = 0;
        assert!(deserialize(&zero_side).is_none());
        let mut zero_tif = bytes;
        zero_tif[24 + 9] = 0;
        assert!(deserialize(&zero_tif).is_none());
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
}
