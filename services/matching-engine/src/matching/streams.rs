use super::*;

pub(crate) fn symbol_execution_path(dir: &Path, symbol: &str) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(
        !symbol.is_empty()
            && symbol
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == b'_'),
        "invalid symbol for local execution journal"
    );
    Ok(dir.join(format!("{symbol}.log")))
}

pub(crate) fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

pub(crate) fn symbol_bytes(symbol: &str) -> [u8; 16] {
    let mut out = [0u8; 16];
    let bytes = symbol.as_bytes();
    let copy_len = bytes.len().min(16);
    out[..copy_len].copy_from_slice(&bytes[..copy_len]);
    out
}

pub(crate) fn symbol_from_bytes(bytes: &[u8; 16]) -> &str {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(16);
    std::str::from_utf8(&bytes[..end]).unwrap_or("")
}

pub(crate) fn response_stream_count() -> u16 {
    std::env::var("ORDER_UPDATE_STREAM_COUNT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .filter(|&v| v > 0)
        .unwrap_or_else(lightning_domain::counter_shard::counter_shard_count)
}

/// Where the CANCELED answer to a cancel goes: the order's recorded owner
/// and stream, or the request's stream for an order seeded from PG (no
/// stream recorded: the requesting OMS shard owns the user), or the
/// request's participant and stream for an order this engine does not
/// track.
pub(crate) fn cancel_reply_route(
    recorded: Option<(u64, i32)>,
    request_participant: u64,
    request_stream: i32,
) -> (u64, i32) {
    match recorded {
        Some((owner, crate::boot::NO_STREAM)) => (owner, request_stream),
        Some(route) => route,
        None => (request_participant, request_stream),
    }
}

pub(crate) fn response_stream_index(stream_id: i32, publishers_len: usize) -> usize {
    if stream_id >= ORDER_UPDATE_STREAM_BASE {
        let idx = (stream_id - ORDER_UPDATE_STREAM_BASE) as usize;
        if idx < publishers_len {
            return idx;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Four OMS shards (streams 200..=203): the cancel of an order seeded
    /// from PG is answered on the requesting shard's stream, not shard 0's;
    /// a live order keeps the stream it was placed from.
    #[test]
    fn cancel_of_a_restored_order_answers_the_requesting_shard() {
        let shard =
            |n: u16| lightning_transport::aeron::aeron_channels::order_update_stream_for_desk(n);
        for n in 0..4 {
            assert_eq!(
                cancel_reply_route(Some((5, crate::boot::NO_STREAM)), 5, shard(n)),
                (5, shard(n))
            );
        }
        assert_eq!(
            cancel_reply_route(Some((6, shard(2))), 6, shard(1)),
            (6, shard(2)),
            "live order"
        );
        assert_eq!(
            cancel_reply_route(None, 9, shard(3)),
            (9, shard(3)),
            "unknown order"
        );
    }
}
