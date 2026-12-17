use super::*;
use lightning_model::OrderReason;
use crate::entry::rate_limit::{OpClass, SharedRateLimiter};
use lightning_limits::{Book, Live, Policy};
use std::{cell::RefCell, path::PathBuf};

type Job = Box<dyn FnOnce(&AppState) + Send>;
pub(super) enum Command {
    Wire(Packet),
    Rest(Job),
    Drain(oneshot::Sender<Book>),
}
type Queue = Arc<ArrayQueue<Command>>;
#[derive(Clone)]
pub(crate) struct Dispatch {
    config: Config,
    pub(super) queues: Vec<Queue>,
    output: Option<PathBuf>,
}
tokio::task_local! {
    pub(super) static REST: Dispatch;
    static LOCAL: (Option<Live>, RefCell<(Arc<Policy>, Book)>);
}
pub(super) async fn worker(live: Option<Live>, book: Book, run: impl Future<Output = ()>) {
    let policy = live
        .as_ref()
        .map(|l| Arc::clone(&l.policy()))
        .unwrap_or_default();
    LOCAL.scope((live, RefCell::new((policy, book))), run).await;
}
#[inline]
pub(crate) fn admit(old: &SharedRateLimiter, user: i64, n: u32, ms: i64) -> bool {
    let user=lightning_domain::counter_shard::account_owner(user);
    LOCAL
        .try_with(|(live, book)| {
            live.as_ref().map(|live| {
                let mut local = book.borrow_mut();
                let (policy, counters) = &mut *local;
                if live.version() != policy.version {
                    *policy = Arc::clone(&live.policy());
                }
                if policy.enabled() {
                    counters.admit(policy, user, n, ms as u64 / 1000)
                } else {
                    old.try_consume_many(user, OpClass::Place, n).is_ok()
                }
            })
        })
        .ok()
        .flatten()
        .unwrap_or_else(|| old.try_consume_many(user, OpClass::Place, n).is_ok())
}

pub(crate) fn cancel(state: &AppState, user: i64, n: u32, all: bool) -> Result<(), OrderReason> {
    let owner = lightning_domain::counter_shard::account_owner(user);
    let allowed = LOCAL.try_with(|(live, book)| {
        let live = live.as_ref()?;
        let mut local = book.borrow_mut();
        let (policy, counters) = &mut *local;
        if live.version() != policy.version {
            *policy = Arc::clone(&live.policy());
        }
        counters.cancel(policy, owner, n, crate::runtime::now_ms() as u64 / 1000, all)
    }).ok().flatten().unwrap_or_else(|| {
        state.rate_limiter.try_consume_many(owner, OpClass::Cancel, n).is_ok()
    });
    if allowed { Ok(()) } else { Err(OrderReason::RateLimited) }
}

struct BulkGuard {
    locks: Arc<[UserLock]>,
    scope: (i64, Option<String>),
}

impl BulkGuard {
    fn begin(locks: Arc<[UserLock]>, user: i64, symbol: Option<String>) -> Result<Self, OrderReason> {
        let scope = (user, symbol);
        if !user_state_lock(&locks, user).bulk.lock().unwrap().insert(scope.clone()) {
            return Err(OrderReason::SystemBusy);
        }
        Ok(Self { locks, scope })
    }
}

impl Drop for BulkGuard {
    fn drop(&mut self) {
        user_state_lock(&self.locks, self.scope.0).bulk.lock().unwrap().remove(&self.scope);
    }
}

pub(crate) async fn cancel_all(state: &AppState, user: i64, symbol: Option<String>) -> Result<usize, OrderReason> {
    // Reserve the scope before queuing REST work. Release after nonblocking enqueue, even on error.
    let guard = BulkGuard::begin(state.transfers.locks.clone(), user, symbol)?;
    prepare(state, user, move |s| {
        cancel(s, user, 1, true)?;
        let reqs = s.cancel_routes(user, guard.scope.1.as_deref());
        let n = reqs.len();
        if n != 0 {
            s.aeron_cmd_tx.push(lightning_transport::AeronCmd::BatchCancel(reqs))
                .map_err(|_| OrderReason::SystemBusy)?;
        }
        Ok(n)
    }).await?
}

#[test]
fn bulk_busy_only_for_same_account_and_scope() {
    let locks = new_user_locks();
    let begin = |user| BulkGuard::begin(locks.clone(), user, Some("BTC_USDT".into()));
    let guard = begin(7).unwrap();
    assert!(matches!(begin(7), Err(OrderReason::SystemBusy)));
    assert!(begin(8).is_ok());
    assert!(BulkGuard::begin(locks.clone(),7,None).is_ok());
    drop(guard);
    assert!(begin(7).is_ok());
}

// The job reserves and builds the order on its owner. Its continuation
// (persistence, transport and the asynchronous reply) runs on management.
pub(crate) async fn prepare<T: Send + 'static>(
    state: &AppState,
    user: i64,
    job: impl FnOnce(&AppState) -> T + Send + 'static,
) -> Result<T, lightning_model::OrderReason> {
    let Ok(q) = REST.try_with(|d| d.queues[d.config.worker_index(user)].clone()) else {
        return Ok(job(state));
    };
    let (tx, rx) = oneshot::channel();
    let busy = lightning_model::OrderReason::SystemBusy;
    if q.capacity() - q.len() <= FRAGMENT_LIMIT {
        return Err(busy);
    }
    q.push(Command::Rest(Box::new(move |s| {
        let _ = tx.send(job(s));
    })))
    .map_err(|_| busy)?;
    rx.await.map_err(|_| busy)
}

impl Dispatch {
    pub(super) async fn init(config: &Config) -> Result<(Self, Option<Live>, Vec<Book>)> {
        let live = Live::load(lightning_limits::control::Reader::Oms).await?;
        let output = std::env::var_os("LIMIT_SAVE").map(PathBuf::from);
        let mut all = Book::default();
        if let Some(paths) = std::env::var_os("LIMIT_RESTORE") {
            ensure!(live.is_some(), "LIMIT_RESTORE requires policy");
            for path in std::env::split_paths(&paths) {
                let book = serde_json::from_slice(&tokio::fs::read(path).await?)?;
                all.extend_owned(book, |uid| {
                    uid > 0 && uid % config.shard_count as i64 == config.shard as i64
                })?;
            }
        } else if live.as_ref().is_some_and(|l| l.policy().enabled()) {
            tracing::warn!("cold start without order limit counters");
        }
        let queues = (0..config.workers)
            .map(|_| Arc::new(ArrayQueue::new(COMMANDS_PER_WORKER)))
            .collect();
        let books = all.partition(config.workers, |uid| config.worker_index(uid));
        Ok((
            Self {
                config: config.clone(),
                queues,
                output,
            },
            live,
            books,
        ))
    }
}
pub(crate) struct Shutdown {
    pub(super) dispatch: Dispatch,
    pub(super) stop: oneshot::Sender<()>,
    pub(super) management_task: tokio::task::JoinHandle<()>,
}
impl Shutdown {
    pub(crate) async fn save(self) -> Result<()> {
        let Some(path) = self.dispatch.output else {
            return Ok(());
        };
        // Drop the subscription first. Its sender closing lets management
        // finish all accepted REST requests before the FIFO drain markers.
        self.stop
            .send(())
            .map_err(|_| anyhow::anyhow!("order receiver gone"))?;
        self.management_task.await?;

        let mut all = Book::default();
        for q in self.dispatch.queues {
            let (tx, rx) = oneshot::channel();
            let mut marker = Command::Drain(tx);
            while let Err(full) = q.push(marker) {
                marker = full;
                tokio::task::yield_now().await;
            }
            all.extend_owned(rx.await?, |_| true)?;
        }
        let tmp = path.with_extension("partial");
        tokio::fs::write(&tmp, serde_json::to_vec(&all)?).await?;
        tokio::fs::rename(tmp, path).await?;
        Ok(())
    }
}
pub(super) fn drain(tx: oneshot::Sender<Book>) {
    LOCAL.with(|(_, b)| {
        let _ = tx.send(std::mem::take(&mut b.borrow_mut().1));
    });
}

#[tokio::test]
async fn ip_only_keeps_place_bucket() {
    let old = SharedRateLimiter::new(
        Some(crate::entry::rate_limit::RateLimitPolicy {
            requests_per_second: 1,
            burst_capacity: 1,
        }),
        None,
    );
    worker(Some(Live::default()), Book::default(), async {
        assert!(!admit(&old, 1, 2, 60_000));
        assert!(admit(&old, 1, 1, 60_000));
    })
    .await;
}
