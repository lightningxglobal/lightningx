use super::*;
use super::pair_input::PairInput;
use aeron_wrapper::{ExclusivePublisher, Pub};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::fs::File;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase { Standby, Prepared, Covered, Armed, Active, Held, Closing }

impl Phase {
    fn record_coverage(&mut self, covered: bool) {
        *self = if covered { Self::Covered } else { Self::Prepared };
    }
}

/// What one attempt to read a command from the OMS did.
pub(super) enum Step { Idle, Sequenced, Refused }

/// Answers for commands refused under overload, written straight to the response streams from
/// the sequencer thread. They carry no output sequence, so the matching thread's numbering is
/// untouched, and an answer that Aeron cannot take at once is dropped and counted, never waited for.
pub(super) struct Refusals {
    publishers: Vec<AeronOrderUpdatePublisher>,
    pub(super) count: u64,
    pub(super) dropped: u64,
}

impl Refusals {
    pub(super) fn new(client: &Arc<AeronClient>, symbol: &str) -> Result<Self> {
        let publishers = (0..response_stream_count())
            .map(|desk| AeronOrderUpdatePublisher::new(client.clone(), &order_update_channel(), order_update_stream_for_desk(desk))
                .map(|p| p.for_symbol(symbol)).map_err(|e| anyhow::anyhow!("refusal publisher: {e}")))
            .collect::<Result<Vec<_>>>()?;
        Ok(Self { publishers, count: 0, dropped: 0 })
    }

    fn send(&mut self, body: &wal::OrderBody, ts: u64) {
        let (stream, msg) = body.refusal(ts);
        let idx = response_stream_index(stream, self.publishers.len());
        self.count += 1;
        if !self.publishers[idx].try_publish(&msg) { self.dropped += 1; }
        if self.count == 1 || self.count % 65_536 == 0 {
            tracing::warn!("matcher is overloaded: {} commands refused so far, {} refusals not delivered", self.count, self.dropped);
        }
    }
}

pub(super) struct PairRuntime {
    phase: Phase,
    gate: Arc<crate::catalog::Gate>,
    input: Option<PairInput>,
    wal: Option<wal::InputWal>,
    publication: Option<ExclusivePublisher>,
    writer: Option<File>,
    id: String,
    epoch: u64,
    cut: u64,
    boundaries: Value,
    takeover: bool,
    publisher: Option<wal_publisher::Handle>,
    shadow_error: Option<String>,
    close_error: Option<String>,
    client: Arc<AeronClient>,
    control: PathBuf,
    wal_dir: PathBuf,
    symbol: String,
    slot: usize,
    stream: i32,
    history: u64,
    core: usize,
}

impl PairRuntime {
    pub(super) fn new(client: Arc<AeronClient>, control: PathBuf, wal_dir: PathBuf, symbol: String,
        slot: usize, stream: i32, history: u64, core: usize, gate: Arc<crate::catalog::Gate>) -> Self {
        Self { gate, phase: Phase::Standby, input: None, wal: None, publication: None, writer: None,
            id: String::new(), epoch: 0, cut: 0, boundaries: Value::Null, takeover: false, publisher: None, shadow_error: None, close_error: None,
            client, control, wal_dir, symbol, slot, stream, history, core }
    }

    pub(super) fn owns_writer(&self) -> bool { self.writer.is_some() }
    pub(super) fn accepting(&self) -> bool { self.phase == Phase::Active }
    pub(super) fn has_deferred_liquidation(&self) -> bool {
        self.input.as_ref().is_some_and(PairInput::has_deferred_liquidation)
    }

    pub(super) fn shadow_work(&mut self) {
        if matches!(self.phase, Phase::Prepared | Phase::Covered | Phase::Armed) && self.shadow_error.is_none() {
            if let Err(error) = self.input.as_mut().unwrap().poll_shadow() {
                self.shadow_error = Some(error.to_string());
            }
        }
    }

    pub(super) fn preparing(&self) -> bool {
        matches!(self.phase, Phase::Prepared | Phase::Covered | Phase::Armed)
    }

    pub(super) fn sequence(&mut self, last: u64, local: &mut local_feed::LocalSender,
        failures: &std::sync::atomic::AtomicU64, refusals: &mut Refusals) -> Result<Step> {
        let writer = self.wal.as_mut().context("no active WAL writer")?;
        writer.has_capacity()?;
        let overloaded = local.overloaded() || writer.ring_full();
        // A pending cut is a handoff, not overload: wait for it.
        if !overloaded && !local.ready()? { return Ok(Step::Idle); }
        let next = last.checked_add(1).context("input sequence exhausted")?;
        let input = self.input.as_mut().unwrap();
        if overloaded && !input.can_refuse() { return Ok(Step::Idle); }
        let Some(mut body) = input.poll_active(next, overloaded)? else { return Ok(Step::Idle) };
        if overloaded {
            // The matcher or the WAL is behind: answer now instead of letting the command wait.
            refusals.send(&body, now_ns());
            input.refuse_admission();
            return Ok(Step::Refused);
        }
        if let wal::OrderBody::New(bytes) = &mut body { self.gate.mark_raw(bytes); }
        let frame = body.sequenced(next, now_ns());
        writer.append_frame(next, frame)?;
        local.push(frame)?;
        input.confirm_admission(next);
        if !replica::send(self.publication.as_ref().unwrap(), self.history, &frame) {
            failures.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(Step::Sequenced)
    }

    fn check_shadow(&self) -> Result<()> {
        ensure!(self.shadow_error.is_none(), "shadow input unavailable: {:?}", self.shadow_error);
        Ok(())
    }

    fn start_publisher(&mut self) {
        if self.publisher.is_none() {
            self.publisher = wal_publisher::from_env(self.wal_dir.join(format!("{}.wal", self.stream)),
                &self.symbol, self.history, self.epoch);
        }
    }

    pub(super) fn shutdown(&mut self, seq: u64) -> Result<()> {
        if let Some(publisher) = self.publisher.take() { publisher.shutdown(); }
        if let Some(writer) = self.wal.take() {
            ensure!(writer.finish()? == seq, "shutdown WAL endpoint differs from executed input");
        }
        Ok(())
    }

    pub(super) fn command(&mut self, req: &Value, seq: u64, drained: bool, depth: &mut u64) -> Result<Value> {
        let cmd = req["cmd"].as_str().context("missing command")?;
        let role = ["a", "b"][self.slot];
        if cmd != "status" && cmd != "snapshot" {
            let id = req["id"].as_str().context("missing operation id")?;
            ensure!(!id.is_empty() && id.len() <= 64 && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-'),
                "invalid operation id");
            let epoch = req["epoch"].as_u64().context("missing epoch")?;
            let same = self.id == id && self.epoch == epoch;
            let cut = req["cut"].as_u64();
            match cmd {
                "prepare" => {
                    if self.phase == Phase::Standby {
                        let auth = self.control.join("authority.json");
                        let grant: Value = if auth.try_exists()? { serde_json::from_slice(&std::fs::read(auth)?)? }
                            else { json!({"owner":null,"epoch":0}) };
                        ensure!(grant["epoch"] == epoch && grant["owner"] != role, "stale preparation epoch");
                        let input = PairInput::new(self.client.clone(), &orders_channel(), self.stream)?;
                        // Prepare the mapped term buffers while the current primary still serves.
                        // The peer learns this session only after the new writer holds its grant.
                        let publication = self.client.add_exclusive_publication("aeron:ipc",
                            replica::slot_stream(self.stream, 1 - self.slot))
                            .map_err(|e| anyhow::anyhow!("prepare replication publisher: {e}"))?;
                        self.input = Some(input);
                        self.publication = Some(publication);
                        self.phase = Phase::Prepared;
                        self.id = id.to_owned();
                        self.epoch = epoch;
                        self.boundaries = Value::Null;
                        self.shadow_error = None;
                    } else {
                        ensure!(same && matches!(self.phase, Phase::Prepared | Phase::Covered), "different preparation active");
                    }
                    self.check_shadow()?;
                }
                "hold" => {
                    ensure!(self.epoch == epoch && (self.accepting() || (same && self.phase == Phase::Held)), "stale hold");
                    if self.accepting() {
                        let boundaries = self.input.as_mut().unwrap().hold(self.gate.approved, self.gate.version())?;
                        self.boundaries = boundaries;
                        self.cut = seq;
                        self.phase = Phase::Held;
                        self.id = id.to_owned();
                    }
                }
                "cover" => {
                    ensure!(same && matches!(self.phase, Phase::Prepared | Phase::Covered), "unprepared coverage");
                    self.check_shadow()?;
                    let cut = cut.context("missing cut")?;
                    ensure!(seq <= cut, "standby passed cut");
                    if !self.boundaries.is_null() {
                        ensure!(self.boundaries == req["boundaries"] && self.cut == cut, "changed coverage request");
                    }
                    self.phase.record_coverage(false);
                    let covered = seq == cut && self.gate.covers(
                        req["boundaries"]["approved"].as_u64().context("missing approved catalog")?,
                        req["boundaries"]["catalog"].as_u64().context("missing catalog cut")?,
                    ) && self.input.as_mut().unwrap().cover(&req["boundaries"])?;
                    self.phase.record_coverage(covered);
                    self.boundaries = req["boundaries"].clone();
                    self.cut = cut;
                }
                "cancel" => {
                    ensure!(self.phase == Phase::Standby || (same && matches!(self.phase, Phase::Prepared | Phase::Covered)),
                        "cannot cancel target");
                    self.input.take();
                    self.publication.take();
                    self.shadow_error = None;
                    self.phase = Phase::Standby;
                }
                "resume" => {
                    ensure!(self.epoch == epoch && (self.accepting() || (same && self.phase == Phase::Held)), "cannot resume old primary");
                    if self.phase == Phase::Held {
                        self.input.as_mut().unwrap().resume();
                        self.boundaries = Value::Null;
                        self.phase = Phase::Active;
                    }
                }
                "demote" => {
                    ensure!(same && cut == Some(self.cut) && seq == self.cut && drained &&
                        matches!(self.phase, Phase::Held | Phase::Closing | Phase::Standby), "old primary has not drained at requested cut");
                    if self.phase == Phase::Held {
                        ensure!(self.wal.as_ref().is_none_or(|wal| wal.durable_through() == seq), "WAL has not reached cut");
                        self.input.as_ref().unwrap().validate_hold(&self.boundaries)
                            .map_err(|_| anyhow::anyhow!("input coverage changed before demotion"))?;
                        self.phase = Phase::Closing;
                        if let Err(error) = self.shutdown(seq) {
                            self.close_error = Some(error.to_string());
                        }
                    }
                    if self.phase == Phase::Closing {
                        ensure!(self.close_error.is_none(), "failed to close WAL: {:?}", self.close_error);
                        if let Err(error) = self.input.as_mut().unwrap().start_audit(&self.control, id, &self.symbol,
                            self.history, epoch.checked_add(1).context("authority epoch exhausted")?, seq, true, &self.boundaries) {
                            tracing::error!(%error, id, "could not enqueue old input audit");
                        }
                        control::store(&self.control.join(format!("{role}.{}.demoted.json",self.symbol)),
                            &json!({"id":id,"epoch":epoch,"cut":seq,"depth":*depth,"pid":std::process::id(),"history":self.history}))?;
                        // Do not wait for Redpanda: the new primary resumes from the broker's last record.
                        if let Some(publisher) = self.publisher.take() { publisher.stop(); }
                        self.input.take();
                        self.publication.take();
                        self.writer.take();
                        self.phase = Phase::Standby;
                    }
                }
                "promote" => {
                    let grant: Value = serde_json::from_slice(&std::fs::read(self.control.join("authority.json"))?)?;
                    ensure!(grant["approved"] == self.gate.approved, "catalog differs from grant");
                    ensure!(grant["owner"] == role && grant["epoch"] == epoch && grant["cuts"][&self.symbol] == seq
                        && cut == Some(seq) && self.id == id, "grant differs from prepared operation and cut");
                    if self.phase != Phase::Armed {
                        // Takeover after a crash: there is no old primary to cover the cut with.
                        // The admin tool has verified the old writer is gone and the WAL was backfilled.
                        let takeover = req["takeover"] == true && self.phase == Phase::Prepared;
                        ensure!(self.epoch.checked_add(1) == Some(epoch) &&
                            (self.phase == Phase::Covered || takeover || (epoch == 1 && seq == 0 && self.phase == Phase::Prepared)), "unverified promotion");
                        self.takeover = takeover;
                        self.check_shadow()?;
                        let next_depth = req["depth"].as_u64().context("missing depth sequence")?;
                        let writer = control::lock(&self.control.join(format!("{}.writer.lock", self.symbol)))?;
                        let wal = wal::InputWal::resume(&self.wal_dir.join(format!("{}.wal", self.stream)),
                            &self.symbol, self.history, seq, wal::queue_capacity(), self.core)?;
                        let target = 1 - self.slot;
                        let publisher = self.publication.as_ref().context("missing prepared replication publisher")?;
                        control::store(&replica::session_path(&self.wal_dir, self.stream, target),
                            &json!([self.history, epoch, publisher.session_id()]))?;
                        self.writer = Some(writer);
                        self.wal = Some(wal);
                        self.epoch = epoch;
                        self.cut = seq;
                        self.phase = Phase::Armed;
                        *depth = next_depth;
                    } else { ensure!(same, "stale armed promotion"); }
                }
                "release" => {
                    ensure!(same && matches!(self.phase, Phase::Armed | Phase::Active) && cut == Some(self.cut), "stale activation");
                    if self.phase == Phase::Armed {
                        self.gate.check_promotion()?;
                        self.check_shadow()?;
                        if epoch > 1 && !self.takeover {
                            let input = self.input.as_mut().unwrap();
                            ensure!(input.cover(&self.boundaries)?, "input does not cover cut");
                            if let Err(error) = input.start_audit(&self.control, id, &self.symbol, self.history,
                                epoch, self.cut, false, &self.boundaries) {
                                tracing::error!(%error, id, "could not enqueue new input audit");
                            }
                        }
                        self.phase = Phase::Active;
                        self.start_publisher();
                    }
                }
                _ => anyhow::bail!("unknown worker command"),
            }
        }
        let ready = if cmd == "prepare" && !req["images"].is_null() {
            self.input.as_ref().unwrap().ready(&req["images"])?
        } else { true };
        let images = if cmd == "status" && self.accepting() {
            self.input.as_ref().unwrap().images()?
        } else { Value::Null };
        Ok(json!({"seq":seq,"primary":self.owns_writer(),"accepting":self.accepting(),"epoch":self.epoch,
            "resumable":self.phase==Phase::Held && self.wal.is_some() && self.writer.is_some(),
            "history":self.history,"durable":self.wal.as_ref().map_or(self.cut,wal::InputWal::durable_through),
            "ready":ready,"input_error":self.shadow_error,"covered":self.phase==Phase::Covered && self.shadow_error.is_none(),"boundaries":self.boundaries,"images":images,
            "orders_stream":self.stream,"id":self.id,
            "approved":self.gate.approved,"catalog":self.gate.version(),
            "publisher":self.publisher.as_ref().map(wal_publisher::Handle::report)}))
    }
}

#[cfg(test)]
mod tests {
    use super::Phase;

    #[test]
    #[ignore = "requires an isolated Aeron IPC driver"]
    fn prepared_replication_publication_stays_silent_until_grant_and_drops_on_cancel() {
        use super::*;
        let client = Arc::new(AeronClient::new(&aeron_dir()).unwrap());
        let dir = PathBuf::from(std::env::var_os("AERON_DIR").unwrap());
        let mut owner = PairRuntime::new(client, dir.clone(), dir.clone(), "BTC_USDT".into(), 0, 709019, 4, 0, Arc::default());
        let mut depth = 0;
        let prepare = json!({"cmd":"prepare","id":"candidate","epoch":0});
        owner.command(&prepare, 0, true, &mut depth).unwrap();
        let prepared = owner.publication.as_ref().expect("prepare must create the publication").session_id();
        owner.command(&prepare, 0, true, &mut depth).unwrap();
        assert_eq!(owner.publication.as_ref().unwrap().session_id(), prepared);
        assert!(!owner.owns_writer() && !owner.accepting());
        assert!(!replica::session_path(&dir, 709019, 1).exists());
        owner.command(&json!({"cmd":"cancel","id":"candidate","epoch":0}), 0, true, &mut depth).unwrap();
        assert!(owner.publication.is_none());
    }

    #[test]
    fn changed_publications_revoke_an_earlier_coverage_acknowledgement() {
        let mut phase = Phase::Prepared;
        phase.record_coverage(true);
        assert_eq!(phase, Phase::Covered);
        phase.record_coverage(false);
        assert_eq!(phase, Phase::Prepared);
    }
}
