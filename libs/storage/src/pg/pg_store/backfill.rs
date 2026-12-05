use super::*;

/// Stats from `backfill_from_redis` — how many ids were checked, how
/// many were missing in PG, how many we successfully INSERTed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BackfillStats {
    pub redis_orders_scanned: u64,
    pub missing_in_pg: u64,
    pub backfilled: u64,
    /// Could not decode the Redis HASH (incomplete fields, bad parse).
    /// These are dropped rather than inserted with sentinels.
    pub skipped_decode: u64,
}

/// Recover PG state for orders that exist in Redis but not in PG. This
/// happens after a pg-writer restart that left a gap (the Aeron persist
/// stream is not replayable — frames published before the subscriber
/// joins are lost).
///
/// Approach:
/// 1. Read Redis `active_orders` SMEMBERS.
/// 2. Ask PG which of those ids already exist.
/// 3. For each missing id, HGETALL `order:{id}` → INSERT into PG using
///    UNNEST batching. Same code path as flush_upserts.
///
/// Idempotent — safe to call alongside live writes; the INSERT uses
/// ON CONFLICT DO UPDATE so concurrent pg-writer flushes don't conflict.
pub async fn backfill_from_redis(
    pg: &PgPool,
    conn: &mut redis::aio::MultiplexedConnection,
) -> anyhow::Result<BackfillStats> {
    use redis::AsyncCommands;
    use std::collections::HashSet;

    let mut stats = BackfillStats::default();

    let redis_ids: Vec<i64> = conn
        .smembers(crate::redis_store::KEY_ACTIVE_ORDERS)
        .await?;
    stats.redis_orders_scanned = redis_ids.len() as u64;
    if redis_ids.is_empty() {
        return Ok(stats);
    }

    let pg_existing: Vec<(i64,)> =
        sqlx::query_as("SELECT id FROM orders WHERE id = ANY($1::bigint[])")
            .bind(&redis_ids)
            .fetch_all(pg)
            .await?;
    let pg_set: HashSet<i64> = pg_existing.into_iter().map(|(id,)| id).collect();

    let missing: Vec<i64> = redis_ids
        .into_iter()
        .filter(|id| !pg_set.contains(id))
        .collect();
    stats.missing_in_pg = missing.len() as u64;
    if missing.is_empty() {
        return Ok(stats);
    }

    // Pull HGETALL for every missing id in one pipelined burst.
    let mut pipe = redis::pipe();
    for id in &missing {
        pipe.hgetall(crate::redis_store::key_order(*id));
    }
    let hashes: Vec<std::collections::HashMap<String, String>> = pipe.query_async(conn).await?;

    let mut batch = PgWriteBatch::new();
    for (id, h) in missing.iter().zip(hashes.into_iter()) {
        // The same hash decoding as the Redis readers; an incomplete hash
        // is dropped rather than inserted with sentinels. The row then
        // goes through the same checks as an `OrderUpsertV2` frame.
        let Some(payload) = crate::redis_store::order_payload_from_hash(*id, &h) else {
            stats.skipped_decode += 1;
            continue;
        };
        if !batch.push_order_upsert_v2(&payload) {
            stats.skipped_decode += 1;
        }
    }

    let written = batch.flush(pg).await?;
    stats.backfilled = written as u64;
    Ok(stats)
}
