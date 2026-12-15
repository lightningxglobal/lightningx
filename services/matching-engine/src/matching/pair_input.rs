use super::wal::OrderBody;
use aeron_wrapper::AeronClient;
use anyhow::{Context, Result, anyhow, ensure};
use lightning_transport::aeron::aeron_transport::{AeronOrderSubscriber, OrderImages, PositionedOrder};
use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::Arc;

type Sources = BTreeMap<i32, (i64, i64)>;
type Cuts = BTreeMap<i64, i64>;
/// OMS commands a preparing standby may buffer, from `MATCHER_SHADOW_QUEUE`.
fn shadow_capacity() -> usize {
    static CAPACITY: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CAPACITY.get_or_init(|| super::wal::setting("MATCHER_SHADOW_QUEUE", 262_144))
}

fn image_rows(value: &Value) -> Result<&Vec<Value>> {
    value["images"].as_array().context("invalid handoff image inventory")
}

fn matches_sources(sources: &Sources, expected: &Value, check_join: bool) -> Result<bool> {
    let rows = image_rows(expected)?;
    if rows.len() != sources.len() { return Ok(false); }
    let mut sessions = std::collections::BTreeSet::new();
    for row in rows {
        let session = i32::try_from(row["session"].as_i64().context("missing session")?)?;
        ensure!(sessions.insert(session), "duplicate handoff session");
        let Some(&(publication, join)) = sources.get(&session) else { return Ok(false); };
        if Some(publication) != row["publication"].as_i64() { return Ok(false); }
        if check_join && join > row["end"].as_i64().context("missing cut position")? { return Ok(false); }
    }
    Ok(true)
}

fn coverage(sources: &Sources, boundaries: &Value) -> Result<bool> {
    matches_sources(sources, boundaries, true)
}

struct Command {
    publication: i64,
    frame: PositionedOrder<OrderBody>,
}

impl Command {
    fn candidate(&self) -> Value {
        use std::fmt::Write;
        // Both SBE command bodies begin with the business ID followed by participant_id.
        let (kind, bytes): (&str, &[u8]) = match &self.frame.body {
            OrderBody::New(body) => ("new", body),
            OrderBody::Cancel(body) => ("cancel", body),
        };
        let canonical = self.frame.body.sequenced(0,0);
        let mut raw_sbe = String::with_capacity((canonical.body().len()-16)*2);
        for byte in &canonical.body()[16..] { write!(raw_sbe, "{byte:02x}").unwrap(); }
        json!({"raw_sbe":raw_sbe,"publication": self.publication, "session": self.frame.session_id,
            "end": self.frame.end_position, "kind": kind,
            "order_id": u64::from_le_bytes(bytes[0..8].try_into().unwrap()),
            "participant_id": u64::from_le_bytes(bytes[8..16].try_into().unwrap())})
    }
}

pub(super) struct PairInput {
    raw: AeronOrderSubscriber<PositionedOrder<OrderBody>>,
    // The invoker is driven on the symbol thread. This is the image inventory at the
    // poll which filled the raw ring, retained until that ring has been drained.
    batch_images: OrderImages,
    buffered: VecDeque<Command>,
    deferred_liquidation: Option<Command>,
    last: Cuts,
    skip: Cuts,
    held: Option<(u64, Value)>,
    old_audit_started: bool,
    outstanding: Option<(i64, i32, i64, u64)>,
    prepared_revision: Cell<Option<u64>>,
    covered_revision: Option<u64>,
    audit: Option<pair_input_audit::Admissions>,
}

impl PairInput {
    pub(super) fn new(client: Arc<AeronClient>, channel: &str, stream: i32) -> Result<Self> {
        let raw = AeronOrderSubscriber::for_frames(client, channel, stream).map_err(|e| anyhow!(e))?;
        Ok(Self { raw, batch_images: OrderImages::default(), buffered: VecDeque::new(), deferred_liquidation: None, last: Cuts::new(),
            skip: Cuts::new(), held: None, old_audit_started: false, outstanding: None, prepared_revision: Cell::new(None), covered_revision: None, audit: None })
    }

    fn inventory(&self) -> Result<OrderImages> {
        let images = self.raw.current_images();
        ensure!(!images.invalid && self.raw.dropped_messages() == 0, "ambiguous or dropped OMS input");
        Ok(images)
    }

    pub(super) fn images(&self) -> Result<Value> {
        let inventory = self.inventory()?;
        Ok(json!({"images": inventory.live.iter().map(|(&session, &(publication, join))|
            json!({"session":session, "publication":publication, "end":join})).collect::<Vec<_>>()}))
    }

    pub(super) fn ready(&self, old: &Value) -> Result<bool> {
        let images = self.inventory()?;
        if self.prepared_revision.get().is_some_and(|r| r != images.revision) { return Ok(false); }
        let ready = matches_sources(&images.live, old, false)?;
        if ready { self.prepared_revision.set(Some(images.revision)); }
        Ok(ready)
    }

    fn tagged(&self, frame: PositionedOrder<OrderBody>) -> Result<Command> {
        ensure!(frame.end_position >= 0, "invalid OMS frame end");
        let publication = self.batch_images.live.get(&frame.session_id)
            .context("OMS image did not match frame session")?.0;
        Ok(Command { publication, frame })
    }

    fn read(&mut self) -> Result<Option<Command>> {
        if let Some(frame) = self.raw.pop_prefetched() { return self.tagged(frame).map(Some); }
        if self.batch_images.revision != self.raw.image_revision() {
            self.batch_images = self.inventory()?;
            self.last.retain(|id, _| self.batch_images.live.values().any(|(live, _)| live == id));
            self.skip.retain(|id, _| self.batch_images.live.values().any(|(live, _)| live == id));
        }
        let Some(frame) = self.raw.poll_frame() else { return Ok(None); };
        ensure!(self.raw.dropped_messages() == 0, "OMS input dropped during prefetch");
        self.tagged(frame).map(Some)
    }

    pub(super) fn poll_shadow(&mut self) -> Result<()> {
        ensure!(self.buffered.len() < shadow_capacity(), "shadow OMS buffer full");
        if let Some(cmd) = self.read()? { self.buffered.push_back(cmd); }
        Ok(())
    }

    pub(super) fn hold(&mut self, approved: u64, catalog: u64) -> Result<Value> {
        ensure!(self.outstanding.is_none(), "pending WAL admission");
        if let Some((_, held)) = &self.held {
            self.validate_hold(held)?;
            return Ok(held.clone());
        }
        while let Some(frame) = self.raw.peek_prefetched() {
            ensure!(frame.end_position >= 0, "invalid prefetched OMS position");
            let publication = self.batch_images.live.get(&frame.session_id)
                .context("unidentified prefetched OMS session")?.0;
            let frame = self.raw.pop_prefetched().expect("single consumer retained head");
            self.buffered.push_back(Command { publication, frame });
        }
        self.buffered.retain(|c| !self.skip.get(&c.publication).is_some_and(|p| c.frame.end_position <= *p));
        let inventory = self.inventory()?;
        let mut horizons = Cuts::new();
        for command in self.deferred_liquidation.iter().chain(&self.buffered) {
            ensure!(inventory.live.get(&command.frame.session_id).map(|s| s.0) == Some(command.publication),
                "prefetched OMS command belongs to a departed publication");
            horizons.insert(command.publication, command.frame.end_position);
        }
        let mut rows = Vec::new();
        for (session, (publication, join)) in inventory.live {
            let end = self.last.get(&publication).copied().unwrap_or(join);
            let horizon = horizons.get(&publication).copied().unwrap_or(end);
            ensure!(horizon >= end, "inconsistent prefetch horizon");
            rows.push(json!({"publication":publication,"session":session,"end":end,"horizon":horizon}));
        }
        let result = json!({"images":rows,"approved":approved,"catalog":catalog});
        self.held = Some((inventory.revision, result.clone()));
        Ok(result)
    }

    pub(super) fn cover(&mut self, boundaries: &Value) -> Result<bool> {
        let inventory = self.inventory()?;
        if self.prepared_revision.get().is_some_and(|v| v != inventory.revision)
            || self.covered_revision.is_some_and(|v| v != inventory.revision)
            || !coverage(&inventory.live, boundaries)? { return Ok(false); }
        if self.buffered.iter().any(|c| inventory.live.get(&c.frame.session_id).map(|s| s.0) != Some(c.publication)) {
            return Ok(false);
        }
        for row in image_rows(boundaries)? {
            let p = row["publication"].as_i64().context("missing publication")?;
            let end = row["end"].as_i64().context("missing source boundary")?;
            self.skip.insert(p, end);
            self.last.entry(p).or_insert(end);
        }
        self.covered_revision = Some(inventory.revision);
        Ok(true)
    }

    pub(super) fn validate_hold(&self, boundaries: &Value) -> Result<()> {
        let (revision, held) = self.held.as_ref().context("old primary is not held")?;
        ensure!(held == boundaries && *revision == self.inventory()?.revision, "old OMS membership changed at cut");
        Ok(())
    }

    pub(super) fn resume(&mut self) { self.held = None; }

    pub(super) fn has_deferred_liquidation(&self) -> bool { self.deferred_liquidation.is_some() }

    pub(super) fn poll_active(&mut self, next_seq: u64, overloaded: bool) -> Result<Option<OrderBody>> {
        ensure!(self.held.is_none() && self.outstanding.is_none(), "input is held or still pending");
        if overloaded && self.has_deferred_liquidation() {
            return Ok(None);
        }
        loop {
            let command = match self.deferred_liquidation.take().or_else(|| self.buffered.pop_front()) {
                Some(c) => c,
                None => match self.read()? { Some(c) => c, None => return Ok(None) },
            };
            let end = command.frame.end_position;
            if let Some(&cut) = self.skip.get(&command.publication) {
                if end <= cut { continue; }
                self.skip.remove(&command.publication);
            }
            if overloaded && command.frame.body.is_liquidation_ioc() {
                self.deferred_liquidation = Some(command);
                return Ok(None);
            }
            self.outstanding = Some((command.publication, command.frame.session_id, end, next_seq));
            return Ok(Some(command.frame.body));
        }
    }

    /// Whether a polled command may be refused now. During a handoff audit every admission is
    /// recorded by sequence, so nothing is refused then.
    pub(super) fn can_refuse(&self) -> bool { self.audit.is_none() }

    /// The polled command is answered with a refusal and never sequenced; its position still
    /// counts as consumed from that publication.
    pub(super) fn refuse_admission(&mut self) {
        let (publication, _, end, _) = self.outstanding.take().expect("no pending OMS admission");
        self.last.insert(publication, end);
    }

    pub(super) fn confirm_admission(&mut self, seq: u64) {
        let (publication, session, end, expected) = self.outstanding.take().expect("no pending OMS admission");
        assert_eq!(seq, expected);
        self.last.insert(publication, end);
        if let Some(audit) = &mut self.audit {
            if audit.admit(publication, session, end, seq) { self.audit = None; }
        }
    }

    pub(super) fn start_audit(&mut self, root: &Path, operation: &str, symbol: &str, history: u64,
        epoch: u64, cut: u64, old: bool, boundaries: &Value) -> Result<()> {
        let target = pair_input_audit::Target::new(root, operation, symbol, history, epoch, cut)?;
        if old {
            self.validate_hold(boundaries)?;
            if self.old_audit_started { return Ok(()); }
            self.old_audit_started = true;
            if let Some(command) = self.deferred_liquidation.take() {
                self.buffered.push_front(command);
            }
            target.old(std::mem::take(&mut self.buffered))
        } else {
            self.audit = target.new_admissions(image_rows(boundaries)?)?;
            Ok(())
        }
    }
}

#[path = "pair_input_audit.rs"]
mod pair_input_audit;
pub(crate) use pair_input_audit::finish_audits;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_positions_are_filtered_per_publication() {
        let old = json!({"images": [
            {"session": 7, "publication": 51, "end": 128, "horizon": 192},
            {"session": 9, "publication": 55, "end": 64, "horizon": 64}
        ]});
        let sources = [(7, (51, 64)), (9, (55, 64))].into_iter().collect();
        assert!(coverage(&sources, &old).unwrap());
        let late = [(7, (51, 192)), (9, (55, 64))].into_iter().collect();
        assert!(!coverage(&late, &old).unwrap());
        let reused = [(7, (99, 64)), (9, (55, 64))].into_iter().collect();
        assert!(!coverage(&reused, &old).unwrap());
        assert!(!coverage(&BTreeMap::new(), &old).unwrap());
    }
}

#[cfg(test)]
mod driver_tests {
    use super::*;
    use lightning_transport::aeron::aeron_transport::DeskOrderPublisher;
    use lightning_transport::wire::sbe::{CancelOrderRequest, NewOrderRequest};
    use std::time::{Duration, Instant};

    #[test]
    #[ignore = "requires an isolated Aeron IPC driver"]
    fn overloaded_forced_ioc_keeps_its_place_across_handoff() {
        let dir = std::env::var("AERON_DIR").unwrap();
        let client = Arc::new(AeronClient::new(&dir).unwrap());
        let stream = 707018;
        let mut old = PairInput::new(client.clone(), "aeron:ipc", stream).unwrap();
        let mut new = PairInput::new(client.clone(), "aeron:ipc", stream).unwrap();
        let mut oms = DeskOrderPublisher::new(client.clone(), "aeron:ipc", stream).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while old.inventory().unwrap().live.len() != 1 || !new.ready(&old.images().unwrap()).unwrap() {
            assert!(Instant::now() < deadline);
            client.do_work();
        }
        for id in 1..=2 {
            let mut order = NewOrderRequest {
                client_order_id: id, participant_id: 7, price_ticks: 100, quantity_lots: 1,
                side: 1, time_in_force: 1, response_stream_id: 200,
                reduce_only: 1, _pad: [0; 9],
                symbol: *b"BTC_USDT\0\0\0\0\0\0\0\0",
            };
            if id == 1 { order = order.with_forced_liquidation(); }
            while oms.publish_new_order(&order).is_err() {
                assert!(Instant::now() < deadline);
                client.do_work();
            }
        }
        while new.buffered.len() < 2 {
            assert!(Instant::now() < deadline);
            client.do_work();
            new.poll_shadow().unwrap();
        }
        let pressured = |input: &mut PairInput, seq| input.poll_active(seq, true);
        assert!(pressured(&mut old, 1).unwrap().is_none(), "overload released the forced IOC for refusal");
        assert!(old.has_deferred_liquidation() && old.outstanding.is_none());
        assert!(pressured(&mut old, 1).unwrap().is_none(), "later order overtook the forced IOC");
        let first_cut = old.hold(1, 2).unwrap();
        old.resume();
        assert!(old.has_deferred_liquidation(), "canceling the cut lost the retained IOC");
        assert!(pressured(&mut old, 1).unwrap().is_none());
        let boundaries = old.hold(1, 2).unwrap();
        assert_eq!(boundaries, first_cut);
        let mark = &boundaries["images"][0];
        assert!(mark["end"].as_i64().unwrap() < mark["horizon"].as_i64().unwrap());
        assert!(new.cover(&boundaries).unwrap());
        let read_order_id = |body: OrderBody| {
            let OrderBody::New(bytes) = body else { panic!("expected new order"); };
            u64::from_le_bytes(bytes[..8].try_into().unwrap())
        };
        let forced = new.poll_active(1, false).unwrap().unwrap();
        assert_eq!(read_order_id(forced), 1);
        new.confirm_admission(1);
        let customer_ioc = pressured(&mut new, 2).unwrap().unwrap();
        assert_eq!(read_order_id(customer_ioc), 2);
        new.refuse_admission();
        assert!(new.poll_active(2, false).unwrap().is_none());
    }

    #[test]
    #[ignore = "requires an isolated Aeron IPC driver and separate OMS publications"]
    fn transfer_and_cancel_preserve_prefetched_cancels_and_audit_actual_admissions() {
        let dir = std::env::var("AERON_DIR").unwrap();
        let client = Arc::new(AeronClient::new(&dir).unwrap());
        let stream = 707016;
        let mut old = PairInput::new(client.clone(), "aeron:ipc", stream).unwrap();
        let mut new = PairInput::new(client.clone(), "aeron:ipc", stream).unwrap();
        let mut oms = [0,1].map(|_| DeskOrderPublisher::new(client.clone(), "aeron:ipc", stream).unwrap());
        let deadline = Instant::now() + Duration::from_secs(3);
        while old.inventory().unwrap().live.len()!=2 || !new.ready(&old.images().unwrap()).unwrap() {
            assert!(Instant::now() < deadline);
            client.do_work();
        }
        for id in 1..=12 {
            let desk = (id % 2) as usize;
            let cancel = CancelOrderRequest { order_id:id, participant_id:desk as u64,
                response_stream_id:200+desk as i32, _pad:[0;4] };
            while oms[desk].publish_cancel(&cancel).is_err() {
                assert!(Instant::now()<deadline); client.do_work();
            }
        }
        let id_of = |body:OrderBody| {
            let OrderBody::Cancel(bytes)=body else { panic!("unexpected new order") };
            u64::from_le_bytes(bytes[..8].try_into().unwrap())
        };
        let mut ids=vec![];
        for seq in [1,2] {
            let body=loop {
                if let Some(body)=old.poll_active(seq, false).unwrap(){break body;}
                assert!(Instant::now()<deadline);client.do_work();
            };
            old.confirm_admission(seq);
            ids.push(id_of(body));
            old.hold(1, 2).unwrap();
            if seq == 1 { old.resume(); }
        }
        let boundaries=old.hold(1, 2).unwrap();
        assert!(old.validate_hold(&boundaries).is_ok());
        assert!(!old.buffered.is_empty(), "test must freeze a nonempty prefetch tail");
        for _ in 0..12 { new.poll_shadow().unwrap(); }
        assert!(new.cover(&boundaries).unwrap());
        let audit_dir = std::path::Path::new(&dir).parent().unwrap();
        let n_old = old.buffered.len();
        old.start_audit(audit_dir,"C-1","BTC_USDT",2,3,2,true,&boundaries).unwrap();
        new.start_audit(audit_dir,"C-1","BTC_USDT",2,3,2,false,&boundaries).unwrap();
        drop(old);
        for seq in 3..=12 {
            let body=loop {
                if let Some(body)=new.poll_active(seq, false).unwrap(){break body;}
                assert!(Instant::now()<deadline);client.do_work();
            };
            new.confirm_admission(seq);
            ids.push(id_of(body));
        }
        drop(new);
        finish_audits().unwrap();
        ids.sort_unstable();
        assert_eq!(ids, (1..=12).collect::<Vec<_>>());
        let evidence=audit_dir.join("handoff-audit").join("C-1").join("BTC_USDT");
        let read=|name:&str| std::fs::read(evidence.join(name)).ok()
            .and_then(|v|serde_json::from_slice::<Value>(&v).ok());
        loop {
            if let (Some(a),Some(b))=(read("old.json"),read("new.json")) {
                let candidates=a["candidates"].as_array().unwrap();
                let receipts=b["receipts"].as_array().unwrap();
                if receipts.len()>=n_old {
                    assert_eq!(candidates.len(),n_old);
                    for c in candidates {
                        let raw = c["raw_sbe"].as_str().unwrap();
                        assert_eq!(raw.len(), 64);
                        let order_id = c["order_id"].as_u64().unwrap();
                        let encoded_id: String = order_id.to_le_bytes().iter().map(|b| format!("{b:02x}")).collect();
                        assert_eq!(&raw[16..32], encoded_id);
                        assert!(receipts.iter().any(|r|r["publication"]==c["publication"] && r["session"]==c["session"]
                            && r["end"]==c["end"] && r["seq"].as_u64().unwrap()>2));
                    }
                    break;
                }
            }
            assert!(Instant::now()<deadline);std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    #[ignore = "requires an isolated Aeron IPC driver and separate OMS publications"]
    fn silent_publications_have_a_cut_and_topology_change_invalidates_it() {
        let dir = std::env::var("AERON_DIR").unwrap();
        let client = Arc::new(AeronClient::new(&dir).unwrap());
        let stream = 707017;
        let mut old = PairInput::new(client.clone(), "aeron:ipc", stream).unwrap();
        let mut new = PairInput::new(client.clone(), "aeron:ipc", stream).unwrap();
        let silent = DeskOrderPublisher::new(client.clone(), "aeron:ipc", stream).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while old.inventory().unwrap().live.len()!=1 || !new.ready(&old.images().unwrap()).unwrap() {
            assert!(Instant::now()<deadline);
            client.do_work();
        }
        let cut = old.hold(1, 2).unwrap();
        assert!(new.cover(&cut).unwrap(), "silent OMS needs no extra business request");
        drop(silent);
        while !old.inventory().unwrap().live.is_empty() || !new.inventory().unwrap().live.is_empty() {
            assert!(Instant::now()<deadline);
            client.do_work();
        }
        assert!(old.validate_hold(&cut).is_err());
        assert!(!new.cover(&cut).unwrap());
        old.resume();
        assert!(old.poll_active(1, false).unwrap().is_none());
    }

}
