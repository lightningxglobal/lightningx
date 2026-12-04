/// Shared leadership state maintained by the lease task in main():
/// `epoch` < 0 means "not leader". Engine threads read these atomics each
/// loop — no IO on the matching path.
#[derive(Clone)]
pub(crate) struct LeadershipHandle {
    pub(crate) epoch: std::sync::Arc<std::sync::atomic::AtomicI64>,
}

impl LeadershipHandle {
    #[inline]
    pub(crate) fn current_epoch(&self) -> Option<i64> {
        let e = self.epoch.load(std::sync::atomic::Ordering::Relaxed);
        (e >= 0).then_some(e)
    }
}
