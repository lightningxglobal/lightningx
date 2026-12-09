use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

struct Request {
    body: Value,
    reply: mpsc::SyncSender<Value>,
}

/// One endpoint per symbol and slot. Only the matching thread changes its role.
pub(super) struct Endpoint {
    pending: Arc<AtomicBool>,
    requests: mpsc::Receiver<Request>,
}

fn transact(stream: &mut UnixStream, tx: &mpsc::SyncSender<Request>, signal: &AtomicBool) -> Result<()> {
    use std::io::Read;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut line = Vec::new();
    // Match the administration client's one-MiB reply bound. A cut contains a row
    // for every OMS publication; even 128 healthy images exceed the former 4 KiB.
    const MAX_CONTROL_BYTES: usize = 1024 * 1024;
    BufReader::new(&mut *stream).take(MAX_CONTROL_BYTES as u64 + 1).read_until(b'\n', &mut line)?;
    ensure!(line.len() <= MAX_CONTROL_BYTES && line.last() == Some(&b'\n'), "invalid control request");
    let body = serde_json::from_slice(&line)?;
    let (reply, result) = mpsc::sync_channel(1);
    tx.send(Request { body, reply })?;
    signal.store(true, Ordering::Release);
    serde_json::to_writer(&mut *stream, &result.recv()?)?;
    stream.write_all(b"\n")?;
    Ok(())
}

impl Endpoint {
    pub(super) fn open(root: &Path, slot: &str, symbol: &str) -> Result<Self> {
        let base = root.join(format!("{slot}.{symbol}"));
        let _guard = lock(&base.with_extension(format!("{symbol}.lock")))?;
        let path = PathBuf::from(format!("{}.sock", base.display()));
        match std::fs::remove_file(&path) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        let listener = UnixListener::bind(path)?;
        let pending = Arc::new(AtomicBool::new(false));
        let signal = pending.clone();
        let (tx, requests) = mpsc::sync_channel(1);
        std::thread::Builder::new().name("matcher-admin".into()).spawn(move || {
            let _guard = _guard;
            for conn in listener.incoming() {
                let Ok(mut stream) = conn else { break };
                if let Err(e) = transact(&mut stream, &tx, &signal) {
                    tracing::debug!("matcher control connection: {e}");
                }
            }
        })?;
        Ok(Self { pending, requests })
    }

    #[inline]
    pub(super) fn serve(&self, f: impl FnOnce(&Value) -> Result<Value>) {
        if !self.pending.load(Ordering::Acquire) { return; }
        self.pending.store(false, Ordering::Relaxed);
        if let Ok(request) = self.requests.try_recv() {
            let reply = match f(&request.body) {
                Ok(value) => serde_json::json!({"ok":value}),
                Err(e) => serde_json::json!({"error":e.to_string()}),
            };
            let _ = request.reply.send(reply);
        }
    }
}

pub(super) fn lock(path: &Path) -> Result<File> {
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
    file.try_lock().with_context(|| format!("already owned: {}", path.display()))?;
    Ok(file)
}

/// Read publication-limit keys only during registration. Each key starts with the
/// driver's original registration ID, session ID and stream ID (aeron_position.c).
pub(super) fn output_identity(dir: &str, sessions: &[(i32, i32)]) -> Result<Value> {
    use aeron_wrapper::bindings::aeron::*;
    use std::os::unix::fs::MetadataExt;
    type Keys = Vec<(i32, i32, i64)>;
    unsafe extern "C" fn collect(_: i64, _: i32, kind: i32, key: *const u8, len: usize,
        _: *const std::os::raw::c_char, _: usize, data: *mut std::ffi::c_void) {
        if kind != 1 || key.is_null() || len < 16 { return; }
        // Aeron supplies a readable key of len bytes and invokes this callback synchronously.
        let bytes = unsafe { std::slice::from_raw_parts(key, 16) };
        let registration = i64::from_ne_bytes(bytes[..8].try_into().unwrap());
        let session = i32::from_ne_bytes(bytes[8..12].try_into().unwrap());
        let stream = i32::from_ne_bytes(bytes[12..16].try_into().unwrap());
        unsafe { &mut *data.cast::<Keys>() }.push((stream, session, registration));
    }
    let stat = std::fs::metadata(Path::new(dir).join("cnc.dat"))?;
    let base = std::ffi::CString::new(dir)?;
    let mut cnc = std::ptr::null_mut();
    let mut keys = Keys::new();
    unsafe {
        ensure!(aeron_cnc_init(&mut cnc, base.as_ptr(), 1000) == 0, "open driver counters");
        aeron_counters_reader_foreach_counter(aeron_cnc_counters_reader(cnc), Some(collect),
            (&mut keys as *mut Keys).cast());
        aeron_cnc_close(cnc);
    }
    let mut outputs = Vec::new();
    for &(stream, session) in sessions {
        let mut found = keys.iter().filter(|key| (key.0, key.1) == (stream, session));
        outputs.push(*found.next().context("missing publication counter")?);
        ensure!(found.next().is_none(), "ambiguous publication counter");
    }
    Ok(serde_json::json!([stat.dev(), stat.ino(), outputs]))
}

/// Persist a complete receipt before exposing the next ownership transition.
pub(super) fn store(path: &Path, value: &Value) -> Result<()> {
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = File::create(&temp)?;
    serde_json::to_writer(&mut file, value)?;
    file.sync_all()?;
    std::fs::rename(temp, path)?;
    File::open(path.parent().context("missing control directory")?)?.sync_all()?;
    Ok(())
}

type SymbolWorker = (String, std::thread::JoinHandle<()>);

/// SIGINT/SIGTERM also serve unmanaged operator stops. Only an operation
/// addressed to this worker receives a durable completion acknowledgement.
fn stop_request(root: &Path, slot: &str, workers: &[SymbolWorker]) -> Result<Option<(PathBuf, Value)>> {
    let path = root.join(format!("{slot}.stop-request.json"));
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let request: Value = serde_json::from_slice(&bytes)?;
    if request["slot"] != slot || request["pid"] != std::process::id() { return Ok(None); }
    let stat = std::fs::read_to_string("/proc/self/stat")?;
    let birth = stat.rsplit_once(')').and_then(|(_, fields)| fields.split_whitespace().nth(19))
        .context("cannot read matcher process birth")?;
    if request["birth"] != birth { return Ok(None); }
    let token = request["token"].as_str().context("missing managed stop token")?;
    ensure!(token.len() == 32 && token.bytes().all(|b| b.is_ascii_hexdigit()), "invalid managed stop token");
    let mut hosted: Vec<&str> = workers.iter().map(|(s, _)| s.as_str()).collect();
    hosted.sort_unstable();
    ensure!(request["symbols"] == serde_json::json!(hosted), "managed stop symbol set differs");
    Ok(Some((root.join(format!("{slot}.stopped.json")), request)))
}

pub(crate) fn drain_and_confirm_stop(
    stop: &AtomicBool, workers: Vec<SymbolWorker>, managed: Option<(&Path, &str)>,
) -> Result<()> {
    let receipt = managed.map(|(root,slot)| stop_request(root,slot,&workers)).transpose();
    stop.store(true, Ordering::Release);
    let mut failed = Vec::new();
    for (symbol, worker) in workers {
        if worker.join().is_err() { failed.push(symbol); }
    }
    super::finish_audits()?;
    ensure!(failed.is_empty(), "failed to drain input WAL for {failed:?}");
    if let Some((path, request)) = receipt?.flatten() { store(&path, &request)?; }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn stop_receipt_requires_this_process_and_all_symbol_workers() {
        let dir = std::env::temp_dir().join(format!("matcher-stop-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
        }
        let _cleanup = Cleanup(dir.clone());
        let symbols = ["ETH_USDT".to_owned(), "BTC_USDT".to_owned()];
        let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
        let birth = stat.rsplit_once(')').unwrap().1.split_whitespace().nth(19).unwrap();
        let mut req = serde_json::json!({"slot":"b","pid":std::process::id(),"birth":birth,
            "symbols":["BTC_USDT","ETH_USDT"],"token":uuid::Uuid::new_v4().simple().to_string()});
        let path = dir.join("b.stop-request.json");
        let receipt = dir.join("b.stopped.json");
        let stopping = AtomicBool::new(false);
        let managed = Some((dir.as_path(), "b"));
        store(&path, &req).unwrap();
        let workers = vec![(symbols[0].clone(),std::thread::spawn(|| {})),
            (symbols[1].clone(),std::thread::spawn(|| panic!("injected snapshot failure")))];
        assert!(drain_and_confirm_stop(&stopping, workers, managed).is_err());
        assert!(!receipt.exists());
        req["birth"] = "old-process".into();
        store(&path, &req).unwrap();
        drain_and_confirm_stop(&stopping, Vec::new(), managed).unwrap();
        assert!(!receipt.exists());
        req["birth"] = birth.into();
        store(&path, &req).unwrap();
        let workers = symbols.iter().map(|s| (s.clone(),std::thread::spawn(|| {}))).collect();
        drain_and_confirm_stop(&stopping, workers, managed).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&std::fs::read(receipt).unwrap()).unwrap(), req);
    }

    #[test]
    fn control_transports_a_cut_with_many_independent_oms_images() {
        let (mut sender, mut listener) = UnixStream::pair().unwrap();
        let (tx, rx) = mpsc::sync_channel::<Request>(1);
        let images: Vec<_> = (0..128).map(|i| serde_json::json!(
            {"session":i,"publication":i+1000,"end":8192,"horizon":12288}
        )).collect();
        let body = serde_json::json!({"cmd":"cover","boundaries":{"images":images}});
        sender.write_all(&serde_json::to_vec(&body).unwrap()).unwrap();
        sender.write_all(b"\n").unwrap();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                if let Ok(request) = rx.recv() {
                    assert_eq!(request.body, body);
                    request.reply.send(Value::Bool(true)).unwrap();
                }
            });
            let reply = transact(&mut listener, &tx, &AtomicBool::new(false));
            drop(tx);
            reply.unwrap();
        });
    }
}
