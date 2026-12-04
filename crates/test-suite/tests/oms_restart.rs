use lightning_exchange_runtime::matching::execution_log::{ExecutionLog, Outcome};
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;

fn path() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oms-execution-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&dir).unwrap();
    dir.join("BTC_USDT.log")
}

#[test]
fn execution_result_survives_restart_after_order_is_terminal() {
    let path = path();
    let events = [
        (200, b"maker side".as_slice()),
        (201, b"taker side".as_slice()),
    ];
    let mut journal = ExecutionLog::open(&path).unwrap();
    assert_eq!(
        journal.commit(50, b"order", &events).unwrap(),
        Outcome::New(1)
    );
    assert_eq!(journal.commit(51, b"cancel", &[]).unwrap(), Outcome::New(2));
    drop(journal);

    let mut journal = ExecutionLog::open(&path).unwrap();
    assert_eq!(
        journal.commit(50, b"order", &[]).unwrap(),
        Outcome::Duplicate(1)
    );
    assert!(journal.commit(50, b"changed order", &[]).is_err());
    let original = journal.read(1).unwrap();
    assert_eq!(original.command_id, 50);
    assert_eq!(original.command, b"order");
    assert_eq!(
        original
            .events
            .iter()
            .map(|(stream, bytes)| (*stream, bytes.as_slice()))
            .collect::<Vec<_>>(),
        events
    );
    assert_eq!(journal.commit(52, b"next", &[]).unwrap(), Outcome::New(3));
}

#[test]
fn recover_only_the_committed_prefix() {
    let path = path();
    let mut journal = ExecutionLog::open(&path).unwrap();
    journal.commit(10, b"persisted", &[]).unwrap();
    drop(journal);
    let committed_len = fs::metadata(&path).unwrap().len();

    let mut tail = OpenOptions::new().append(true).open(&path).unwrap();
    tail.write_all(&[20, 0, 0, 0, 1, 2]).unwrap();
    tail.sync_all().unwrap();
    drop(tail);

    let mut journal = ExecutionLog::open(&path).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().len(), committed_len);
    assert_eq!(journal.read(1).unwrap().command, b"persisted");
    assert!(journal.read(2).is_err());
    assert_eq!(
        journal.commit(11, b"next after torn frame", &[]).unwrap(),
        Outcome::New(2)
    );
}

#[test]
fn complete_corrupt_record_prevents_trading_recovery() {
    let path = path();
    let mut journal = ExecutionLog::open(&path).unwrap();
    journal.commit(77, b"record", &[(201, b"OPEN")]).unwrap();
    drop(journal);
    let mut file = OpenOptions::new().write(true).open(&path).unwrap();
    file.seek(SeekFrom::End(-1)).unwrap();
    file.write_all(&[0]).unwrap();
    file.sync_all().unwrap();
    assert!(ExecutionLog::open(path).is_err());
}
