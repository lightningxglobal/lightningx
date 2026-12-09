use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, io::Write, path::{Path, PathBuf}, sync::mpsc, thread};

static WORKERS: std::sync::Mutex<Vec<thread::JoinHandle<()>>> = std::sync::Mutex::new(Vec::new());

fn spawn_writer(f: impl FnOnce() -> Result<()> + Send + 'static) -> Result<()> {
    let worker = thread::Builder::new().name("matcher-cut-audit".into()).spawn(move || {
        let result = crate::restore_process_affinity().map_err(anyhow::Error::from).and_then(|()| f());
        if let Err(error) = result { tracing::error!("write handoff audit: {error}"); }
    })?;
    let mut workers = WORKERS.lock().map_err(|_| anyhow::anyhow!("audit registry poisoned"))?;
    workers.retain(|old| !old.is_finished());
    workers.push(worker);
    Ok(())
}

/// Call only after every symbol has stopped and dropped its receipt sender.
pub(crate) fn finish_audits() -> Result<()> {
    let workers = std::mem::take(&mut *WORKERS.lock().map_err(|_| anyhow::anyhow!("audit registry poisoned"))?);
    for worker in workers {
        worker.join().map_err(|_| anyhow::anyhow!("handoff audit worker panicked"))?;
    }
    Ok(())
}

pub(super) struct Target {
    dir: PathBuf,
    identity: Value,
}

impl Target {
    pub(super) fn new(root: &Path, operation: &str, symbol: &str, history: u64, epoch: u64, cut: u64) -> Result<Self> {
        let safe = |s: &str| !s.is_empty() && s.len() <= 64
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        ensure!(safe(operation) && safe(symbol), "invalid audit path components");
        Ok(Self { dir: root.join("handoff-audit").join(operation).join(symbol),
            identity: json!({"operation":operation, "symbol":symbol, "history":history, "epoch":epoch, "cut":cut}) })
    }

    fn publish(&self, name: &str, details: Value) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        let tmp = self.dir.join(format!(".{name}.{}.tmp", std::process::id()));
        let dest = self.dir.join(format!("{name}.json"));
        let mut data = self.identity.clone();
        data.as_object_mut().unwrap().extend(details.as_object().unwrap().clone());
        let mut file = fs::File::create(&tmp)?;
        serde_json::to_writer(&mut file, &data)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        fs::rename(tmp, dest)?;
        fs::File::open(&self.dir)?.sync_all()?;
        Ok(())
    }

    pub(super) fn old(self, commands: std::collections::VecDeque<super::Command>) -> Result<()> {
        // The held branch owns this bounded ring snapshot. Disk completion never
        // gates role transfer; absence of the manifest is reported as pending.
        spawn_writer(move || {
            let candidates: Vec<_> = commands.iter().map(super::Command::candidate).collect();
            self.publish("old", json!({"candidates":candidates}))
        })
    }

    pub(super) fn new_admissions(self, rows: &[Value]) -> Result<Option<Admissions>> {
        let mut horizons = BTreeMap::new();
        for row in rows {
            let end = row["end"].as_i64().context("missing cut position")?;
            let horizon = row["horizon"].as_i64().context("missing prefetch horizon")?;
            ensure!(horizon >= end, "invalid prefetch horizon");
            if horizon > end {
                horizons.insert(row["publication"].as_i64().context("missing publication")?, horizon);
            }
        }
        let (tx,rx) = mpsc::channel::<Admission>();
        spawn_writer(move || self.record(rx))?;
        Ok((!horizons.is_empty()).then_some(Admissions { horizons, tx }))
    }

    fn record(&self, receiver: mpsc::Receiver<Admission>) -> Result<()> {
        let mut receipts = vec![];
        let mut frontiers = BTreeMap::new();
        loop {
            let first = receiver.recv().ok();
            for row in first.iter().copied().chain(receiver.try_iter()) {
                let source = json!({"publication":row.publication,"session":row.session,"end":row.end});
                frontiers.insert(row.publication, source.clone());
                if row.within_horizon {
                    let mut receipt = source;
                    receipt["seq"] = row.seq.into();
                    receipts.push(receipt);
                }
            }
            // Each frontier is published in the same atomic file as all
            // admissions from that image through the frontier.
            self.publish("new", json!({"complete":true,"receipts":receipts,
                "frontiers":frontiers.values().collect::<Vec<_>>()}))?;
            if first.is_none() { return Ok(()); }
        }
    }
}

#[derive(Clone, Copy)]
struct Admission {
    publication: i64,
    session: i32,
    end: i64,
    seq: u64,
    within_horizon: bool,
}

pub(super) struct Admissions {
    horizons: BTreeMap<i64, i64>,
    tx: mpsc::Sender<Admission>,
}

impl Admissions {
    pub(super) fn admit(&mut self, publication: i64, session: i32, end: i64, seq: u64) -> bool {
        let Some(&horizon) = self.horizons.get(&publication) else { return false; };
        if end >= horizon { self.horizons.remove(&publication); }
        let row = Admission { publication, session, end, seq, within_horizon: end <= horizon };
        self.tx.send(row).is_err() || self.horizons.is_empty()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn audit_writer_leaves_the_parent_sequencer_cpu() {
        fn allowed(path: &str) -> String {
            fs::read_to_string(path).unwrap().lines()
                .find_map(|s| s.strip_prefix("Cpus_allowed_list:")).unwrap().trim().to_owned()
        }
        let leader_cpus = allowed("/proc/self/status");
        let (result, reply) = mpsc::channel();
        let expected = leader_cpus.clone();
        thread::spawn(move || {
            let first = expected.split([',','-']).next().unwrap().parse::<usize>().unwrap();
            unsafe {
                let mut mask: libc::cpu_set_t = std::mem::zeroed();
                libc::CPU_SET(first, &mut mask);
                assert_eq!(libc::sched_setaffinity(0, std::mem::size_of_val(&mask), &mask), 0);
            }
            spawn_writer(move || {
                result.send(allowed("/proc/thread-self/status"))?;
                Ok(())
            }).unwrap();
        }).join().unwrap();
        assert_eq!(reply.recv_timeout(std::time::Duration::from_secs(1)).unwrap(), leader_cpus);
    }
}
