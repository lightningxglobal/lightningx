//! Shared idle strategy for polling threads.

use std::time::Duration;

/// Backoff parameters, same shape as atlas-common `BackoffIdleCfg`.
#[derive(Clone, Copy, Debug)]
pub struct BackoffIdleCfg {
    pub spins: u32,
    pub yields: u32,
    pub min_park: Duration,
    pub max_park: Duration,
}

impl BackoffIdleCfg {
    /// `BACKOFF_IDLE=spins,yields,min_park_us,max_park_us`; unset or malformed
    /// uses 32,128,10,100.
    pub fn from_env() -> Self {
        let parsed: Vec<u64> = std::env::var("BACKOFF_IDLE")
            .ok()
            .map(|value| {
                value
                    .split(',')
                    .filter_map(|part| part.trim().parse().ok())
                    .collect()
            })
            .unwrap_or_default();
        let [spins, yields, min_us, max_us] =
            <[u64; 4]>::try_from(parsed).unwrap_or([32, 128, 10, 100]);
        Self {
            spins: spins as u32,
            yields: yields as u32,
            min_park: Duration::from_micros(min_us),
            max_park: Duration::from_micros(max_us.max(min_us)),
        }
    }
}

/// Spin, then yield, then park with a geometrically growing timeout.
/// Ported from atlas-common `middleware/backoff_idle.rs`.
#[derive(Clone, Copy)]
pub struct BackoffIdle {
    cfg: BackoffIdleCfg,
    cur_park: Duration,
    i: u32,
}

impl BackoffIdle {
    pub fn new(cfg: BackoffIdleCfg) -> Self {
        Self {
            cur_park: cfg.min_park,
            i: 0,
            cfg,
        }
    }

    /// Call when a poll found no work.
    pub fn idle(&mut self) {
        self.i = self.i.saturating_add(1);
        if self.i <= self.cfg.spins {
            std::hint::spin_loop();
            return;
        }
        if self.i <= self.cfg.spins.saturating_add(self.cfg.yields) {
            std::thread::yield_now();
            return;
        }
        std::thread::park_timeout(self.cur_park);
        self.cur_park = self.cfg.max_park.min(self.cur_park.saturating_mul(2));
    }

    /// Call after work was done.
    pub fn reset(&mut self) {
        self.i = 0;
        self.cur_park = self.cfg.min_park;
    }
}

/// Idle strategy of one polling thread: busy-spin, or [`BackoffIdle`] when
/// the deployment asks for it. Unconfigured threads busy-spin.
pub struct Idle {
    backoff: Option<BackoffIdle>,
    stats: Option<IdleStats>,
}

/// Per-thread duty-cycle report on stderr, enabled with `IDLE_STATS=1`. A
/// stage near 100% busy is the one the pipeline is waiting on.
struct IdleStats {
    last: std::time::Instant,
    window_start: std::time::Instant,
    busy: Duration,
    work_passes: u64,
    prev_work: bool,
}

impl Idle {
    /// Busy-spin when `backoff` is `None`.
    pub fn new(backoff: Option<BackoffIdleCfg>) -> Self {
        let now = std::time::Instant::now();
        Self {
            backoff: backoff.map(BackoffIdle::new),
            stats: std::env::var_os("IDLE_STATS").map(|_| IdleStats {
                last: now,
                window_start: now,
                busy: Duration::ZERO,
                work_passes: 0,
                prev_work: false,
            }),
        }
    }

    /// Busy-spin unless `config_key` (or `DESK_SPIN`) is `false`/`0`.
    pub fn from_env(config_key: &str) -> Self {
        let value = std::env::var(config_key).or_else(|_| std::env::var("DESK_SPIN"));
        let spinning = !matches!(value.as_deref(), Ok("0" | "false"));
        Self::new((!spinning).then(BackoffIdleCfg::from_env))
    }

    pub fn idle(&mut self, did_work: bool) {
        if let Some(stats) = &mut self.stats {
            let now = std::time::Instant::now();
            // Some loops report work before doing it, others after: count
            // the interval on either side of a working pass.
            if did_work || stats.prev_work {
                stats.busy += now - stats.last;
            }
            stats.work_passes += u64::from(did_work);
            stats.prev_work = did_work;
            stats.last = now;
            let window = now - stats.window_start;
            if window >= Duration::from_secs(1) {
                eprintln!(
                    "IDLE_STATS thread={} busy_pct={:.1} work_passes={}",
                    std::thread::current().name().unwrap_or("?"),
                    100.0 * stats.busy.as_secs_f64() / window.as_secs_f64(),
                    stats.work_passes
                );
                stats.window_start = now;
                stats.busy = Duration::ZERO;
                stats.work_passes = 0;
            }
        }
        match &mut self.backoff {
            None if did_work => {}
            None => std::hint::spin_loop(),
            Some(backoff) if did_work => backoff.reset(),
            Some(backoff) => backoff.idle(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_parks_only_after_spins_and_yields_and_resets_on_work() {
        let cfg = BackoffIdleCfg {
            spins: 2,
            yields: 3,
            min_park: Duration::from_micros(1),
            max_park: Duration::from_micros(4),
        };
        let mut idle = BackoffIdle::new(cfg);
        for _ in 0..5 {
            idle.idle();
        }
        assert_eq!(
            idle.cur_park, cfg.min_park,
            "no park during spin and yield phases"
        );
        for _ in 0..4 {
            idle.idle();
        }
        assert_eq!(idle.cur_park, cfg.max_park, "park grows and is capped");
        idle.reset();
        assert_eq!((idle.i, idle.cur_park), (0, cfg.min_park));
    }
}
