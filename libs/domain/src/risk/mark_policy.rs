use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

const MAX_SEQ: u64 = 1 << 53;
const MAX_SEQ_STEP: u64 = 1_000_000_000_000;
const CONFIRM_POSTS: u8 = 3;

pub struct MarkPolicy {
    pub stale_after: Duration,
    pub max_jump_bps: u64,
    pub first_jump_bps: u64,
    pub confirm_min: Duration,
    pub confirm_max_bps: u64,
}

impl MarkPolicy {
    pub fn from_env() -> Self {
        Self {
            stale_after: Duration::from_millis(mark_stale_ms()),
            max_jump_bps: env_u64("MARK_MAX_JUMP_BPS", 1000),
            first_jump_bps: env_u64("MARK_FIRST_JUMP_BPS", 1000),
            confirm_min: Duration::from_millis(env_u64("MARK_CONFIRM_MIN_MS", 10_000)),
            confirm_max_bps: env_u64("MARK_CONFIRM_MAX_BPS", 5000),
        }
    }
}

pub fn mark_stale_ms() -> u64 {
    env_u64("MARK_STALE_MS", super::engine::DEFAULT_MARK_STALE_MS)
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

#[derive(Clone, Copy)]
pub struct Quote<'a> {
    pub source: &'a str,
    pub sequence: u64,
    pub ticks: i64,
    pub at: Instant,
    pub snapshot: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkDecision {
    Accepted,
    OutOfBand,
    Unavailable,
    StaleSequence,
    BadSequence,
    BadSource,
    BadPrice,
}

#[derive(Default)]
struct SourceSequence {
    accepted: Option<u64>,
    refused: Option<u64>,
}

#[derive(Clone, Copy)]
struct Confirmation {
    first_ticks: i64,
    first_at: Instant,
    count: u8,
}

struct AcceptedQuote {
    source: String,
    sequence: u64,
    ticks: i64,
    at: Instant,
}

/// One symbol's mark protection state. Callers supply the observation time
/// and the engine anchor so the policy does not read mutable engine state.
#[derive(Default)]
pub struct MarkGuard {
    last: Option<AcceptedQuote>,
    sequences: HashMap<String, SourceSequence>,
    confirmation: Option<Confirmation>,
}

impl MarkGuard {
    pub fn reset_source_sequences(&mut self) {
        self.sequences.clear();
        self.confirmation = None;
    }

    pub fn repeats_last(&self, quote: Quote<'_>) -> bool {
        self.last.as_ref().is_some_and(|last| {
            (last.source.as_str(), last.sequence, last.ticks)
                == (quote.source, quote.sequence, quote.ticks)
        })
    }

    pub fn observe(
        &mut self,
        policy: &MarkPolicy,
        quote: Quote<'_>,
        anchor: Option<i64>,
        released: bool,
    ) -> MarkDecision {
        use MarkDecision::*;
        if quote.source.is_empty() || quote.source.len() > 64 {
            return BadSource;
        }
        if quote.sequence > MAX_SEQ {
            return BadSequence;
        }
        if let Some(previous) = self.sequences.get(quote.source) {
            if previous.accepted.is_some_and(|last| quote.sequence <= last)
                || previous.refused.is_some_and(|last| quote.sequence <= last)
            {
                return StaleSequence;
            }
            if previous
                .accepted
                .is_some_and(|last| quote.sequence - last > MAX_SEQ_STEP)
            {
                return BadSequence;
            }
        }
        if quote.ticks < 0 {
            return BadPrice;
        }
        if quote.ticks == 0 {
            self.sequences
                .entry(quote.source.to_owned())
                .or_default()
                .refused = Some(quote.sequence);
            self.confirmation = None;
            return Unavailable;
        }
        let anchor = match self.last.as_ref() {
            Some(last) if quote.at.saturating_duration_since(last.at) <= policy.stale_after => {
                Some((last.ticks, policy.max_jump_bps))
            }
            _ => anchor
                .filter(|ticks| *ticks > 0)
                .map(|ticks| (ticks, policy.first_jump_bps)),
        };
        if !released
            && let Some((reference, band)) = anchor
            && !within(quote.ticks, reference, band)
            && !self.confirm_move(policy, quote, reference)
        {
            self.sequences
                .entry(quote.source.to_owned())
                .or_default()
                .refused = Some(quote.sequence);
            return OutOfBand;
        }
        self.sequences
            .entry(quote.source.to_owned())
            .or_default()
            .accepted = Some(quote.sequence);
        self.last = Some(AcceptedQuote {
            source: quote.source.to_owned(),
            sequence: quote.sequence,
            ticks: quote.ticks,
            at: quote.at,
        });
        self.confirmation = None;
        Accepted
    }

    fn confirm_move(&mut self, policy: &MarkPolicy, quote: Quote<'_>, reference: i64) -> bool {
        // Reconnection snapshots can establish the current dispute, but only
        // new deltas can contribute to a large-move confirmation.
        if quote.snapshot {
            return false;
        }
        let run = match self.confirmation {
            Some(previous)
                if quote.at.saturating_duration_since(previous.first_at) <= policy.stale_after
                    && within(quote.ticks, previous.first_ticks, policy.max_jump_bps) =>
            {
                Confirmation {
                    count: previous.count.saturating_add(1),
                    ..previous
                }
            }
            _ => Confirmation {
                first_ticks: quote.ticks,
                first_at: quote.at,
                count: 1,
            },
        };
        self.confirmation = Some(run);
        run.count >= CONFIRM_POSTS
            && quote.at.saturating_duration_since(run.first_at) >= policy.confirm_min
            && within(quote.ticks, reference, policy.confirm_max_bps)
    }
}

fn within(candidate: i64, reference: i64, bps: u64) -> bool {
    (i128::from(candidate) - i128::from(reference)).abs() * 10_000
        <= i128::from(reference) * i128::from(bps)
}

#[cfg(test)]
mod tests;
