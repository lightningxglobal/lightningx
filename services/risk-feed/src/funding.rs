//! Minute sampling, recovery and settlement run outside the mark calculation loop.
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use lightning_domain::money::{AMOUNT_SCALE, AmountAtoms};
use sqlx::PgPool;

use crate::{SharedMarks, proto::FundingQuote};

const MINUTE: i64 = 60_000;
type Samples = BTreeMap<i64, i64>;
pub(super) type Books = Arc<Mutex<HashMap<String, Book>>>;

#[derive(Clone)]
pub(super) struct Book {
    pub observed: Instant,
    pub bids: Vec<(f64, f64)>,
    pub asks: Vec<(f64, f64)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Policy {
    interval: i32,
    anchor: i64,
    interest: i64,
    clamp: i64,
    floor: i64,
    cap: i64,
    impact: i64,
}

impl Policy {
    pub fn parse(f: &lightning_catalog::Funding) -> Option<Self> {
        let atoms = |v: &str| Some(AmountAtoms::from_decimal_str(v).ok()?.atoms());
        let rate = |v: &str| atoms(v)?.checked_mul(10);
        let interval = i32::try_from(f.funding_interval_secs).ok()?;
        if interval <= 0 || interval % 60 != 0 {
            return None;
        }
        Some(Self {
            interval,
            anchor: chrono::DateTime::parse_from_rfc3339(&f.funding_anchor_time)
                .ok()?
                .timestamp_millis(),
            interest: rate(&f.interest_rate)?,
            clamp: rate(&f.premium_clamp)?,
            floor: rate(&f.funding_rate_floor)?,
            cap: rate(&f.funding_rate_cap)?,
            impact: atoms(&f.impact_notional)?,
        })
    }

    fn period(self) -> i64 {
        i64::from(self.interval) * 1000
    }

    fn boundary(self, now: i64) -> i64 {
        now - (now - self.anchor).rem_euclid(self.period())
    }

    fn rate(self, average: i64) -> i64 {
        let p = i128::from(average);
        let d = i128::from(self.clamp);
        let damped = p + (i128::from(self.interest) - p).clamp(-d, d);
        (damped * i128::from(self.interval) / 28_800).clamp(self.floor.into(), self.cap.into())
            as i64
    }
}

fn impact(levels: &[(f64, f64)], target: i64, bids: bool) -> Option<i64> {
    let total = i128::from(target) * i128::from(AMOUNT_SCALE);
    let mut remaining = total;
    let mut base = 0_i128;
    let mut previous = None;
    for &(price, size) in levels {
        let price = i128::from(AmountAtoms::from_f64_round(price).ok()?.atoms());
        let size = i128::from(AmountAtoms::from_f64_round(size).ok()?.atoms());
        if price <= 0
            || size <= 0
            || previous.is_some_and(|p| if bids { price >= p } else { price <= p })
        {
            return None;
        }
        if price * size >= remaining {
            // Divide by (base + remaining/price), retaining the exact fractional fill.
            let divisor = base.checked_mul(price)?.checked_add(remaining)?;
            return i64::try_from(total.checked_mul(price)? / divisor).ok();
        }
        previous = Some(price);
        base += size;
        remaining -= price * size;
    }
    None
}

fn premium(index: i64, bid: i64, ask: i64) -> Option<i64> {
    if index <= 0 || bid <= 0 || ask < bid {
        return None;
    }
    let diff = (bid - index).max(0) - (index - ask).max(0);
    (i128::from(diff) * 1_000_000_000 / i128::from(index))
        .try_into()
        .ok()
}

fn average(samples: &Samples, start: i64, end: i64) -> (i64, i32) {
    weighted(samples.range(start..end).map(|(_, &value)| value))
}

fn weighted(values: impl Iterator<Item = i64>) -> (i64, i32) {
    let mut sum = 0;
    let mut weight = 0;
    let mut count = 0;
    for value in values {
        count += 1;
        sum += i128::from(count) * i128::from(value);
        weight += i128::from(count);
    }
    ((sum / weight.max(1)) as i64, count)
}

struct Window {
    policy: Policy,
    samples: Samples,
    confirmed: Option<(i64, i64)>,
    pending: Option<i64>,
    decided: Option<i64>,
    refresh_at: i64,
}

impl Window {
    async fn restore(db: Option<&PgPool>, id: i32, policy: Policy, now: i64) -> sqlx::Result<Self> {
        let mut samples = Samples::new();
        let mut pending = None;
        if let Some(db) = db {
            let rows = sqlx::query_as::<_, (i64, i64)>(
                "SELECT sampled_at_ms, premium_e9 FROM funding_samples
                 WHERE instrument_id=$1 AND sampled_at_ms BETWEEN $2 AND $3
                   AND impact_notional_atoms=$4",
            )
            .bind(id)
            .bind(now - policy.period() - MINUTE)
            .bind(now)
            .bind(policy.impact)
            .fetch_all(db)
            .await?;
            samples.extend(
                rows.into_iter()
                    .filter(|(ts, _)| (ts - policy.anchor) % MINUTE == 0),
            );
            pending = sqlx::query_scalar(
                "SELECT settled_at_ms FROM funding_decisions WHERE instrument_id=$1
                 ORDER BY settled_at_ms DESC LIMIT 1",
            )
            .bind(id)
            .fetch_optional(db)
            .await?;
        }
        Ok(Self {
            policy,
            samples,
            confirmed: None,
            pending,
            decided: pending,
            refresh_at: 0,
        })
    }

    async fn update(
        &mut self,
        db: Option<&PgPool>,
        input: Input,
        now: i64,
    ) -> sqlx::Result<FundingQuote> {
        let p = self.policy;
        let slot = now - (now - p.anchor).rem_euclid(MINUTE);
        let boundary = p.boundary(now);
        let next = boundary + p.period();
        let id = input.id;
        self.samples
            .retain(|&ts, _| ts >= slot - p.period() && ts <= slot);
        // Only the first minute of a boundary can supply its current mark.
        // A restart may have already persisted the new minute. Exclude it.
        if let Some(db) = db
            && input.settle
            && slot == boundary
            && self.decided.is_none_or(|last| last < boundary)
            && input.mark_ticks > 0
            && input.index > 0
        {
            let (avg, count) = average(&self.samples, boundary - p.period(), boundary);
            if count == p.interval / 60 {
                sqlx::query(
                    "INSERT INTO funding_decisions
                     (instrument_id, settled_at_ms, next_settlement_at_ms, rate_e9, mark_price_ticks,
                      index_price_atoms, premium_avg_e9, interest_rate_e9, interval_secs, sample_count)
                     VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)
                     ON CONFLICT (instrument_id, settled_at_ms) DO NOTHING",
                )
                .bind(id).bind(boundary).bind(next).bind(p.rate(avg)).bind(input.mark_ticks)
                .bind(input.index).bind(avg).bind(p.interest).bind(p.interval).bind(count)
                .execute(db).await?;
                self.decided = Some(boundary);
                self.pending = Some(boundary);
            }
        }
        let start = slot + MINUTE - p.period();
        if !self.samples.contains_key(&slot)
            && let Some(book) = input.book
            && let Some(bid) = impact(&book.bids, p.impact, true)
            && let Some(ask) = impact(&book.asks, p.impact, false)
            && let Some(value) = premium(input.index, bid, ask)
        {
            let mut committed = Some(value);
            if let Some(db) = db {
                let (avg, _) = weighted(
                    self.samples
                        .range(start..slot)
                        .map(|(_, &v)| v)
                        .chain([value]),
                );
                let inserted = sqlx::query(
                    "INSERT INTO funding_samples
                     (instrument_id, sampled_at_ms, index_price_atoms, impact_bid_atoms,
                      impact_ask_atoms, impact_notional_atoms, premium_e9, premium_avg_e9, predicted_rate_e9)
                     VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)
                     ON CONFLICT (instrument_id, sampled_at_ms) DO NOTHING",
                )
                .bind(id).bind(slot).bind(input.index).bind(bid).bind(ask)
                .bind(p.impact).bind(value).bind(avg).bind(p.rate(avg))
                .execute(db).await?;
                if inserted.rows_affected() == 0 {
                    // Another writer won. Only the committed sample can contribute.
                    committed = sqlx::query_scalar(
                        "SELECT premium_e9 FROM funding_samples WHERE instrument_id=$1
                         AND sampled_at_ms=$2 AND impact_notional_atoms=$3",
                    )
                    .bind(id)
                    .bind(slot)
                    .bind(p.impact)
                    .fetch_optional(db)
                    .await?;
                }
            }
            if let Some(value) = committed {
                self.samples.insert(slot, value);
            }
        }
        if let Some(db) = db
            && now >= self.refresh_at
        {
            self.confirmed = sqlx::query_as(
                "SELECT (EXTRACT(EPOCH FROM settled_at)*1000)::BIGINT, rate_e9 FROM funding_history
                 WHERE instrument_id=$1 ORDER BY settled_at DESC LIMIT 1",
            )
            .bind(id)
            .fetch_optional(db)
            .await?;
            if let Some((at, _)) = self.confirmed {
                self.pending = self.pending.filter(|&pending| pending > at);
            }
            // A read-only replica also needs to discover rounds settled by a peer.
            self.refresh_at = if self.pending.is_some() || slot == boundary {
                now + 2_000
            } else {
                next
            };
        }
        let (avg, count) = average(&self.samples, start, slot + MINUTE);
        Ok(FundingQuote {
            symbol: input.symbol,
            predicted_rate_e9: self.samples.contains_key(&slot).then(|| p.rate(avg)),
            next_settlement_at_ms: next,
            interval_secs: p.interval as u32,
            last_rate_e9: self.confirmed.map(|(_, rate)| rate),
            settled_at_ms: self.confirmed.map_or(0, |(ts, _)| ts),
            sampled_at_ms: self.samples.last_key_value().map_or(0, |(&ts, _)| ts),
            sample_count: count as u32,
        })
    }
}

// A stalled database must not keep a past prediction or countdown live.
pub(super) fn fresh(quote: &mut FundingQuote, now: i64) -> bool {
    if now >= quote.sampled_at_ms + MINUTE {
        quote.predicted_rate_e9 = None;
    }
    now < quote.next_settlement_at_ms
}

struct Input {
    id: i32,
    policy: Policy,
    symbol: String,
    index: i64,
    mark_ticks: i64,
    settle: bool,
    book: Option<Book>,
}

pub(super) async fn run(state: SharedMarks, depth: Books, db: Option<PgPool>, settle: bool) {
    let mut installed = None;
    let mut windows: HashMap<i32, Window> = HashMap::new();
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let (version, now, inputs) = {
            let books = depth.lock().unwrap();
            let marks = state.lock().unwrap();
            let now = external_data::unix_ms() as i64;
            let inputs = marks
                .targets
                .iter()
                .filter_map(|target| {
                    let listing = marks.directory.listed.get(&target.symbol)?;
                    let policy = listing.funding?;
                    if target.tick_atoms <= 0 {
                        return None;
                    }
                    let max_age = target.sources.iter().find(|s| s.market.is_none())?.max_age;
                    let book = books
                        .get(&target.symbol)
                        .filter(|book| book.observed.elapsed() <= Duration::from_millis(max_age))
                        .cloned();
                    Some(Input {
                        id: listing.id as i32,
                        settle,
                        policy,
                        symbol: target.symbol.clone(),
                        index: target.index,
                        mark_ticks: target
                            .mark
                            .as_ref()
                            .map_or(0, |m| m.price_atoms / target.tick_atoms),
                        book,
                    })
                })
                .collect::<Vec<_>>();
            (marks.directory.version, now, inputs)
        };
        let mut quotes = Vec::new();
        if installed != Some(version) {
            let active: HashSet<_> = inputs.iter().map(|input| input.id).collect();
            windows.retain(|id, _| active.contains(id));
            installed = Some(version);
        }
        for input in inputs {
            let id = input.id;
            if windows.get(&id).is_none_or(|w| w.policy != input.policy) {
                match Window::restore(db.as_ref(), id, input.policy, now).await {
                    Ok(window) => {
                        windows.insert(id, window);
                    }
                    Err(error) => {
                        tracing::warn!(id, %error, "funding recovery failed");
                        continue;
                    }
                }
            }
            // A preceding database await can span a policy change or minute.
            let current = external_data::unix_ms() as i64;
            if state.lock().unwrap().directory.version != version
                || (current - input.policy.anchor).div_euclid(MINUTE)
                    != (now - input.policy.anchor).div_euclid(MINUTE)
            {
                continue;
            }
            match windows
                .get_mut(&id)
                .unwrap()
                .update(db.as_ref(), input, now)
                .await
            {
                Ok(quote) => quotes.push(quote),
                Err(error) => {
                    // Rehydrate from PG before using any unconfirmed sample.
                    windows.remove(&id);
                    tracing::warn!(id, %error, "funding persistence failed");
                }
            }
        }
        let mut marks = state.lock().unwrap();
        if version == marks.directory.version {
            marks.funding = quotes;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> Policy {
        Policy {
            interval: 14_400,
            anchor: 3_600_000,
            interest: 100_000,
            clamp: 500_000,
            floor: -700_000,
            cap: 800_000,
            impact: 1_000_000_000,
        }
    }

    #[test]
    fn exact_quote_target_uses_only_part_of_final_level() {
        // Spend 10 quote for 1 + 1 base at prices 4 and 6.
        assert_eq!(
            impact(&[(4., 1.), (6., 3.)], 1_000_000_000, false),
            Some(500_000_000)
        );
        assert_eq!(impact(&[(4., 1.)], 1_000_000_000, false), None);
        assert_eq!(impact(&[(4., 1.), (6., 3.)], 1_000_000_000, true), None);
        assert_eq!(premium(100, 101, 102), Some(10_000_000));
        assert_eq!(premium(100, 98, 99), Some(-10_000_000));
        assert_eq!(premium(100, 99, 101), Some(0));
        assert_eq!(premium(100, 102, 101), None);
    }

    #[test]
    fn anchored_schedule_damps_then_scales_then_bounds() {
        let p = policy();
        assert_eq!(p.boundary(0), -10_800_000);
        assert_eq!(p.boundary(18_000_000), 18_000_000);
        assert_eq!(p.rate(0), 50_000);
        assert_eq!(p.rate(900_000), 200_000);
        assert_eq!(p.rate(-900_000), -200_000);
        assert_eq!(p.rate(3_000_000), 800_000);
        assert_eq!(p.rate(-3_000_000), -700_000);
    }

    #[test]
    fn settlement_requires_previous_full_window_even_after_current_sample() {
        let mut rows = Samples::from([(0, 12), (MINUTE, 30), (3 * MINUTE, 90)]);
        assert_eq!(average(&rows, 0, 3 * MINUTE), (24, 2));
        rows.insert(2 * MINUTE, 60);
        assert_eq!(average(&rows, 0, 3 * MINUTE), (42, 3));
        assert_eq!(average(&rows, MINUTE, 4 * MINUTE), (70, 3));
    }

    fn input(policy: Policy) -> Input {
        Input {
            id: 7,
            policy,
            symbol: "BTC_USDT".into(),
            index: 100 * AMOUNT_SCALE,
            mark_ticks: 10_000,
            settle: true,
            book: Some(Book {
                observed: Instant::now(),
                bids: vec![(99., 1.)],
                asks: vec![(101., 1.)],
            }),
        }
    }

    #[tokio::test]
    async fn current_minute_requires_depth_and_spot_and_cannot_double_sample() {
        let p = policy();
        let mut window = Window::restore(None, 7, p, MINUTE).await.unwrap();
        let mut missing = input(p);
        missing.index = 0;
        let q = window.update(None, missing, MINUTE).await.unwrap();
        assert_eq!(q.predicted_rate_e9, None);
        let q = window.update(None, input(p), MINUTE + 1).await.unwrap();
        assert_eq!(q.predicted_rate_e9, Some(50_000));
        let mut stale = q;
        assert!(fresh(&mut stale, 2 * MINUTE));
        assert_eq!(stale.predicted_rate_e9, None);
        assert!(!fresh(&mut stale, p.anchor));
        let q = window.update(None, input(p), MINUTE + 2).await.unwrap();
        assert_eq!((q.sample_count, q.sampled_at_ms), (1, MINUTE));
        let mut missing = input(p);
        missing.book = None;
        let q = window.update(None, missing, MINUTE * 2).await.unwrap();
        assert_eq!(q.predicted_rate_e9, None);
        assert_eq!(q.last_rate_e9, None);
    }

    #[tokio::test]
    #[ignore = "requires RISK_TEST_DATABASE_URL with funding migrations"]
    async fn funding_restart_and_confirmation() -> anyhow::Result<()> {
        let db = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect(&std::env::var("RISK_TEST_DATABASE_URL")?)
            .await?;
        // A single session shadows all writes. No shared rows or sequences.
        sqlx::raw_sql(
            "CREATE TEMP TABLE funding_samples (LIKE public.funding_samples INCLUDING INDEXES);
             CREATE TEMP TABLE funding_decisions (LIKE public.funding_decisions INCLUDING INDEXES);
             CREATE TEMP TABLE funding_history (rate_e9 BIGINT, settled_at TIMESTAMPTZ, instrument_id INTEGER);
             SET search_path TO pg_temp",
        ).execute(&db).await?;
        let p = Policy {
            interval: 120,
            anchor: 0,
            ..policy()
        };
        let mut w = Window::restore(Some(&db), 7, p, 0).await?;
        w.update(Some(&db), input(p), 0).await?;
        w.update(Some(&db), input(p), MINUTE).await?;
        let at = 2 * MINUTE;
        let mut monitor = input(p);
        monitor.settle = false;
        monitor.book = None;
        w.update(Some(&db), monitor, at).await?;
        let mut invalid = input(p);
        invalid.mark_ticks = 0;
        invalid.index = 0;
        w.update(Some(&db), invalid, at).await?;
        let mut w = Window::restore(Some(&db), 7, p, at).await?;
        assert_eq!(w.decided, None);
        let mut current = input(p);
        current.index = 90 * AMOUNT_SCALE;
        let q = w.update(Some(&db), current, at).await?;
        assert_eq!(q.last_rate_e9, None);
        assert_ne!(q.predicted_rate_e9, Some(p.rate(0)));
        let mut w = Window::restore(Some(&db), 7, p, at).await?;
        let q = w.update(Some(&db), input(p), at).await?;
        assert_eq!(q.last_rate_e9, None);
        let decisions = sqlx::query_as::<_, (i64, i64, i32)>(
            "SELECT settled_at_ms, rate_e9, sample_count FROM funding_decisions",
        )
        .fetch_all(&db)
        .await?;
        assert_eq!(decisions, vec![(at, p.rate(0), 2)]);
        sqlx::query(
            "INSERT INTO funding_history SELECT rate_e9, to_timestamp(settled_at_ms / 1000), instrument_id FROM funding_decisions",
        ).execute(&db).await?;
        let q = w.update(Some(&db), input(p), at + 2000).await?;
        assert_eq!(q.last_rate_e9, Some(p.rate(0)));
        assert_eq!(q.settled_at_ms, at);
        db.close().await;
        Ok(())
    }
}
