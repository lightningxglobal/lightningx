#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_observed_before_intake_check_cuts_before_finishing() {
        let (sender, local) = LocalSender::new(16);
        let (requests, rx) = mpsc::channel::<Request>();
        let worker = thread::spawn(move || -> Result<()> {
            let _sender = sender;
            let request = rx.recv()?;
            ensure!(matches!(request.action, Action::Stop), "finish arrived before stop");
            request.reply.send(Ok(Value::Null)).unwrap();
            let request = rx.recv()?;
            ensure!(matches!(request.action, Action::Finish) && request.delivered, "wrong finish");
            request.reply.send(Ok(Value::Null)).unwrap();
            Ok(())
        });
        let mut pair = PairThread { requests, local, worker: Some(worker), failed: Arc::new(AtomicU64::new(0)),
            owner: false, accepting: false, stopping: false, shutdown_cut: None };
        // Signal arrived after this iteration's first stop check. Draining the
        // outputs on a later pass must still begin with a sequencer stop.
        assert!(!pair.finish_if_drained(12, false).unwrap());
        assert!(pair.finish_if_drained(12, true).unwrap());
    }

    #[test]
    fn shutdown_waits_for_a_retained_liquidation_before_taking_the_cut() {
        let (sender, local) = LocalSender::new(16);
        let (requests, rx) = mpsc::channel::<Request>();
        let worker = thread::spawn(move || -> Result<()> {
            let _sender = sender;
            let request = rx.recv()?;
            ensure!(matches!(request.action, Action::Stop), "expected the intake stop");
            request.reply.send(Ok(json!(DRAINING_LIQUIDATION))).unwrap();
            let request = rx.recv()?;
            ensure!(matches!(request.action, Action::Stop) && request.applied == 13, "must drain the IOC before requesting a cut");
            request.reply.send(Ok(Value::Null)).unwrap();
            let request = rx.recv()?;
            ensure!(matches!(request.action, Action::Finish) && request.applied == 13);
            request.reply.send(Ok(Value::Null)).unwrap();
            Ok(())
        });
        let mut pair = PairThread { requests, local, worker: Some(worker), failed: Arc::new(AtomicU64::new(0)),
            owner: true, accepting: true, stopping: false, shutdown_cut: None };
        assert!(!pair.finish_if_drained(12, true).unwrap());
        assert!(pair.finish_if_drained(13, true).unwrap());
    }

    #[test]
    fn old_writer_requires_the_current_marker_applied_cut_and_successful_outputs() {
        assert!(!drained_at_cut(11, Some((2, 12)), Some((1, 12)), true));
        assert!(!drained_at_cut(12, Some((2, 12)), Some((1, 12)), true));
        assert!(!drained_at_cut(12, Some((2, 12)), Some((2, 12)), false));
        assert!(!drained_at_cut(11, Some((2, 12)), Some((2, 12)), true));
        assert!(drained_at_cut(12, Some((2, 12)), Some((2, 12)), true));
        assert!(drained_at_cut(3, None, None, true));
    }
}

use super::*;
use super::local_feed::{LocalReceiver, LocalSender};
use super::pair_control::{PairRuntime, Refusals, Step};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::sync::{atomic::{AtomicU64, Ordering}, mpsc};
use std::thread::{self, JoinHandle};

type Fence = (u64, u64); // local generation and assigned input sequence

const DRAINING_LIQUIDATION: &str = "draining_liquidation";

fn drained_at_cut(applied: u64, expected: Option<Fence>, observed: Option<Fence>, delivered: bool) -> bool {
    delivered && expected.is_none_or(|cut| observed == Some(cut) && applied == cut.1)
}

enum Action { Admin(Value), Stop, Finish }

struct Request {
    action: Action,
    applied: u64,
    observed: Option<Fence>,
    delivered: bool,
    depth: u64,
    reply: mpsc::SyncSender<Result<Value>>,
}

pub(super) struct PairThread {
    requests: mpsc::Sender<Request>,
    local: LocalReceiver,
    worker: Option<JoinHandle<Result<()>>>,
    failed: Arc<AtomicU64>,
    owner: bool,
    accepting: bool,
    stopping: bool,
    shutdown_cut: Option<Fence>,
}

impl PairThread {
    /// Spawn before the symbol thread pins itself. A standby keeps its inherited
    /// housekeeping CPU mask and acquires the sequencer CPU only on activation.
    pub(super) fn spawn(control: PathBuf, wal_dir: PathBuf, symbol: String, slot: usize,
        stream: i32, history: u64, core: usize, gate: Arc<crate::catalog::Gate>) -> Result<Self> {
        let (tx, local) = LocalSender::new(super::wal::local_queue_capacity());
        let (requests, control_rx) = mpsc::channel();
        let failed = Arc::new(AtomicU64::new(0));
        let errors = failed.clone();
        let symbol_for_refusals = symbol.clone();
        let worker = thread::Builder::new().name(format!("seq-{symbol}")).spawn(move || {
            let client = Arc::new(AeronClient::new(&aeron_dir()).map_err(|e| anyhow::anyhow!("sequencer Aeron client: {e}"))?);
            let owner = PairRuntime::new(client.clone(), control, wal_dir, symbol, slot, stream, history, core, gate);
            let refusals = Refusals::new(&client, &symbol_for_refusals)?;
            Sequencer { owner, local: tx, assigned: 0, fence: None, stopping: false, stop_after_liquidation: false,
                affinity: SequencerAffinity::new(core)?, refusals }.run(client, control_rx, errors)
        })?;
        Ok(Self { requests, local, worker: Some(worker), failed, owner: false,
            accepting: false, stopping: false, shutdown_cut: None })
    }

    pub(super) fn owns_writer(&self) -> bool { self.owner }
    pub(super) fn accepting(&self) -> bool { self.accepting && !self.stopping }
    pub(super) fn failures(&self) -> u64 { self.failed.load(Ordering::Relaxed) }

    pub(super) fn check_worker(&mut self) -> Result<()> {
        if self.worker.as_ref().is_some_and(|w| w.is_finished()) {
            self.join()?;
            anyhow::bail!("sequencer stopped unexpectedly");
        }
        Ok(())
    }

    fn join(&mut self) -> Result<()> {
        self.worker.take().context("sequencer already joined")?.join()
            .map_err(|_| anyhow::anyhow!("sequencer panicked"))?
    }

    pub(super) fn poll(&mut self, applied: u64) -> Result<Option<(u64, u64, InboundMsg)>> {
        self.local.poll(applied)
    }

    fn call(&self, action: Action, applied: u64, delivered: bool, depth: u64) -> Result<Value> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.requests.send(Request { action, applied, observed: self.local.last_cut(), delivered, depth, reply })
            .map_err(|_| anyhow::anyhow!("sequencer disconnected"))?;
        rx.recv().context("sequencer exited during control request")?
    }

    pub(super) fn command(&mut self, req: &Value, applied: u64, delivered: bool, depth: &mut u64) -> Result<Value> {
        let state = self.call(Action::Admin(req.clone()), applied, delivered, *depth)?;
        self.owner = state["primary"].as_bool().context("missing owner")?;
        self.accepting = state["accepting"].as_bool().context("missing admission state")?;
        *depth = state["depth"].as_u64().context("missing depth sequence")?;
        Ok(state)
    }

    pub(super) fn stop_intake(&mut self, applied: u64) -> Result<()> {
        if !self.stopping {
            let result = self.call(Action::Stop, applied, false, 0)?;
            if result.as_str() == Some(DRAINING_LIQUIDATION) {
                return Ok(());
            }
            self.shutdown_cut = serde_json::from_value(result)?;
            self.stopping = true;
        }
        Ok(())
    }

    pub(super) fn finish_if_drained(&mut self, applied: u64, delivered: bool) -> Result<bool> {
        // A shutdown signal may arrive after the match loop last checked intake.
        // Obtain the sequencer's cut before deciding whether it can finish.
        self.stop_intake(applied)?;
        if !self.stopping || !drained_at_cut(applied, self.shutdown_cut, self.local.last_cut(), delivered) {
            return Ok(false);
        }
        self.call(Action::Finish, applied, delivered, 0)?;
        self.join()?;
        Ok(true)
    }
}

struct Sequencer {
    owner: PairRuntime,
    local: LocalSender,
    assigned: u64,
    fence: Option<Fence>,
    stopping: bool,
    stop_after_liquidation: bool,
    affinity: SequencerAffinity,
    refusals: Refusals,
}

impl Sequencer {
    fn mark_cut(&mut self) -> Result<()> {
        let generation = self.local.request_cut(self.assigned)?;
        self.fence = Some((generation, self.assigned));
        Ok(())
    }

    fn run(mut self, client: Arc<AeronClient>, requests: mpsc::Receiver<Request>, failed: Arc<AtomicU64>) -> Result<()> {
        loop {
            client.do_work();
            self.local.flush_cut()?;
            let busy = !self.stopping && (self.owner.accepting() || self.owner.preparing());
            let request = if busy || self.fence.is_some() {
                match requests.try_recv() {
                    Ok(request) => Some(request),
                    Err(mpsc::TryRecvError::Empty) => None,
                    Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
                }
            } else {
                match requests.recv_timeout(Duration::from_millis(10)) {
                    Ok(request) => Some(request),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                }
            };
            if let Some(request) = request {
                let finishing = matches!(&request.action, Action::Finish);
                let result = self.handle(&request);
                let finished = finishing && result.is_ok();
                let _ = request.reply.send(result);
                if finished { return Ok(()); }
            }
            if self.stopping { continue; }
            if self.owner.accepting() {
                let budget = if self.stop_after_liquidation {
                    usize::from(self.owner.has_deferred_liquidation())
                } else { 256 };
                for _ in 0..budget {
                    match self.owner.sequence(self.assigned, &mut self.local, &failed, &mut self.refusals)? {
                        Step::Idle => break,
                        Step::Sequenced => self.assigned += 1,
                        Step::Refused => {}
                    }
                }
            } else if self.owner.preparing() {
                self.owner.shadow_work();
            }
        }
    }

    fn handle(&mut self, request: &Request) -> Result<Value> {
        let applied = request.applied;
        let drained = drained_at_cut(applied, self.fence, request.observed, request.delivered)
            && (!self.owner.owns_writer() || applied == self.assigned);
        match &request.action {
            Action::Stop => {
                if self.owner.accepting() && self.owner.has_deferred_liquidation() {
                    // The caller must keep draining LOCAL while this input waits.
                    self.stop_after_liquidation = true;
                    return Ok(json!(DRAINING_LIQUIDATION));
                }
                if !self.stopping && self.owner.owns_writer() { self.mark_cut()?; }
                self.stopping = true;
                Ok(json!(self.fence))
            }
            Action::Finish => {
                ensure!(self.stopping && drained, "sequencer has outstanding local input or outputs");
                self.owner.shutdown(applied)?;
                Ok(Value::Null)
            }
            Action::Admin(body) => {
                ensure!(!self.stopping && !self.stop_after_liquidation, "sequencer is stopping");
                let command = body["cmd"].as_str().context("missing matcher command")?;
                let was_accepting = self.owner.accepting();
                let position = if self.owner.owns_writer() { self.assigned } else { applied };
                let mut depth = request.depth;
                if command == "release" && self.owner.owns_writer() && !was_accepting {
                    self.affinity.activate()?;
                }
                let mut state = self.owner.command(body, position, drained, &mut depth)?;
                match command {
                    "hold" if was_accepting => self.mark_cut()?,
                    "resume" if self.owner.accepting() => { self.local.cancel_cut(); self.fence = None; }
                    "promote" => { self.assigned = applied; self.fence = None; }
                    "demote" => { self.fence = None; self.affinity.restore()?; }
                    _ => {}
                }
                state["seq"] = applied.into();
                state["assigned"] = self.assigned.into();
                state["cut"] = self.fence.map(|(_, sequence)| sequence).into();
                state["drained"] = (drained_at_cut(applied, self.fence, request.observed, request.delivered)
                    && (!self.owner.owns_writer() || applied == self.assigned)).into();
                state["depth"] = depth.into();
                Ok(state)
            }
        }
    }
}

struct SequencerAffinity {
    core: Option<usize>,
    #[cfg(target_os = "linux")]
    original: libc::cpu_set_t,
}

impl SequencerAffinity {
    fn new(index: usize) -> Result<Self> {
        let core = crate::env_core_at("ENGINE_SEQUENCE_CORES", index);
        #[cfg(target_os = "linux")]
        unsafe {
            let mut original = std::mem::zeroed();
            if libc::sched_getaffinity(0, std::mem::size_of_val(&original), &mut original) != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            ensure!(core.is_none_or(|cpu| cpu < libc::CPU_SETSIZE as usize), "invalid sequencer CPU");
            Ok(Self { core, original })
        }
        #[cfg(not(target_os = "linux"))]
        { ensure!(core.is_none(), "sequencer pinning requires Linux"); Ok(Self { core }) }
    }

    fn activate(&self) -> Result<()> {
        #[cfg(target_os = "linux")]
        if let Some(cpu) = self.core {
            unsafe {
                let mut mask = std::mem::zeroed();
                libc::CPU_SET(cpu, &mut mask);
                Self::apply(&mask)?;
            }
        }
        Ok(())
    }

    fn restore(&self) -> Result<()> {
        #[cfg(target_os = "linux")]
        if self.core.is_some() { Self::apply(&self.original)?; }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn apply(mask: &libc::cpu_set_t) -> Result<()> {
        if unsafe { libc::sched_setaffinity(0, std::mem::size_of_val(mask), mask) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }
}
