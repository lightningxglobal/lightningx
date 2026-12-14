//! Process-wide instrument id table: the persist frames carry a 2-byte
//! `instrument_id`; the `symbols` table (migration 050) is the source of
//! truth, and every process that builds or reads such a frame installs it
//! once at start-up. An id is never reassigned, so a table loaded at start
//! stays valid; a symbol listed later needs a restart of the readers.

use arc_swap::ArcSwap;
use std::sync::{Arc, LazyLock};

static TABLE: LazyLock<ArcSwap<Vec<(u16, [u8; 16])>>> =
    LazyLock::new(|| ArcSwap::from_pointee(Vec::new()));
/// The same entries ordered by symbol, so `id_of` is a binary search.
static BY_SYMBOL: LazyLock<ArcSwap<Vec<([u8; 16], u16)>>> =
    LazyLock::new(|| ArcSwap::from_pointee(Vec::new()));

fn store(table: Vec<(u16, [u8; 16])>) {
    let mut by_symbol: Vec<_> = table.iter().map(|e| (e.1, e.0)).collect();
    by_symbol.sort_unstable();
    BY_SYMBOL.store(Arc::new(by_symbol));
    TABLE.store(Arc::new(table));
}

/// Replace the table. Ids are 1..=65535 and unique, symbols unique and non-empty.
pub fn install(entries: impl IntoIterator<Item = (u16, [u8; 16])>) -> Result<(), String> {
    let mut table: Vec<(u16, [u8; 16])> = entries.into_iter().collect();
    table.sort_unstable();
    for (id, symbol) in &table {
        if *id == 0 || symbol[0] == 0 {
            return Err(format!("invalid instrument entry id {id}"));
        }
    }
    if table.windows(2).any(|w| w[0].0 == w[1].0) {
        return Err("duplicate instrument id".into());
    }
    let mut symbols: Vec<_> = table.iter().map(|e| e.1).collect();
    symbols.sort_unstable();
    if symbols.windows(2).any(|w| w[0] == w[1]) {
        return Err("duplicate instrument symbol".into());
    }
    store(table);
    Ok(())
}

/// Replace the table with the rows of `symbols` (`instrument_id`, `symbol`);
/// an empty set is refused, because every frame would then fail to resolve.
pub fn install_rows(rows: impl IntoIterator<Item = (i32, String)>) -> Result<usize, String> {
    let mut entries = Vec::new();
    for (id, symbol) in rows {
        let id = u16::try_from(id).map_err(|_| format!("instrument id {id} out of range"))?;
        if symbol.is_empty() || symbol.len() > 16 {
            return Err(format!("instrument symbol {symbol:?} does not fit 16 bytes"));
        }
        entries.push((id, crate::wire::persist_event::pack_str(&symbol)));
    }
    if entries.is_empty() {
        return Err("no symbol has an instrument id (symbols.instrument_id)".into());
    }
    let count = entries.len();
    install(entries)?;
    Ok(count)
}

/// The id of a symbol, `0` (never allocated) when it is not in the table.
pub fn id_of(symbol: &[u8; 16]) -> u16 {
    let table = BY_SYMBOL.load();
    table.binary_search_by(|e| e.0.cmp(symbol)).map_or(0, |i| table[i].1)
}

/// The symbol of an id, `None` when it is not in the table.
pub fn symbol_of(id: u16) -> Option<[u8; 16]> {
    let table = TABLE.load();
    table.binary_search_by_key(&id, |e| e.0).ok().map(|i| table[i].1)
}

/// The id of a symbol, allocating the next free id when it is new. For
/// tests and tools that have no `symbols` table; safe to call from many
/// threads, and an id once handed out stays.
pub fn ensure(symbol: &[u8; 16]) -> u16 {
    // One writer at a time, so the two tables are never rebuilt out of order.
    static WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _writer = WRITER.lock().unwrap_or_else(|e| e.into_inner());
    let mut id = 0;
    TABLE.rcu(|table| {
        let mut table = table.as_ref().clone();
        id = match table.iter().find(|e| &e.1 == symbol) {
            Some(e) => e.0,
            None => {
                let next = table.iter().map(|e| e.0).max().unwrap_or(0) + 1;
                table.push((next, *symbol));
                table.sort_unstable();
                next
            }
        };
        table
    });
    let table = TABLE.load();
    let mut by_symbol: Vec<_> = table.iter().map(|e| (e.1, e.0)).collect();
    by_symbol.sort_unstable();
    BY_SYMBOL.store(Arc::new(by_symbol));
    id
}

/// The symbol bytes of an id for an edge that needs the symbol back (wire frames, SQL): all
/// zero when the id is not in the table, which every reader refuses as unlisted.
pub fn symbol_bytes(id: u16) -> [u8; 16] {
    symbol_of(id).unwrap_or([0; 16])
}

/// The symbol text of an id, `None` when the id is not in the table.
pub fn symbol_string(id: u16) -> Option<String> {
    symbol_of(id).map(|s| crate::wire::persist_event::unpack_str(&s).to_owned())
}

/// `(id, symbol)` of every installed instrument.
pub fn all() -> Vec<(u16, [u8; 16])> {
    TABLE.load().as_ref().clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::persist_event::pack_str;

    #[test]
    fn ids_and_symbols_map_both_ways_and_reject_bad_tables() {
        install([(7, pack_str("BTC_USDT")), (3, pack_str("ETH_USDT"))]).unwrap();
        assert_eq!(id_of(&pack_str("BTC_USDT")), 7);
        assert_eq!(symbol_of(3), Some(pack_str("ETH_USDT")));
        assert_eq!(id_of(&pack_str("SOL_USDT")), 0);
        assert_eq!(symbol_of(9), None);
        assert!(install([(0, pack_str("A"))]).is_err());
        assert!(install([(1, pack_str("A")), (1, pack_str("B"))]).is_err());
        assert!(install([(1, pack_str("A")), (2, pack_str("A"))]).is_err());
        assert_eq!(id_of(&pack_str("BTC_USDT")), 7, "a rejected table changes nothing");
        assert_eq!(ensure(&pack_str("BTC_USDT")), 7);
        let new = ensure(&pack_str("SOL_USDT"));
        assert_eq!((new, ensure(&pack_str("SOL_USDT"))), (8, 8));
    }
}
