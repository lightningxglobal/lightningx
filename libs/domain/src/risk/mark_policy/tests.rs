use super::*;

struct Fixture {
    policy: MarkPolicy,
    guard: MarkGuard,
    start: Instant,
}

impl Fixture {
    fn new() -> Self {
        Self {
            policy: MarkPolicy {
                stale_after: Duration::from_secs(30),
                max_jump_bps: 1000,
                first_jump_bps: 1000,
                confirm_min: Duration::from_secs(10),
                confirm_max_bps: 5000,
            },
            guard: MarkGuard::default(),
            start: Instant::now(),
        }
    }

    fn mark(&mut self, seq: u64, ticks: i64, ms: u64) -> MarkDecision {
        self.observe("index", seq, ticks, ms, None, false, false)
    }

    fn observe(
        &mut self,
        source: &str,
        sequence: u64,
        ticks: i64,
        ms: u64,
        anchor: Option<i64>,
        release: bool,
        snapshot: bool,
    ) -> MarkDecision {
        self.guard.observe(
            &self.policy,
            Quote {
                source,
                sequence,
                ticks,
                at: self.start + Duration::from_millis(ms),
                snapshot,
            },
            anchor,
            release,
        )
    }
}

#[test]
fn applies_the_first_and_stale_anchor_bands_without_moving_the_reference_on_rejection() {
    let mut feed = Fixture::new();
    feed.policy.first_jump_bps = 500;
    assert_eq!(
        feed.observe("index", 1, 110, 0, Some(100), false, false),
        MarkDecision::OutOfBand
    );
    assert_eq!(
        feed.observe("index", 2, 104, 1, Some(100), false, false),
        MarkDecision::Accepted
    );
    assert_eq!(feed.mark(3, 114, 2), MarkDecision::Accepted);
    assert_eq!(
        feed.observe("index", 4, 124, 31_000, Some(114), false, false),
        MarkDecision::OutOfBand
    );
    assert_eq!(
        feed.observe("index", 5, 115, 31_001, Some(114), false, false),
        MarkDecision::Accepted
    );
}

#[test]
fn validates_price_source_and_sequence_before_operator_release() {
    let mut feed = Fixture::new();
    assert_eq!(feed.mark(7, 100, 0), MarkDecision::Accepted);
    assert_eq!(
        feed.observe("", 8, 200, 1, None, true, false),
        MarkDecision::BadSource
    );
    assert_eq!(
        feed.observe("index", 8, -1, 2, None, true, false),
        MarkDecision::BadPrice
    );
    assert_eq!(
        feed.observe("index", 7, 200, 3, None, true, false),
        MarkDecision::StaleSequence
    );
    assert_eq!(
        feed.observe("index", 1 << 54, 200, 4, None, true, false),
        MarkDecision::BadSequence
    );
    assert_eq!(
        feed.observe("index", MAX_SEQ_STEP + 8, 200, 5, None, true, false),
        MarkDecision::BadSequence
    );
    assert_eq!(
        feed.observe("index", 8, 200, 6, None, true, false),
        MarkDecision::Accepted
    );
    assert_eq!(feed.mark(9, 100, 7), MarkDecision::OutOfBand);
}

#[test]
fn run_needs_three_agreeing_updates_and_minimum_elapsed_time() {
    let mut feed = Fixture::new();
    assert_eq!(feed.mark(1, 100, 0), MarkDecision::Accepted);
    assert_eq!(feed.mark(2, 130, 10), MarkDecision::OutOfBand);
    assert_eq!(feed.mark(3, 132, 25), MarkDecision::OutOfBand);
    assert_eq!(feed.mark(4, 129, 40), MarkDecision::OutOfBand);
    assert_eq!(feed.mark(5, 130, 10_010), MarkDecision::Accepted);
}

#[test]
fn split_runs_restart_after_disagreement_or_expiry() {
    let mut feed = Fixture::new();
    assert_eq!(feed.mark(1, 100, 0), MarkDecision::Accepted);
    assert_eq!(feed.mark(2, 130, 1), MarkDecision::OutOfBand);
    assert_eq!(feed.mark(3, 130, 2), MarkDecision::OutOfBand);
    assert_eq!(feed.mark(4, 70, 10_010), MarkDecision::OutOfBand);
    assert_eq!(
        feed.observe("index", 5, 72, 41_000, Some(100), false, false),
        MarkDecision::OutOfBand
    );
    assert_eq!(
        feed.observe("index", 6, 70, 43_000, Some(100), false, false),
        MarkDecision::OutOfBand
    );
    assert_eq!(
        feed.observe("index", 7, 71, 51_000, Some(100), false, false),
        MarkDecision::Accepted
    );
}

#[test]
fn reconnect_replays_and_unavailable_events_do_not_confirm_or_release() {
    let mut feed = Fixture::new();
    assert_eq!(feed.mark(1, 100, 0), MarkDecision::Accepted);
    assert_eq!(feed.mark(2, 130, 1), MarkDecision::OutOfBand);
    assert_eq!(
        feed.observe("index", 2, 130, 10_001, None, false, true),
        MarkDecision::StaleSequence
    );
    assert_eq!(
        feed.observe("index", 3, 130, 10_002, None, false, true),
        MarkDecision::OutOfBand
    );
    assert_eq!(feed.mark(4, 130, 10_003), MarkDecision::OutOfBand);
    assert_eq!(
        feed.observe("index", 5, 0, 10_004, None, true, false),
        MarkDecision::Unavailable
    );
    assert_eq!(feed.mark(5, 130, 10_005), MarkDecision::StaleSequence);
    assert_eq!(feed.mark(6, 130, 10_006), MarkDecision::OutOfBand);
}

#[test]
fn confirmation_cap_requires_manual_release() {
    let mut feed = Fixture::new();
    assert_eq!(feed.mark(1, 100, 0), MarkDecision::Accepted);
    for (sequence, ms) in [(2, 1), (3, 2), (4, 10_001)] {
        assert_eq!(feed.mark(sequence, 170, ms), MarkDecision::OutOfBand);
    }
    assert_eq!(
        feed.observe("index", 5, 170, 10_002, None, true, false),
        MarkDecision::Accepted
    );
}

#[test]
fn tracks_sequence_per_source_but_compares_to_the_same_reference() {
    let mut feed = Fixture::new();
    assert_eq!(feed.mark(10, 100, 0), MarkDecision::Accepted);
    assert_eq!(
        feed.observe("other", 1, 130, 1, None, false, false),
        MarkDecision::OutOfBand
    );
    assert_eq!(feed.mark(9, 100, 2), MarkDecision::StaleSequence);
    assert_eq!(
        feed.observe("other", 1, 100, 3, None, false, false),
        MarkDecision::StaleSequence
    );
    assert_eq!(
        feed.observe("other", 2, 100, 4, None, false, false),
        MarkDecision::Accepted
    );
}
