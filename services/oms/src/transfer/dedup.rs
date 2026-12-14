use dashmap::DashMap;
use lightning_model::TransferRejectReason;

/// What the risk engine did with a transfer id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Applied,
    Rejected(TransferRejectReason),
    /// No attempt was made. The transfer remains Pending and gets no dedup entry.
    Deferred,
}

/// The first outcome of every transfer id this process has run through
/// the risk engine. A repeated request, or a row found Pending again, gets
/// that outcome back instead of running the engine a second time.
#[derive(Default)]
pub struct Dedup {
    outcomes: DashMap<i64, Outcome>,
}

impl Dedup {
    pub fn get(&self, id: i64) -> Option<Outcome> {
        self.outcomes.get(&id).map(|o| *o)
    }

    /// Records `o` unless `id` already has an outcome; the first one stays.
    pub fn record(&self, id: i64, o: Outcome) {
        self.outcomes.entry(id).or_insert(o);
    }

    /// Runs `apply` only when `id` has no outcome yet and records what it
    /// returns. The map entry stays locked meanwhile, so a concurrent call
    /// for the same id waits and gets the recorded outcome.
    pub(crate) fn first_outcome(&self, id: i64, apply: impl FnOnce() -> Outcome) -> Outcome {
        *self.outcomes.entry(id).or_insert_with(apply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_delivery_returns_first_outcome() {
        let dedup = Dedup::default();
        let refused = Outcome::Rejected(TransferRejectReason::InsufficientTransferable);
        dedup.record(9, refused);
        assert_eq!(dedup.get(9), Some(refused));

        dedup.record(9, Outcome::Applied);
        assert_eq!(dedup.get(9), Some(refused));
        assert_eq!(dedup.first_outcome(9, || Outcome::Applied), refused);
        assert_eq!(dedup.get(10), None);
    }
}
