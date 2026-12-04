use super::*;

pub(super) fn symbol_execution_path(dir: &Path, symbol: &str) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(!symbol.is_empty() && symbol.bytes().all(|ch| ch.is_ascii_alphanumeric() || ch == b'_'),
        "invalid symbol for local execution journal");
    Ok(dir.join(format!("{symbol}.log")))
}

pub(super) fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

pub(super) fn symbol_bytes(symbol: &str) -> [u8; 16] {
    let mut out = [0u8; 16];
    let bytes = symbol.as_bytes();
    let copy_len = bytes.len().min(16);
    out[..copy_len].copy_from_slice(&bytes[..copy_len]);
    out
}

pub(super) fn symbol_from_bytes(bytes: &[u8; 16]) -> &str {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(16);
    std::str::from_utf8(&bytes[..end]).unwrap_or("")
}

pub(super) fn response_stream_count() -> u16 {
    std::env::var("ORDER_UPDATE_STREAM_COUNT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .filter(|&v| v > 0)
        .unwrap_or_else(lightning_domain::counter_shard::counter_shard_count)
}

pub(super) fn response_stream_index(stream_id: i32, publishers_len: usize) -> usize {
    if stream_id >= ORDER_UPDATE_STREAM_BASE {
        let idx = (stream_id - ORDER_UPDATE_STREAM_BASE) as usize;
        if idx < publishers_len {
            return idx;
        }
    }
    0
}
