//! Phase-4 pg-writer:
//! Read PersistEvent from Aeron or Redpanda (PERSIST_CONFIG JSON) and batch-apply frames to
//! Postgres. Pairs with `redis-writer` (which applies the same stream to
//! Redis L1) so PG writes can be pulled out of the desk-server hot path.
//!
//! # Epoch / leader-fencing
//! PersistEvent frames do NOT carry a leader epoch — they are the
//! already-filtered output of desk_server's ORDER_UPDATE receive path,
//! which enforces epoch fencing before emitting any PersistEvent (see
//! desk_server.rs — `split_epoch` guard, `m_fenced` metric). A stale
//! ex-leader never publishes PersistFrames for the new epoch, so epoch
//! enforcement here is transitively provided by desk_server.
//!
//! Environment:
//!   DATABASE_URL    postgres://user:password@127.0.0.1:5432/mydb
//!   AERON_DIR       /tmp/aeron (macOS default) or /dev/shm/aeron (Linux)
//!   PG_WRITER_BATCH        max frames buffered before forced flush (default 256)
//!   PG_WRITER_FLUSH_MS     time-based flush ceiling in ms        (default 50)
//!   PG_WRITER_MAX_CONNS    sqlx pool size                        (default 8)
//!
//! Runs alongside the existing desk-server DB worker — applies are
//! idempotent (INSERT ON CONFLICT / WHERE id = ANY) so dual-write is safe
//! during the cutover window. Once PR4b/c retire the desk-server PG path,
//! pg-writer becomes the sole writer to `orders`, `accounts`, `trades`.

mod funding;
use aeron_wrapper::AeronClient;
use anyhow::Context;
use crossbeam_queue::ArrayQueue;
use lightning_infra::db;
use lightning_storage::pg::pg_store::{PgWriteLanes, backfill_from_redis};
use lightning_storage::pg::reconcile;
use lightning_transport::aeron::aeron_channels::{PERSIST_CHANNEL, PERSIST_STREAM, aeron_dir};
use lightning_transport::aeron::aeron_transport::PersistSubscriber;
use lightning_transport::wire::persist_event::PersistFrame;
use redpandalink::persist::Offsets;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tracing::{error, info, warn};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();

    let config = redpandalink::persist::Config::load()?;
    let pg_url = db::database_url_from_env().context("DATABASE_URL must be set")?;
    let max_conns: u32 = parse_env_u32("PG_WRITER_MAX_CONNS", 16);
    // Bigger batches amortize the per-flush PG round-trip cost. UNNEST
    // INSERT scales linearly per row, so 5 000-row batches take ~100-200 ms
    // on commodity PG vs ~20-50 ms for 256-row batches — but cut flush rate
    // from ~312/s to ~16/s, lifting effective throughput.
    let max_batch: usize = parse_env_u32("PG_WRITER_BATCH", 5_000) as usize;
    // Parallel writers, each with its own connection and transaction.
    let writers = parse_env_u32("PG_WRITER_PARALLEL", 4).clamp(1, max_conns.max(1)) as usize;
    // PG_WRITER_BATCH is per writer: frames spread evenly over the lanes, so
    // the size trigger scales with their number.
    let max_batch = max_batch * writers;
    let flush_ms: u64 = parse_env_u32("PG_WRITER_FLUSH_MS", 50) as u64;
    // Keep the bridge bounded. When it is full, let Aeron retain unread
    // frames and continue servicing its client conductor.
    let queue_cap: usize = parse_env_u32("PG_WRITER_QUEUE", 1 << 22) as usize; // 4_194_304
    // Account invariant sweep interval (hanging freezes, legacy/atoms
    // drift). Read-only SQL, runs in this writer process — never on the
    // order hot path. 0 disables.
    let reconcile_secs: u64 = parse_env_u32("PG_RECONCILE_SECS", 300) as u64;
    let backfill = std::env::var("BACKFILL_ON_START")
        .map(|s| !s.is_empty())
        .unwrap_or(false);
    let oneshot_backfill = std::env::var("ONESHOT_BACKFILL")
        .map(|s| !s.is_empty())
        .unwrap_or(false);
    let redis_url =
        std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/0".to_string());

    info!(
        "pg-writer starting (pg={}, max_conns={}, max_batch={}, flush_ms={}, backfill={})",
        redacted(&pg_url),
        max_conns,
        max_batch,
        flush_ms,
        backfill,
    );

    // Durability-enforcing pool: every connection pins synchronous_commit=on
    // (fails fast at startup if the server can't honor it).
    let pg = db::create_pool_sized(&pg_url, max_conns)
        .await
        .context("connect PG")?;
    db::run_migrations(&pg).await.context("run migrations")?;
    // Frames carry the instrument id; the `symbols` table maps it to the symbol text. An id is never
    // reassigned, so the table is only ever extended: reload it every few seconds to see a symbol
    // listed after this process started (the OMS refuses to start without an id for its symbols).
    {
        let rows = db::load_instrument_rows(&pg)
            .await
            .context("load instrument ids")?;
        match lightning_transport::wire::instruments::install_rows(rows) {
            Ok(count) => tracing::info!(count, "instrument ids loaded"),
            Err(e) => tracing::warn!(
                "no instrument ids yet ({e}); frames are skipped until symbols.instrument_id is set"
            ),
        }
        let pool = pg.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                match db::load_instrument_rows(&pool).await {
                    Ok(rows) => {
                        let _ = lightning_transport::wire::instruments::install_rows(rows);
                    }
                    Err(e) => tracing::warn!("instrument id reload failed: {e}"),
                }
            }
        });
    }

    // Archive job: rows older than the retention move from the recent tables
    // to the archive tables. Own connection, so it never takes one from the
    // writer lanes. 0 seconds disables it.
    let archive_secs = parse_env_u32("PG_ARCHIVE_SECS", 60) as u64;
    if archive_secs > 0 {
        let keep_secs = i64::from(parse_env_u32("PG_ARCHIVE_KEEP_DAYS", 7)) * 86_400;
        let batch = i64::from(parse_env_u32("PG_ARCHIVE_BATCH", 5_000));
        let archive_pool = db::create_pool_sized(&pg_url, 1)
            .await
            .context("connect PG for the archive job")?;
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(archive_secs)).await;
                match lightning_storage::pg::archive::archive_once(&archive_pool, keep_secs, batch)
                    .await
                {
                    Ok(moved) if moved != Default::default() => {
                        info!(?moved, "archived rows older than the retention")
                    }
                    Ok(_) => {}
                    Err(e) => warn!("archive job failed: {e}"),
                }
            }
        });
    }

    // Optional one-shot backfill: any id present in Redis active_orders
    // but missing from PG is rebuilt from the Redis HASH and INSERTed
    // into PG. Closes the startup gap when pg-writer is brought up after
    // desk-server (Aeron stream subscriptions don't replay historical
    // frames). Idempotent — safe to run repeatedly.
    if backfill {
        info!("BACKFILL_ON_START set — reconciling PG from Redis");
        match redis::Client::open(redis_url.as_str()) {
            Ok(client) => match client.get_multiplexed_async_connection().await {
                Ok(mut conn) => {
                    let _: Result<String, _> = redis::cmd("PING").query_async(&mut conn).await;
                    match backfill_from_redis(&pg, &mut conn).await {
                        Ok(stats) => info!(
                            "backfill done: scanned={} missing={} backfilled={} skipped_decode={}",
                            stats.redis_orders_scanned,
                            stats.missing_in_pg,
                            stats.backfilled,
                            stats.skipped_decode,
                        ),
                        Err(e) => warn!("backfill failed: {e} — continuing anyway"),
                    }
                }
                Err(e) => warn!("Redis connect failed at {redis_url}: {e} — skipping backfill"),
            },
            Err(e) => warn!("Invalid REDIS_URL '{redis_url}': {e} — skipping backfill"),
        }
        if oneshot_backfill {
            info!("ONESHOT_BACKFILL set; exiting after backfill");
            return Ok(());
        }
    }

    // Metrics endpoint (Prometheus text; scraped by VictoriaMetrics).
    if let Ok(addr) = std::env::var("PG_WRITER_METRICS_ADDR") {
        lightning_infra::metrics::spawn_metrics_listener(addr);
    }

    let mut receiver = config.receiver()?;
    let bridge_pauses = Arc::new(AtomicU64::new(0));
    let queue = if receiver.is_none() {
        Some(start_aeron(queue_cap, &bridge_pauses)?)
    } else {
        info!("pg-writer consuming Redpanda");
        None
    };

    // Exactly-once: resume from committed checkpoints — frames at or below
    // a writer's floor are duplicates from replay/restart and are dropped.
    let mut batch = PgWriteLanes::load(&pg, writers)
        .await
        .context("load persist checkpoints")?;
    let mut last_flush = Instant::now();
    let mut total_applied: u64 = 0;
    let mut total_flushes: u64 = 0;
    let mut last_log = Instant::now();
    let mut last_parked_log = Instant::now();
    let mut last_reconcile = Instant::now();
    let mut pending = Offsets::new();
    let mut boundary = funding::Boundary::default();
    let mut record = Vec::new();
    loop {
        let mut did_work = false;
        let mut force = false;
        loop {
            let (mut frame, rest, next) = if let Some(rx) = receiver.as_mut() {
                let Some(((), (topic, part), next)) =
                    rx.poll(|bytes| decode_record(bytes, &mut record))?
                else {
                    break;
                };
                let frame = record[0];
                let shard = frame.publisher_id & lightning_model::PersistGroup::SHARD_MASK;
                let group = frame.kind().unwrap().group();
                anyhow::ensure!(
                    rx.matches(topic, group) && frame.publisher_id == group.publisher(shard),
                    "unexpected persistence route at topic index {topic}, partition {part}"
                );
                if rx.partitions().len() > 1 {
                    anyhow::ensure!(
                        rx.partitions().get(usize::from(shard)) == Some(&part),
                        "unexpected OMS publisher on partition {part}"
                    );
                }
                (frame, &record[1..], Some(((topic, part), next)))
            } else {
                let Some(frame) = queue.as_ref().unwrap().pop() else {
                    break;
                };
                if frame.kind() == Some(lightning_transport::wire::persist_event::PersistKind::LiquidatorRefresh) {
                    continue;
                }
                (frame, &[][..], None)
            };
            did_work = true;
            // Do not commit the lookahead frame when closing the preceding group.
            if batch.requires_flush_before(&frame) {
                total_applied +=
                    flush_and_commit(&pg, &mut batch, receiver.as_ref(), &mut pending).await?;
                total_flushes += 1;
                last_flush = Instant::now();
            }
            let funding = frame.as_funding_settled().is_some();
            if funding
                && let (Some(rx), Some(((topic, part), end))) = (receiver.as_ref(), next)
                && rx.partitions().len() > 1
            {
                if funding::settled(&pg, &frame).await? {
                    pending.insert((topic, part), end);
                    continue;
                }
                let Some(primary) = boundary.arrive(rx.partitions(), part, end, frame)? else {
                    rx.pause(part)?;
                    continue;
                };
                frame = primary;
                boundary.release(topic, &mut pending);
                rx.resume_all()?;
            }
            // Group boundaries cannot occur inside a record. Only advance its
            // offset after the entire record has been admitted or deduplicated.
            for frame in std::iter::once(&frame).chain(rest) {
                let duplicates = batch.duplicate_seq_frames;
                if !batch.push(frame)
                    && batch.duplicate_seq_frames == duplicates
                    && let Some((part, end)) = next
                {
                    anyhow::bail!(
                        "invalid persistence event at {part:?}:{} publisher={} seq={}",
                        end - 1,
                        { frame.publisher_id },
                        { frame.seq }
                    );
                }
            }
            if let Some((part, end)) = next {
                pending.insert(part, end);
            }
            force = funding || batch.len() >= max_batch;
            if force || last_flush.elapsed() >= Duration::from_millis(flush_ms) {
                break;
            }
        }

        // Even a replay consisting entirely of duplicates needs an offset commit.
        if (!batch.is_empty() || !pending.is_empty())
            && (force || last_flush.elapsed() >= Duration::from_millis(flush_ms))
        {
            total_applied +=
                flush_and_commit(&pg, &mut batch, receiver.as_ref(), &mut pending).await?;
            total_flushes += 1;
            last_flush = Instant::now();
        }

        if last_log.elapsed() >= Duration::from_secs(30) {
            if let Some(rx) = &receiver {
                boundary.report(rx.partitions());
            }
            // Export the cumulative counters VictoriaMetrics alerts on.
            lightning_infra::metrics::register_gauge("pgw_applied_total", {
                let v = total_applied;
                move || v as f64
            });
            lightning_infra::metrics::register_gauge("pgw_checkpoint_dup_total", {
                let v = batch.duplicate_seq_frames;
                move || v as f64
            });
            lightning_infra::metrics::register_gauge("pgw_seq_gap_total", {
                let v = batch.seq_gap_frames;
                move || v as f64
            });
            lightning_infra::metrics::register_gauge("pgw_order_coid_conflicts_total", {
                let v = batch.coid_conflicts();
                move || v as f64
            });
            lightning_infra::metrics::register_gauge("pgw_order_fill_clamped_total", {
                let v = batch.fill_clamps();
                move || v as f64
            });
            lightning_infra::metrics::register_gauge("pgw_trade_id_collisions_total", {
                let v = batch.trade_id_collisions();
                move || v as f64
            });
            let sc = batch.skip_counts();
            info!(
                "pg-writer: applied={} flushes={} skipped={} bridge_dropped=0 bridge_backpressure={} queue_depth={} \
                 [unknown_kind={} upsert_bad_code={} upsert_bad_ts={} upsert_empty_str={} \
                 fill_bad_status={} account_empty_asset={} trade_empty_symbol={} \
                 trade_bad_ts={} trade_bad_code={} matching_empty_symbol={} matching_bad_ts={} decode_failed={} refused_absolute={} \
                 amount_invalid={}] terminal_without_reason={} upsert_bad_client_order_id={} \
                 ckpt[dup={} gap={} restarts={}] coid_conflicts={} fill_clamped={} trade_id_collisions={}",
                total_applied,
                total_flushes,
                batch.skipped(),
                bridge_pauses.load(Ordering::Relaxed),
                queue.as_ref().map_or(0, |q| q.len()),
                sc.unknown_kind,
                sc.upsert_bad_code,
                sc.upsert_bad_timestamp,
                sc.upsert_empty_string,
                sc.fill_bad_status,
                sc.account_empty_asset,
                sc.trade_empty_symbol,
                sc.trade_bad_timestamp,
                sc.trade_bad_code,
                sc.matching_empty_symbol,
                sc.matching_bad_timestamp,
                sc.payload_decode_failed,
                sc.refused_absolute,
                sc.amount_atoms_invalid,
                sc.terminal_without_reason,
                sc.upsert_bad_client_order_id,
                batch.duplicate_seq_frames,
                batch.seq_gap_frames,
                batch.publisher_restarts,
                batch.coid_conflicts(),
                batch.fill_clamps(),
                batch.trade_id_collisions(),
            );
            last_log = Instant::now();
        }

        // Order status changes still waiting for their insert frame. A
        // growing count or an old oldest row means inserts were lost.
        if last_parked_log.elapsed() >= Duration::from_secs(60) {
            last_parked_log = Instant::now();
            match sqlx::query_as::<_, (i64, Option<String>)>(
                "SELECT COUNT(*), MIN(parked_at)::text FROM order_parked_updates",
            )
            .fetch_one(&pg)
            .await
            {
                Ok((rows, oldest)) => {
                    lightning_infra::metrics::register_gauge(
                        "pgw_order_parked_updates",
                        move || rows as f64,
                    );
                    info!("order_parked_updates: rows={rows} oldest={oldest:?}");
                }
                Err(e) => warn!("order_parked_updates count failed: {e}"),
            }
        }

        // Periodic account invariant sweep (read-only; see desk::reconcile).
        if reconcile_secs > 0 && last_reconcile.elapsed() >= Duration::from_secs(reconcile_secs) {
            last_reconcile = Instant::now();
            // S1.5: swap-position invariants ride the same sweep.
            match reconcile::check_position_invariants(&pg).await {
                Ok(report) if report.is_clean() => {}
                Ok(report) => {
                    for v in &report.net_violations {
                        tracing::error!(
                            "RECONCILE position net exposure: symbol={} net_lots={} (must be 0)",
                            v.symbol,
                            v.net_lots
                        );
                    }
                    for m in &report.margin_mismatches {
                        tracing::error!(
                            "RECONCILE margin mismatch: user={} account_used={} positions_sum={}",
                            m.user_id,
                            m.account_used_margin_atoms,
                            m.positions_margin_sum_atoms
                        );
                    }
                }
                Err(e) => tracing::warn!("position reconcile failed: {e}"),
            }
            match reconcile::check_account_invariants(&pg).await {
                Ok(report) if report.is_clean() => {
                    info!("reconcile: account invariants clean");
                }
                Ok(report) => {
                    lightning_infra::metrics::counter("pgw_reconcile_violations_total").inc();
                    error!(
                        "reconcile: INVARIANT VIOLATIONS — hanging_frozen={} \
                         trades_drift={} orders_overfill={}",
                        report.hanging_frozen_total,
                        report.trades_drift_total,
                        report.orders_overfill_total,
                    );
                    if !report.trades_drift_keys.is_empty() {
                        error!(
                            "reconcile: trades drift keys={:?}",
                            report.trades_drift_keys
                        );
                    }
                    if !report.orders_overfill_ids.is_empty() {
                        error!(
                            "reconcile: orders OVER-FILL ids={:?}",
                            report.orders_overfill_ids
                        );
                    }
                    for r in &report.hanging_frozen {
                        error!(
                            "reconcile: hanging freeze user={} asset={} frozen_atoms={}",
                            r.user_id, r.asset, r.frozen_atoms
                        );
                    }
                }
                Err(e) => warn!("reconcile sweep failed: {e}"),
            }
        }

        if !did_work {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
}

fn start_aeron(
    queue_cap: usize,
    bridge_pauses: &Arc<AtomicU64>,
) -> anyhow::Result<Arc<ArrayQueue<PersistFrame>>> {
    let dir = aeron_dir();
    info!("connecting Aeron client (dir={})", dir);

    // Bridge queue between Aeron polling (dedicated std::thread) and PG
    // flushing (tokio task). MUST be separated because flush_now().await
    // can park the tokio task for 100ms-2s during PG INSERT, and if that
    // happens on the same thread as Aeron polling, the Aeron client's
    // conductor timeout fires (10s) → entire client dies. We measured
    // pg-writer dying with 47s service interval at 40K conn × 1 op/s.
    let queue: Arc<ArrayQueue<PersistFrame>> = Arc::new(ArrayQueue::new(queue_cap));
    {
        let q = queue.clone();
        lightning_infra::metrics::register_gauge("pgw_bridge_queue_depth", move || q.len() as f64);
        lightning_infra::metrics::register_gauge("pgw_bridge_dropped_total", || 0.0);
        let pauses = bridge_pauses.clone();
        lightning_infra::metrics::register_gauge("pgw_bridge_backpressure_total", move || {
            pauses.load(Ordering::Relaxed) as f64
        });
    }

    let receiver_idle_us = parse_env_u32("PG_WRITER_RECV_IDLE_US", 0);
    let queue_tx = queue.clone();
    let bridge_pauses_tx = bridge_pauses.clone();
    let aeron_dir_owned = dir.clone();
    std::thread::Builder::new()
        .name("pgw-recv".to_string())
        .spawn(move || {
            let aeron =
                Arc::new(AeronClient::new(&aeron_dir_owned).expect("AeronClient::new failed"));
            // Live subscription is created FIRST but not polled until the
            // journal replay (below) completes: frames arriving meanwhile
            // wait in its image buffer, so the replay→live hand-off has no
            // gap; the checkpoint floor drops the overlap.
            let mut sub = PersistSubscriber::new(aeron.clone(), PERSIST_CHANNEL, PERSIST_STREAM)
                .map_err(|e| anyhow::anyhow!("{e}"))
                .expect("create PersistSubscriber");
            info!(
                "[aeron] subscribed to persist stream (channel={}, stream={})",
                PERSIST_CHANNEL, PERSIST_STREAM
            );

            // Journal catch-up: when EXCHANGE_ARCHIVE_CONTROL is set, replay
            // every recording of the persist stream into the bridge queue
            // before going live. Duplicates are dropped by the checkpoint
            // floor; frames the writer never received (down/ring overflow)
            // are recovered. This thread drives its own client's conductor,
            // satisfying the archive threading contract.
            if let Some(cfg) = lightning_transport::aeron::journal::archive_config_from_env() {
                use lightning_transport::aeron::journal::{JournalReplayer, PERSIST_REPLAY_STREAM};
                let mut replayer = JournalReplayer::connect(&aeron, &cfg)
                    .expect("journal replay requested but archive connect failed");
                let recordings = replayer
                    .recordings("ipc", PERSIST_STREAM)
                    .expect("list journal recordings");
                info!("journal: {} recording(s) to replay", recordings.len());
                for rec in &recordings {
                    let Some(replay) = replayer
                        .replay_bounded(rec, PERSIST_CHANNEL, PERSIST_REPLAY_STREAM)
                        .expect("start journal replay")
                    else {
                        continue;
                    };
                    let mut replay_sub = PersistSubscriber::new(
                        aeron.clone(),
                        &replay.session_channel(PERSIST_CHANNEL),
                        PERSIST_REPLAY_STREAM,
                    )
                    .map_err(|e| anyhow::anyhow!("{e}"))
                    .expect("create replay subscriber");
                    // Bounded replay: the archive closes the replay image at
                    // bounded_to — image-close + drained ring is the exact,
                    // event-driven completion signal (no quiet-period
                    // heuristic).
                    let mut replayed: u64 = 0;
                    loop {
                        aeron.do_work();
                        replay_sub.do_work();
                        let mut got = false;
                        while let Some(frame) = replay_sub.poll() {
                            got = true;
                            replayed += 1;
                            while queue_tx.push(frame).is_err() {
                                // During catch-up we must NOT drop: the whole
                                // point is recovering frames. Brief stall is
                                // fine, the flusher is draining concurrently.
                                std::thread::sleep(Duration::from_millis(1));
                            }
                        }
                        if !got && replay_sub.replay_image_closed() {
                            break;
                        }
                        if !got {
                            std::hint::spin_loop();
                        }
                    }
                    info!(
                        "journal: recording {} replayed {} frame(s)",
                        replay.recording_id, replayed
                    );
                }
                info!("journal: catch-up complete, switching to live stream");
            }
            // PG_WRITER_RECV_IDLE_US=0 or unset busy-spins; a positive value
            // backs off and parks for at most that long.
            let mut idle = lightning_infra::idle::Idle::new((receiver_idle_us > 0).then(|| {
                let cfg = lightning_infra::idle::BackoffIdleCfg::from_env();
                let max_park = Duration::from_micros(u64::from(receiver_idle_us));
                lightning_infra::idle::BackoffIdleCfg {
                    min_park: cfg.min_park.min(max_park),
                    max_park,
                    ..cfg
                }
            }));
            loop {
                sub.do_work();
                let did_work = drain_live_bridge(&queue_tx, || sub.poll());
                if queue_tx.is_full() {
                    bridge_pauses_tx.fetch_add(1, Ordering::Relaxed);
                    std::thread::sleep(Duration::from_millis(1));
                } else {
                    idle.idle(did_work);
                }
            }
        })
        .context("spawn pg-writer-aeron thread")?;

    Ok(queue)
}

fn decode_record(bytes: &[u8], frames: &mut Vec<PersistFrame>) -> Option<()> {
    use lightning_transport::wire::persist_event::{FRAME_SIZE, PersistKind};
    frames.clear();
    if bytes.is_empty() || bytes.len() % FRAME_SIZE != 0 {
        return None;
    }
    let first = PersistFrame::from_bytes(bytes)?;
    let group = first.kind()?.group();
    for (index, chunk) in bytes.chunks_exact(FRAME_SIZE).enumerate() {
        let frame = PersistFrame::from_bytes(chunk)?;
        let kind = frame.kind()?;
        if kind == PersistKind::LiquidatorRefresh || frame.seq == 0
            || frame.publisher_id != first.publisher_id
            || frame.seq != first.seq.checked_add(index as u64)?
            || kind.group() != group
            || (bytes.len() > FRAME_SIZE
                && matches!(kind, PersistKind::FundingSettled | PersistKind::AdlPrepare))
        {
            return None;
        }
        frames.push(frame);
    }
    Some(())
}

async fn flush_and_commit(
    pg: &sqlx::PgPool,
    batch: &mut PgWriteLanes,
    receiver: Option<&redpandalink::persist::Receiver>,
    pending: &mut Offsets,
) -> anyhow::Result<u64> {
    // A partial lane failure can leave only checkpoint writes outstanding.
    // Retry the same batch before accepting any more frames.
    let written = loop {
        match flush_now(pg, batch).await {
            Ok(n) => break n,
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    };
    if let Some(rx) = receiver
        && !pending.is_empty()
    {
        rx.commit(pending)
            .with_context(|| format!("commit persist offsets {pending:?}"))?;
        pending.clear();
    }
    Ok(written as u64)
}

async fn flush_now(pg: &sqlx::PgPool, batch: &mut PgWriteLanes) -> anyhow::Result<usize> {
    let started = Instant::now();
    let pending = batch.len();
    let written = match batch.flush(pg).await {
        Ok(n) => n,
        Err(e) => {
            warn!(
                "pg flush failed after {:?} ({} frames in batch): {e} — retaining batch for retry",
                started.elapsed(),
                pending
            );
            return Err(e);
        }
    };
    let dt = started.elapsed();
    if dt > Duration::from_millis(500) {
        warn!(
            "slow pg flush: {} frames → {} rows in {:?}",
            pending, written, dt
        );
    }
    Ok(written)
}

fn parse_env_u32(key: &str, default: u32) -> u32 {
    match std::env::var(key) {
        Ok(v) => match v.parse() {
            Ok(n) => n,
            Err(e) => {
                warn!("invalid {key}='{v}' ({e}); using default {default}");
                default
            }
        },
        Err(_) => default,
    }
}

fn redacted(url: &str) -> String {
    if let Some(at) = url.rfind('@') {
        if let Some(scheme_end) = url.find("://") {
            return format!("{}://***@{}", &url[..scheme_end], &url[at + 1..]);
        }
    }
    url.to_string()
}

// The Aeron receive thread is the only producer. Once it sees a free slot,
// the PG consumer can only make more room while the next frame is polled.
fn drain_live_bridge(
    queue: &ArrayQueue<PersistFrame>,
    mut poll: impl FnMut() -> Option<PersistFrame>,
) -> bool {
    let mut did_work = false;
    while !queue.is_full() {
        let Some(frame) = poll() else { break };
        assert!(
            queue.push(frame).is_ok(),
            "unexpected concurrent bridge producer"
        );
        did_work = true;
    }
    did_work
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_bridge_leaves_next_frame_in_the_source() {
        let queue = ArrayQueue::new(1);
        let mut pending = (1..=2).map(|seq| {
            let mut frame = PersistFrame::zero();
            frame.seq = seq;
            frame
        });

        assert!(drain_live_bridge(&queue, || pending.next()));
        assert!(!drain_live_bridge(&queue, || panic!("polled while full")));
        let first = queue.pop().unwrap().seq;
        assert_eq!(first, 1);

        assert!(drain_live_bridge(&queue, || pending.next()));
        let second = queue.pop().unwrap().seq;
        assert_eq!(second, 2);
        assert!(!drain_live_bridge(&queue, || pending.next()));
    }
}

#[test]
fn records_require_complete_consecutive_frames_from_one_publisher() {
    let mut frame = PersistFrame::insurance_fund_delta(42);
    let mut frames = Vec::new();
    assert!(decode_record(frame.as_bytes(), &mut frames).is_none());
    frame.seq = 17;
    let mut bytes = frame.as_bytes().to_vec();
    assert_eq!(decode_record(&bytes, &mut frames), Some(()));
    assert_eq!(frames.len(), 1);
    assert!(decode_record(&bytes[1..], &mut frames).is_none());
    assert!(decode_record(&bytes.repeat(2), &mut frames).is_none());
    frame.seq += 1;
    bytes.extend_from_slice(frame.as_bytes());
    assert_eq!(decode_record(&bytes, &mut frames), Some(()));
    assert_eq!(frames.len(), 2);
    assert_eq!({ frames[1].seq }, 18);
    frame.seq += 1;
    frame.publisher_id = 1;
    bytes.extend_from_slice(frame.as_bytes());
    assert!(decode_record(&bytes, &mut frames).is_none());
}
