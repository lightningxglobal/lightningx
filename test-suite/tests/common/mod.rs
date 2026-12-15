//! Shared harness for chaos / failover drills: ArchivingMediaDriver
//! lifecycle, child-process management with SIGKILL, and wait helpers.
#![allow(dead_code)]

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub fn workspace_root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/.."))
}

pub fn jar_path() -> Option<String> {
    [
        std::env::var("AERON_ALL_JAR").ok(),
        Some(
            "/home/alpha/work/3party/aeron/aeron-all/build/libs/aeron-all-1.52.0-SNAPSHOT.jar"
                .into(),
        ),
    ]
    .into_iter()
    .flatten()
    .map(|p| workspace_root().join(p))
    .find(|p| p.exists())
    .map(|p| p.to_string_lossy().into_owned())
}

/// A localhost port that is free for both TCP and UDP right now, and that
/// this process has not handed out before. The OS may give it to someone
/// else before the child binds it; that race is accepted.
pub fn free_port() -> u16 {
    use std::collections::HashSet;
    use std::sync::Mutex;
    static GIVEN: Mutex<Option<HashSet<u16>>> = Mutex::new(None);
    loop {
        let tcp = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a free TCP port");
        let port = tcp.local_addr().unwrap().port();
        if std::net::UdpSocket::bind(("127.0.0.1", port)).is_err() {
            continue;
        }
        if GIVEN
            .lock()
            .unwrap()
            .get_or_insert_with(HashSet::new)
            .insert(port)
        {
            return port;
        }
    }
}

/// A `free_port()` taken on first use and fixed for the process, for a
/// `static` that replaces a `const` port in a file with one test.
/// Displays as the number, so `format!("{CONTROL_PORT}")` still works.
pub struct LazyPort(std::sync::OnceLock<u16>);

impl LazyPort {
    pub const fn new() -> Self {
        Self(std::sync::OnceLock::new())
    }
    pub fn get(&self) -> u16 {
        *self.0.get_or_init(free_port)
    }
}

impl std::fmt::Display for LazyPort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.get().fmt(f)
    }
}

/// HTTP client timeout for drills against a freshly started desk. They
/// check correctness, not latency; under a parallel run the first
/// register/login (bcrypt cost 12, about 0.6 s in a debug build) took
/// longer than 5 s when the machine was overloaded.
pub const DRILL_HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// Root for test scratch files: `$LT_SCRATCH` when set (on 88 a directory
/// on the root disk, because /tmp has a per-user quota), else the system
/// temp dir.
pub fn scratch_root() -> std::path::PathBuf {
    std::env::var_os("LT_SCRATCH")
        .map(Into::into)
        .unwrap_or_else(std::env::temp_dir)
}

pub struct DriverGuard {
    child: Child,
    /// Kills the driver if this test process dies without dropping the
    /// guard (a signal such as SIGBUS, or a SIGKILL): a leftover driver
    /// keeps the archive control port and breaks the next run.
    reaper: Option<Child>,
    pub dir: std::path::PathBuf,
    pub aeron_dir: String,
    pub control_channel: String,
}

impl Drop for DriverGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reaper) = &mut self.reaper {
            let _ = reaper.kill();
            let _ = reaper.wait();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Start an ArchivingMediaDriver with production durability settings
/// (file.sync.level=2) on a unique control port + temp dirs.
pub fn start_archiving_driver(jar: &str, control_port: u16) -> std::io::Result<DriverGuard> {
    start_archiving_driver_with(jar, control_port, &[])
}

/// [`start_archiving_driver`] with extra `-D` system properties for the
/// driver (e.g. a small IPC term so a stalled subscriber back-pressures
/// publishers quickly).
pub fn start_archiving_driver_with(
    jar: &str,
    control_port: u16,
    props: &[&str],
) -> std::io::Result<DriverGuard> {
    let base = scratch_root().join(format!(
        "chaos-{}-{}-{}",
        control_port,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&base)?;
    let aeron_dir = base.join("driver").to_string_lossy().into_owned();
    let archive_dir = base.join("archive").to_string_lossy().into_owned();
    let control_channel = format!("aeron:udp?endpoint=localhost:{control_port}");

    let child = Command::new("java")
        .arg("--add-opens")
        .arg("java.base/jdk.internal.misc=ALL-UNNAMED")
        .arg("--add-opens")
        .arg("java.base/sun.nio.ch=ALL-UNNAMED")
        .arg("-cp")
        .arg(jar)
        .arg(format!("-Daeron.dir={aeron_dir}"))
        .arg(format!("-Daeron.archive.dir={archive_dir}"))
        .arg(format!("-Daeron.archive.control.channel={control_channel}"))
        .arg("-Daeron.archive.replication.channel=aeron:udp?endpoint=localhost:0")
        .arg("-Daeron.archive.recording.events.enabled=false")
        .arg("-Daeron.archive.file.sync.level=2")
        .arg("-Daeron.archive.catalog.file.sync.level=2")
        .arg("-Daeron.threading.mode=SHARED")
        .arg("-Daeron.archive.threading.mode=SHARED")
        .arg("-Daeron.shared.idle.strategy=sleep-ns")
        .args(props)
        .arg("io.aeron.archive.ArchivingMediaDriver")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    // Polls this process; once it is gone, SIGKILLs the driver (only if
    // that pid is still an ArchivingMediaDriver, against pid reuse).
    let reaper = Command::new("sh")
        .arg("-c")
        .arg(format!(
            "while kill -0 {test} 2>/dev/null; do sleep 1; done; \
             grep -q ArchivingMediaDriver /proc/{driver}/cmdline 2>/dev/null && kill -9 {driver}",
            test = std::process::id(),
            driver = child.id(),
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok();

    Ok(DriverGuard {
        child,
        reaper,
        dir: base,
        aeron_dir,
        control_channel,
    })
}

/// A child process that is SIGKILLed on drop (never leaks across panics).
pub struct ProcGuard {
    pub child: Option<Child>,
    pub name: String,
}

impl ProcGuard {
    pub fn spawn(name: &str, cmd: &mut Command) -> std::io::Result<Self> {
        if matches!(Path::new(cmd.get_program()).file_name().and_then(|s| s.to_str()),
            Some("exchange-engine" | "oms"))
            && !cmd.get_envs().any(|(key, value)| key == "CATALOG_CONFIG" && value.is_some())
        {
            cmd.env_remove("CATALOG_CONFIG").env("TEST_STATIC_TRADING_RULES", "1");
        }
        if matches!(name, "pg-writer" | "redis-writer")
            && !cmd.get_envs().any(|(key, value)| key == "CATALOG_CONFIG" && value.is_some())
        {
            // Legacy single-desk tests have no catalog process.
            cmd.env_remove("CATALOG_CONFIG").env("TEST_WRITER_HISTORY_ONLY", "1");
        }
        let child = cmd.spawn()?;
        Ok(Self {
            child: Some(child),
            name: name.to_string(),
        })
    }

    /// SIGKILL — the whole point of a chaos drill: no graceful anything.
    pub fn kill9(&mut self) {
        if let Some(c) = &mut self.child {
            let _ = c.kill();
            let _ = c.wait();
        }
        self.child = None;
    }

    /// OS pid of the running child (for /proc sampling), if alive.
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(|c| c.id())
    }

    /// How the child ended, if it has (e.g. `signal: 7 (SIGBUS)`).
    pub fn exit_status(&mut self) -> Option<std::process::ExitStatus> {
        self.child
            .as_mut()
            .and_then(|c| c.try_wait().ok().flatten())
    }

    pub fn is_running(&mut self) -> bool {
        match &mut self.child {
            Some(c) => matches!(c.try_wait(), Ok(None)),
            None => false,
        }
    }
}

impl Drop for ProcGuard {
    fn drop(&mut self) {
        self.kill9();
    }
}

pub fn wait_for<T>(what: &str, timeout: Duration, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(v) = probe() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn pg_url() -> String {
    std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://user:password@localhost:5432/mydb".to_string())
}

/// Move `amount_atoms` USDT from the user's wallet into their trading
/// account through `POST /api/transfers`, then wait until the transfer row
/// is `done` (10 s limit). Panics on a rejected transfer or a timeout.
pub async fn transfer_to_trading(
    http: &reqwest::Client,
    base: &str,
    token: &str,
    amount_atoms: i64,
) {
    let client_transfer_id = format!("test-{}", uuid::Uuid::new_v4().simple());
    let reply: serde_json::Value = http
        .post(format!("{base}/api/transfers"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "direction": "to_trading",
            "amount": lightning_domain::money::AmountAtoms::from_atoms(amount_atoms).to_decimal_string(),
            "client_transfer_id": client_transfer_id,
        }))
        .send()
        .await
        .expect("transfer")
        .json()
        .await
        .expect("transfer json");
    assert!(
        reply["status"] == "pending" || reply["status"] == "done",
        "transfer not accepted: {reply}"
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let listed: serde_json::Value = http
            .get(format!("{base}/api/transfers"))
            .bearer_auth(token)
            .send()
            .await
            .expect("list transfers")
            .json()
            .await
            .expect("list transfers json");
        let status = listed["transfers"]
            .as_array()
            .and_then(|rows| {
                rows.iter()
                    .find(|r| r["client_transfer_id"] == client_transfer_id.as_str())
            })
            .map(|r| r["status"].clone());
        if status.as_ref().is_some_and(|s| s == "done") {
            return;
        }
        assert!(
            status.as_ref().is_none_or(|s| s == "pending"),
            "transfer {client_transfer_id} failed: {listed}"
        );
        assert!(
            Instant::now() < deadline,
            "transfer {client_transfer_id} not done after 10 s: {listed}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The money on record in PostgreSQL for a set of users, read in one
/// statement (one snapshot). Conservation: `wallets + trading_cash +
/// pending_in` plus the insurance fund's change equals what was paid in.
/// Fees and funding residue go to the insurance fund; realised PnL and
/// funding payments move between the users' cash; a Pending transfer in
/// has left the wallet but not yet reached the trading account, while a
/// Pending transfer out has changed neither row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FundsOnRecord {
    /// Σ USDT wallet balances (a withdrawal hold is still in the balance).
    pub wallets: i64,
    /// Σ `risk_accounts.cash_atoms`: trading-account equity without uPnL.
    pub trading_cash: i64,
    /// Σ amounts of the users' Pending transfers into trading.
    pub pending_in: i64,
    /// The global insurance fund.
    pub insurance: i64,
}

impl FundsOnRecord {
    pub fn users_total(&self) -> i64 {
        self.wallets + self.trading_cash + self.pending_in
    }
}

pub async fn funds_on_record(pg: &sqlx::PgPool, users: &[i64]) -> FundsOnRecord {
    let (wallets, trading_cash, pending_in, insurance): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT
            (SELECT COALESCE(SUM(balance_atoms), 0)::bigint FROM accounts
              WHERE user_id = ANY($1) AND asset = 'USDT'),
            (SELECT COALESCE(SUM(cash_atoms), 0)::bigint FROM risk_accounts
              WHERE user_id = ANY($1)),
            (SELECT COALESCE(SUM(amount_atoms), 0)::bigint FROM transfers
              WHERE user_id = ANY($1) AND direction = $2 AND status = $3),
            (SELECT COALESCE(SUM(balance_atoms), 0)::bigint FROM insurance_fund)",
    )
    .bind(users)
    .bind(i16::from(
        lightning_model::TransferDirection::ToTrading.code(),
    ))
    .bind(i16::from(lightning_model::TransferStatus::Pending.code()))
    .fetch_one(pg)
    .await
    .expect("funds on record");
    FundsOnRecord {
        wallets,
        trading_cash,
        pending_in,
        insurance,
    }
}

pub type WsSocket = fastwebsockets::WebSocket<hyper_util::rt::TokioIo<hyper::upgrade::Upgraded>>;

struct SpawnExecutor;

impl<F: std::future::Future<Output = ()> + Send + 'static> hyper::rt::Executor<F>
    for SpawnExecutor
{
    fn execute(&self, future: F) {
        tokio::spawn(future);
    }
}

/// Opens `ws://127.0.0.1:<port>/ws` and authenticates with a JWT.
pub async fn ws_connect(port: u16, token: &str) -> WsSocket {
    ws_connect_path(port, token, "/ws").await
}

pub async fn ws_connect_path(port: u16, token: &str, path: &str) -> WsSocket {
    use fastwebsockets::{Frame, handshake};
    let address = format!("127.0.0.1:{port}");
    let request = hyper::Request::builder()
        .uri(format!("http://{address}{path}"))
        .header("Host", &address)
        .header("Upgrade", "websocket")
        .header("Connection", "upgrade")
        .header("Sec-WebSocket-Key", handshake::generate_key())
        .header("Sec-WebSocket-Version", "13")
        .body(http_body_util::Empty::<hyper::body::Bytes>::new())
        .expect("ws request");
    let stream = tokio::net::TcpStream::connect(&address)
        .await
        .expect("ws connect");
    let (mut socket, _) = handshake::client(&SpawnExecutor, request, stream)
        .await
        .expect("ws handshake");
    let login = serde_json::json!({"type": "auth", "token": token}).to_string();
    socket
        .write_frame(Frame::text(login.into_bytes().into()))
        .await
        .expect("ws auth send");
    let auth = tokio::time::timeout(Duration::from_secs(5), socket.read_frame())
        .await
        .expect("ws auth reply in time")
        .expect("ws auth reply");
    assert_eq!(
        auth.payload.first(),
        Some(&lightning_transport::wire::ws_sbe::AUTH_OK),
        "ws auth failed"
    );
    socket
}

/// A trading-account update (frame type 16): (equity, available,
/// used_margin, order_margin, unrealized_pnl, transferable, status).
pub type AccountUpdate = (i64, i64, i64, i64, i64, i64, u8);

/// Reads frames until a trading-account update satisfies `want`; other
/// frames and non-matching updates are skipped. Panics after `within`,
/// naming the last update seen.
pub async fn ws_account_update(
    socket: &mut WsSocket,
    within: Duration,
    want: impl Fn(&AccountUpdate) -> bool,
) -> AccountUpdate {
    let deadline = tokio::time::Instant::now() + within;
    let mut last = None;
    loop {
        let frame = tokio::time::timeout_at(deadline, socket.read_frame())
            .await
            .unwrap_or_else(|_| {
                panic!("no matching trading-account update in {within:?}; last seen {last:?}")
            })
            .expect("ws read");
        if let Some(update) =
            lightning_transport::wire::ws_sbe::decode_trading_account_update(&frame.payload)
        {
            if want(&update) {
                return update;
            }
            last = Some(update);
        }
    }
}

/// Deterministic LCG for reproducible chaos timing.
pub struct Lcg(pub u64);
impl Lcg {
    pub fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 16
    }
    pub fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.next() % (hi - lo + 1)
    }
}

/// Cross-process limit on the heavy full-topology drills: each spawns a
/// JVM driver, engine, pg-writer and desk and needs real wall-clock
/// timing, so too many at once starve each other into spurious timeouts.
///
/// `LT_DRILL_SLOTS` drills (default 1) may run at once, across every test
/// process of this user, including another agent's run. A slot is an
/// flock on `lightning-drill-slot-<i>.lock` in `$LT_LOCK_DIR` (default
/// the temp dir); the kernel releases it when the process dies, so there
/// is no stale lock. Acquire AFTER the infra-availability skip checks so
/// skipped drills don't wait.
pub struct DrillGuard {
    _slots: Vec<std::fs::File>,
}

/// Drills in one test process share its database, and each boots its own
/// OMS, which numbers orders from the largest id in PG: two at once hand
/// out the same ids. So within a process drills still run one at a time;
/// the slots only let different processes (each with its own database
/// under the parallel runner) overlap.
static IN_PROCESS_BUSY: std::sync::Mutex<bool> = std::sync::Mutex::new(false);
static IN_PROCESS_FREE: std::sync::Condvar = std::sync::Condvar::new();

fn in_process_lock() {
    let mut busy = IN_PROCESS_BUSY.lock().unwrap_or_else(|e| e.into_inner());
    while *busy {
        busy = IN_PROCESS_FREE
            .wait(busy)
            .unwrap_or_else(|e| e.into_inner());
    }
    *busy = true;
}

impl Drop for DrillGuard {
    fn drop(&mut self) {
        *IN_PROCESS_BUSY.lock().unwrap_or_else(|e| e.into_inner()) = false;
        IN_PROCESS_FREE.notify_one();
    }
}

impl DrillGuard {
    fn slot_files() -> Vec<std::fs::File> {
        let dir = std::env::var_os("LT_LOCK_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let n = std::env::var("LT_DRILL_SLOTS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1usize)
            .max(1);
        (0..n)
            .map(|i| {
                std::fs::OpenOptions::new()
                    .create(true)
                    .truncate(false)
                    .write(true)
                    .open(dir.join(format!("lightning-drill-slot-{i}.lock")))
                    .expect("open drill slot lock")
            })
            .collect()
    }

    /// One slot: any free one.
    pub fn acquire() -> Self {
        let deadline = Instant::now() + Duration::from_secs(1800);
        in_process_lock();
        let files = Self::slot_files();
        loop {
            for file in files.iter() {
                if file.try_lock().is_ok() {
                    return Self {
                        _slots: vec![file.try_clone().expect("clone slot file")],
                    };
                }
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for a drill slot"
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Every slot: for the soak and throughput tests that need the machine
    /// to themselves. Slots are taken in order and held, so no deadlock
    /// with `acquire`, which never waits while holding a slot.
    pub fn exclusive() -> Self {
        in_process_lock();
        let files = Self::slot_files();
        for file in files.iter() {
            file.lock().expect("lock drill slot");
        }
        Self { _slots: files }
    }
}

/// Resident set size (KiB) of a process from /proc/<pid>/status, or None
/// if it can't be read (process gone / not Linux).
pub fn rss_kib(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            return rest.trim().trim_end_matches(" kB").trim().parse().ok();
        }
    }
    None
}
