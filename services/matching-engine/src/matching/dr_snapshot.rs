#[cfg(test)]
mod tests {
    use super::*;
    use lightning_matching_core::order::{Order, Side, TimeInForce};

    #[test]
    fn damaged_latest_snapshot_falls_back_with_routes_fills_and_output_sequences() {
        let dir = std::env::temp_dir().join(format!("matcher-dr-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) { std::fs::remove_dir_all(&self.0).unwrap(); }
        }
        let _cleanup = Cleanup(dir.clone());
        let mut maker = Order::new(94, Side::Sell, 100, 8, TimeInForce::GTC, 51);
        maker.filled_lots = 3;
        let mut snap = Snapshot {
            sequence: 19, book: FifoSnapshot { next_order_id: 95, trade_sequence: 7, orders: vec![maker] },
            routes: [(94, (18, 202))].into(), outputs: vec![17, 13], depth_seq: 3,
            last_trade_ticks: 103, halted: false, window_start: 41, window_open: 100, halted_until: 200,
        };
        let identity = Identity { symbol: *b"BTC_USDT\0\0\0\0\0\0\0\0", history: 9, policy: [42; POLICY_WORDS] };
        save(&dir, &identity, &snap).unwrap();
        snap.sequence = 28;
        let path = save(&dir, &identity, &snap).unwrap();
        assert_eq!(save(&dir, &identity, &snap).unwrap(), path);
        snap.sequence = 18;
        assert!(save(&dir, &identity, &snap).is_err());
        snap.sequence = 28;
        snap.outputs[1] += 1;
        assert!(save(&dir, &identity, &snap).is_err());
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[12] ^= 1;
        std::fs::write(&path, &bytes).unwrap();
        let loaded = latest(&dir, &identity).unwrap().unwrap();
        assert_eq!(loaded.sequence, 19);
        assert_eq!(loaded.outputs, [17, 13]);
        assert_eq!(loaded.routes[&94], (18, 202));
        assert_eq!(loaded.book.orders[0].remaining_lots(), 5);
        assert_eq!(loaded.halted_until, 200);
        std::fs::write(&path, &bytes[..20]).unwrap();
        assert_eq!(latest(&dir, &identity).unwrap().unwrap().sequence, 19);
        bytes[12] ^= 1;
        // The last row stores filled_lots 24 bytes from its start.
        let row = bytes.len() - 4 - usize::from(ROW_BLOCK);
        bytes[row+24..row+32].copy_from_slice(&8i64.to_le_bytes());
        let crc = bytes.len() - 4;
        let checksum = crc32c::crc32c(&bytes[..crc]);
        bytes[crc..].copy_from_slice(&checksum.to_le_bytes());
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(latest(&dir, &identity).unwrap().unwrap().sequence, 19);
        assert_eq!(oldest_kept(&dir, &identity).unwrap(), Some(19));
        let other = Identity { history: 11, ..identity };
        assert!(latest(&dir, &other).is_err());
    }
}

use anyhow::{Context, Result, bail, ensure};
use lightning_matching_core::engine::FifoSnapshot;
use lightning_matching_core::order::{Order, Side, TimeInForce};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const POLICY_WORDS: usize = 21;
const FIXED_BLOCK: u16 = 16 + 8 * (10 + POLICY_WORDS as u16) + 1;
const ROW_BLOCK: u16 = 54;
const TEMPLATE: u16 = 1;
const SCHEMA: u16 = 2;
const VERSION: u16 = 1;

#[derive(PartialEq, Eq)]
pub(super) struct Identity {
    pub symbol: [u8; 16],
    pub history: u64,
    pub policy: [u64; POLICY_WORDS],
}

pub(super) struct Snapshot {
    pub sequence: u64,
    pub book: FifoSnapshot,
    pub routes: HashMap<u64, (u64, i32)>,
    pub outputs: Vec<u64>,
    pub depth_seq: u64,
    pub last_trade_ticks: i64,
    pub halted: bool,
    pub window_start: u64,
    pub window_open: i64,
    pub halted_until: u64,
}

fn group(bytes: &mut Vec<u8>, block: u16, rows: usize) -> Result<()> {
    bytes.extend(block.to_le_bytes());
    bytes.extend(u32::try_from(rows)?.to_le_bytes());
    Ok(())
}

fn encode(id: &Identity, snap: &Snapshot) -> Result<Vec<u8>> {
    snap.book.validate().map_err(anyhow::Error::msg)?;
    let mut bytes = Vec::new();
    for field in [FIXED_BLOCK, TEMPLATE, SCHEMA, VERSION] { bytes.extend(field.to_le_bytes()); }
    bytes.extend(id.symbol);
    for field in [id.history, snap.sequence, snap.book.next_order_id, snap.book.trade_sequence,
        snap.depth_seq, snap.last_trade_ticks as u64, snap.window_start, snap.window_open as u64,
        snap.halted_until, 1 /* matching policy version */] { bytes.extend(field.to_le_bytes()); }
    for field in id.policy { bytes.extend(field.to_le_bytes()); }
    bytes.push(u8::from(snap.halted));
    group(&mut bytes, 8, snap.outputs.len())?;
    for seq in &snap.outputs { bytes.extend(seq.to_le_bytes()); }
    group(&mut bytes, ROW_BLOCK, snap.book.orders.len())?;
    ensure!(snap.routes.len() == snap.book.orders.len(), "snapshot route count");
    for order in &snap.book.orders {
        let &(user, stream) = snap.routes.get(&order.id).context("resting order has no route")?;
        for field in [order.id, order.price_ticks as u64, order.quantity_lots as u64,
            order.filled_lots as u64, order.timestamp, user] { bytes.extend(field.to_le_bytes()); }
        bytes.extend(stream.to_le_bytes());
        bytes.extend([order.side.code(), order.time_in_force.code()]);
    }
    bytes.extend(crc32c::crc32c(&bytes).to_le_bytes());
    Ok(bytes)
}

fn take<const N: usize>(input: &mut &[u8]) -> Result<[u8; N]> {
    let mut field = [0; N];
    input.read_exact(&mut field)?;
    Ok(field)
}
fn word(input: &mut &[u8]) -> Result<u64> { Ok(u64::from_le_bytes(take(input)?)) }
fn count(input: &mut &[u8], block: u16) -> Result<usize> {
    ensure!(u16::from_le_bytes(take(input)?) == block, "snapshot group length");
    let rows = u32::from_le_bytes(take(input)?) as usize;
    ensure!(rows <= input.len() / usize::from(block), "truncated snapshot group");
    Ok(rows)
}

fn decode(id: &Identity, bytes: &[u8]) -> Result<Snapshot> {
    let (mut input, crc) = bytes.split_at(bytes.len().checked_sub(4).context("missing CRC")?);
    ensure!(crc32c::crc32c(input).to_le_bytes() == crc, "snapshot checksum");
    for expected in [FIXED_BLOCK, TEMPLATE, SCHEMA, VERSION] {
        ensure!(u16::from_le_bytes(take(&mut input)?) == expected, "incompatible SBE snapshot");
    }
    ensure!(take::<16>(&mut input)? == id.symbol && word(&mut input)? == id.history, "foreign snapshot");
    let sequence = word(&mut input)?;
    let next_order_id = word(&mut input)?;
    let trade_sequence = word(&mut input)?;
    let depth_seq = word(&mut input)?;
    let last_trade_ticks = word(&mut input)? as i64;
    let window_start = word(&mut input)?;
    let window_open = word(&mut input)? as i64;
    let halted_until = word(&mut input)?;
    ensure!(word(&mut input)? == 1, "unknown matching policy version");
    for expected in id.policy { ensure!(expected == word(&mut input)?, "incompatible matching rules"); }
    let halted = match take::<1>(&mut input)? { [0] => false, [1] => true, _ => bail!("invalid halt flag") };
    let n = count(&mut input, 8)?;
    let outputs = (0..n).map(|_| word(&mut input)).collect::<Result<Vec<_>>>()?;
    let n = count(&mut input, ROW_BLOCK)?;
    let mut orders = Vec::with_capacity(n);
    let mut routes = HashMap::with_capacity(n);
    for _ in 0..n {
        let order_id = word(&mut input)?;
        let price = word(&mut input)? as i64;
        let qty = word(&mut input)? as i64;
        let filled = word(&mut input)? as i64;
        let ts = word(&mut input)?;
        let user = word(&mut input)?;
        let stream = i32::from_le_bytes(take(&mut input)?);
        let [side, tif] = take(&mut input)?;
        let mut order = Order::new(order_id, Side::from_code(side).context("invalid side")?,
            price, qty, TimeInForce::from_code(tif).context("invalid TIF")?, ts);
        order.filled_lots = filled;
        orders.push(order);
        ensure!(routes.insert(order_id, (user, stream)).is_none(), "duplicate resting order");
    }
    ensure!(input.is_empty(), "trailing snapshot data");
    let book = FifoSnapshot { orders, next_order_id, trade_sequence };
    book.validate().map_err(anyhow::Error::msg)?;
    Ok(Snapshot { sequence, book,
        routes, outputs, depth_seq, last_trade_ticks, halted, window_start, window_open, halted_until })
}

fn snapshots(dir: &Path) -> Result<Vec<(u64, PathBuf)>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().and_then(|s| s.to_str()) == Some("sbe")
            && let Some(seq) = path.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse().ok()) {
            files.push((seq, path));
        }
    }
    files.sort_unstable_by_key(|(seq, _)| std::cmp::Reverse(*seq));
    Ok(files)
}

pub(super) fn save(dir: &Path, id: &Identity, snap: &Snapshot) -> Result<PathBuf> {
    let bytes = encode(id, snap)?;
    let dest = dir.join(format!("{}.sbe", snap.sequence));
    if let Some((max, _)) = snapshots(dir)?.first() {
        ensure!(snap.sequence >= *max, "snapshot position moved backwards");
        if snap.sequence == *max {
            ensure!(fs::read(&dest)? == bytes, "conflicting snapshot at {}", snap.sequence);
            File::open(dir)?.sync_all()?;
            return Ok(dest);
        }
    }
    // Each worker owns its snapshot directory and serializes snapshot requests.
    let tmp = dir.join("snapshot.tmp");
    let mut file = OpenOptions::new().create(true).truncate(true).write(true).open(&tmp)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    fs::rename(tmp, &dest)?;
    let directory = File::open(dir)?;
    directory.sync_all()?;
    // A corrupt previous snapshot must never displace the last usable one.
    let mut intact = 0;
    for (seq, path) in snapshots(dir)? {
        if intact >= 2 { fs::remove_file(path)?; }
        else if decode(id, &fs::read(path)?).is_ok_and(|s| s.sequence == seq) { intact += 1; }
    }
    directory.sync_all()?;
    Ok(dest)
}

/// Sequence of the oldest intact snapshot still kept. Anything the log held up
/// to this point is no longer needed to recover; `None` means no usable snapshot.
pub(super) fn oldest_kept(dir: &Path, id: &Identity) -> Result<Option<u64>> {
    let mut oldest = None;
    for (seq, path) in snapshots(dir)? {
        if decode(id, &fs::read(path)?).is_ok_and(|s| s.sequence == seq) { oldest = Some(seq); }
    }
    Ok(oldest)
}

pub(super) fn latest(dir: &Path, id: &Identity) -> Result<Option<Snapshot>> {
    let mut error = None;
    for (seq, path) in snapshots(dir)? {
        let decoded = fs::read(&path).map_err(anyhow::Error::from).and_then(|bytes| decode(id, &bytes));
        match decoded {
            Ok(snap) if snap.sequence == seq => return Ok(Some(snap)),
            Ok(_) => error = Some(anyhow::anyhow!("filename and snapshot sequence disagree")),
            Err(e) => error = Some(e.context(path.display().to_string())),
        }
    }
    match error { Some(e) => Err(e), None => Ok(None) }
}
