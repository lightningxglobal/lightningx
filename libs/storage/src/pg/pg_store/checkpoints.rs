/// Load committed checkpoint floors (startup).
pub async fn load_checkpoints(
    pool: &sqlx::PgPool,
) -> anyhow::Result<std::collections::HashMap<u16, u64>> {
    let rows: Vec<(i32, i64)> =
        sqlx::query_as("SELECT publisher_id, last_seq FROM persist_checkpoints")
            .fetch_all(pool)
            .await?;
    let mut floors = std::collections::HashMap::new();
    for (id, seq) in rows {
        // One row per (publisher, writer lane): everything at or below the
        // lowest lane has been applied by all of them.
        let seq = seq.max(0) as u64;
        floors
            .entry(id as u16)
            .and_modify(|floor: &mut u64| *floor = (*floor).min(seq))
            .or_insert(seq);
    }
    Ok(floors)
}

/// `persist_checkpoints.publisher_id` for one writer lane. Lane 0 keeps the
/// plain publisher id, so a single-lane writer reads and writes the rows it
/// always did.
pub(super) fn checkpoint_key(publisher_id: u16, lane: u16) -> i32 {
    i32::from(publisher_id) | i32::from(lane) << 16
}
