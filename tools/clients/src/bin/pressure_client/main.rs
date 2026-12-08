//! pressure_client: WebSocket load generator against desk-server.
//!
//! Goal: see how many WS connections + ops/s the system holds.
//!
//! Per env vars:
//!   PRESSURE_USERS         # of test users to register/login   (default 10000)
//!   PRESSURE_CONNS         # of WS connections to open         (default 5000)
//!   PRESSURE_OPS_PER_SEC   per-connection place/cancel rate    (default 0.2 = 1 cycle per 5s)
//!   PRESSURE_DURATION_S    test duration in seconds            (default 60)
//!   PRESSURE_RAMP_S        seconds to ramp connections up      (default 30)
//!   PRESSURE_BASE_URL      desk-server base url                (default http://localhost:4003)
//!   PRESSURE_USER_OFFSET   first pressure user index            (default 0)
//!   PRESSURE_SETUP_ONLY    create/load users then exit          (default false)
//!   PRESSURE_EXPORT_USERS_CSV write user_id,idx rows after setup
//!   PRESSURE_SYMBOL        symbol to trade                     (default BTC_USDT)
//!   PRESSURE_PRICE         limit price (far from market)       (default 1.0  — won't fill)
//!   PRESSURE_QTY           order quantity                      (default 0.0001)
//!   PRESSURE_SETUP_PARALLEL concurrent setup HTTP requests      (default 32)
//!
//! Workload per connection (single repeating cycle):
//!   place_order → wait WAIT_AFTER_PLACE → cancel_order → wait remainder.
//!   Cycle period is `1 / PRESSURE_OPS_PER_SEC` seconds.
//!
//! Setup phase:
//!   Registers/logs in PRESSURE_USERS accounts (`pressure_{i}@stress.test`)
//!   sequentially up-front. Each gets test-funds. Tokens reused across
//!   connections.
//!
//! Connect phase:
//!   Connections opened over `PRESSURE_RAMP_S` seconds. Each is assigned
//!   a user round-robin from the pool.
//!
//! Reporting:
//!   Per-second snapshot of [conn_open, conn_failed, place_ok, place_fail,
//!   cancel_ok, cancel_fail, place_p50/p99, cancel_p50/p99] printed to
//!   stdout. Final summary at the end.

use anyhow::Context;
use fastwebsockets::{Frame, OpCode, Payload, WebSocket, handshake};
use http_body_util::Empty;
use hyper::{
    Request,
    body::Bytes,
    header::{CONNECTION, UPGRADE},
};
use hyper_util::rt::TokioIo;
use lightning_transport::wire::ws_sbe;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tracing::{info, warn};

// ── Configuration via env ────────────────────────────────────────────────────

mod config;
mod driver;
mod metrics;
mod users;
mod ws;

use config::*;
use driver::*;
use metrics::*;
use users::*;
use ws::*;

// ── Main ─────────────────────────────────────────────────────────────────────

fn worker_threads() -> usize {
    std::env::var("PRESSURE_WORKERS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(2)
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    lightning_infra::util::install_panic_hook();
    raise_nofile_limit();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(worker_threads())
        .enable_all()
        .build()?;
    runtime.block_on(async_main())
}

fn raise_nofile_limit() {
    let target = std::env::var("NOFILE_LIMIT")
        .ok()
        .and_then(|s| s.parse::<libc::rlim_t>().ok())
        .unwrap_or(262_144);

    unsafe {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
            warn!(
                "getrlimit(RLIMIT_NOFILE) failed: {}",
                std::io::Error::last_os_error()
            );
            return;
        }

        if limit.rlim_cur >= target {
            info!(
                "RLIMIT_NOFILE already sufficient: soft={} hard={}",
                limit.rlim_cur, limit.rlim_max
            );
            return;
        }

        let new_soft = target.min(limit.rlim_max);
        let new_limit = libc::rlimit {
            rlim_cur: new_soft,
            rlim_max: limit.rlim_max,
        };
        if libc::setrlimit(libc::RLIMIT_NOFILE, &new_limit) != 0 {
            warn!(
                "setrlimit(RLIMIT_NOFILE) failed: target={} soft={} hard={} error={}",
                target,
                limit.rlim_cur,
                limit.rlim_max,
                std::io::Error::last_os_error()
            );
            return;
        }

        info!(
            "raised RLIMIT_NOFILE: soft {} -> {} hard={}",
            limit.rlim_cur, new_soft, limit.rlim_max
        );
    }
}

async fn async_main() -> anyhow::Result<()> {
    let cfg = Arc::new(Config::from_env());
    info!(
        "pressure_client: users={} user_offset={} conns={} ops/s/conn={} duration={}s ramp={}s symbol={} price={} qty={}",
        cfg.users,
        cfg.user_offset,
        cfg.conns,
        cfg.ops_per_sec,
        cfg.duration_s,
        cfg.ramp_s,
        cfg.symbol,
        cfg.price,
        cfg.qty,
    );

    let users = setup_users(&cfg).await.context("setup users")?;
    if users.is_empty() {
        anyhow::bail!("no users were set up — abort");
    }
    if let Ok(path) = std::env::var("PRESSURE_EXPORT_USERS_CSV") {
        let mut out = String::with_capacity(users.len() * 16);
        for (i, user) in users.iter().enumerate() {
            let idx = cfg.user_offset + i;
            out.push_str(&format!("{},{}\n", user.user_id, idx));
        }
        std::fs::write(&path, out).with_context(|| format!("write {path}"))?;
        info!("setup: exported {} user rows to {path}", users.len());
    }
    if std::env::var("PRESSURE_SETUP_ONLY")
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false)
    {
        return Ok(());
    }

    let metrics = Arc::new(Metrics::default());

    let test_started = Instant::now();
    let deadline = test_started + Duration::from_secs(cfg.duration_s + cfg.ramp_s);

    // Reporter.
    let reporter_m = metrics.clone();
    let reporter_deadline = deadline;
    let reporter_handle = tokio::spawn(async move {
        reporter(reporter_m, reporter_deadline).await;
    });

    // Connection ramp: spawn cfg.conns drivers over cfg.ramp_s seconds.
    let conns = cfg.conns;
    let ramp_step = if conns > 0 && cfg.ramp_s > 0 {
        Duration::from_secs_f64(cfg.ramp_s as f64 / conns as f64)
    } else {
        Duration::from_millis(0)
    };
    info!(
        "ramping {} connections over {}s ({} µs/conn)",
        conns,
        cfg.ramp_s,
        ramp_step.as_micros()
    );

    let mut handles = Vec::with_capacity(conns);
    for i in 0..conns {
        let cfg2 = cfg.clone();
        let users2 = users.clone();
        let m2 = metrics.clone();
        let conn_deadline = deadline;
        handles.push(tokio::spawn(async move {
            driver(cfg2, users2, m2, i, conn_deadline).await;
        }));
        if i % 100 == 0 {
            info!("spawned {} / {}", i, conns);
        }
        if !ramp_step.is_zero() {
            tokio::time::sleep(ramp_step).await;
        }
    }

    // Wait for everyone.
    for h in handles {
        let _ = h.await;
    }
    let _ = reporter_handle.await;

    // Final summary.
    let cur = metrics.snapshot();
    let elapsed = test_started.elapsed().as_secs_f64();
    println!();
    println!("─── final summary ─────────────────────────────────────────");
    println!("  duration:            {:.1}s", elapsed);
    println!(
        "  conn attempted/open/failed/closed:  {} / {} / {} / {}",
        cur.conn_attempted, cur.conn_open, cur.conn_failed, cur.conn_closed
    );
    if cur.conn_failed > 0 {
        println!(
            "  conn failed breakdown:             addr_unavail={} refused={} timeout={} auth={} other={}",
            cur.conn_fail_addr_unavailable,
            cur.conn_fail_refused,
            cur.conn_fail_timeout,
            cur.conn_fail_auth,
            cur.conn_fail_other
        );
    }
    let place_pct = if cur.place_sent > 0 {
        100.0 * cur.place_ok as f64 / cur.place_sent as f64
    } else {
        0.0
    };
    let cancel_pct = if cur.cancel_sent > 0 {
        100.0 * cur.cancel_ok as f64 / cur.cancel_sent as f64
    } else {
        0.0
    };
    println!(
        "  place sent/ok/fail/ok%:             {} / {} / {} / {:.1}%",
        cur.place_sent, cur.place_ok, cur.place_fail, place_pct
    );
    println!(
        "  cancel sent/ok/fail/ok%:            {} / {} / {} / {:.1}%",
        cur.cancel_sent, cur.cancel_ok, cur.cancel_fail, cancel_pct
    );
    let p_avg_us = if cur.place_sent > 0 {
        cur.place_lat_sum_us / cur.place_sent
    } else {
        0
    };
    let c_avg_us = if cur.cancel_sent > 0 {
        cur.cancel_lat_sum_us / cur.cancel_sent
    } else {
        0
    };
    println!(
        "  place  latency avg/max (µs):        {} / {}  (all sent)",
        p_avg_us, cur.place_lat_max_us
    );
    println!(
        "  place  latency p50/p90/p99 (µs):    {} / {} / {}  (all sent)",
        metrics.place_latency_hist.percentile(0.50),
        metrics.place_latency_hist.percentile(0.90),
        metrics.place_latency_hist.percentile(0.99),
    );
    let p_ok_avg_us = if cur.place_ok > 0 {
        cur.place_ok_lat_sum_us / cur.place_ok
    } else {
        0
    };
    println!(
        "  place OK latency avg/max (µs):      {} / {}  (accepted only)",
        p_ok_avg_us, cur.place_ok_lat_max_us
    );
    println!(
        "  place OK latency p50/p90/p99 (µs):  {} / {} / {}  (accepted only)",
        metrics.place_ok_latency_hist.percentile(0.50),
        metrics.place_ok_latency_hist.percentile(0.90),
        metrics.place_ok_latency_hist.percentile(0.99),
    );
    println!(
        "  cancel latency avg/max (µs):        {} / {}",
        c_avg_us, cur.cancel_lat_max_us
    );
    println!(
        "  cancel latency p50/p90/p99 (µs):    {} / {} / {}",
        metrics.cancel_latency_hist.percentile(0.50),
        metrics.cancel_latency_hist.percentile(0.90),
        metrics.cancel_latency_hist.percentile(0.99),
    );
    let total_ops_per_s = (cur.place_sent + cur.cancel_sent) as f64 / elapsed;
    println!(
        "  total ops/s:                        {:.0}",
        total_ops_per_s
    );
    Ok(())
}
