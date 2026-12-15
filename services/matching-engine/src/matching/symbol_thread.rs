use super::*;

/// The trade id a journal-mode symbol thread continues after when nothing
/// replays: no snapshot, no prior recording and no execution log entry.
/// Without it trade ids would restart at 1 over the stored ones (a fills /
/// trades key collision pg-writer drops). `None`: something restores the
/// sequence exactly, or nothing is stored.
pub(crate) fn empty_journal_trade_seed(
    has_snapshot: bool,
    prior_recordings: usize,
    execution_log_end: u64,
    stored_last_trade_id: Option<u64>,
) -> Option<u64> {
    if has_snapshot || prior_recordings > 0 || execution_log_end > 0 {
        return None;
    }
    stored_last_trade_id.filter(|&last| last > 0)
}

/// Spawn one fully-independent matching thread for a single symbol.
///
/// Each thread creates its own AeronClient connection — this avoids the 3rd
/// publication registration hanging when all symbols share one client.
#[allow(clippy::too_many_arguments)]
/// Most inputs one symbol-thread loop iteration takes before it does its
/// periodic work (snapshot, depth, stats) and polls again.
const MAX_INPUT_BATCH: u32 = 4096;

pub(crate) fn spawn_symbol_thread(
    core_index: usize,
    hosted_symbols: Vec<String>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    symbol: String,
    engine: MatchingEngine,
    tracer: Option<lightning_transport::tracer::ExchangeTracer>,
    uid_map: HashMap<u64, (u64, i32)>,
    leadership: Option<LeadershipHandle>,
    pool: sqlx::PgPool,
    // (recording_id, position) the restored snapshot was taken at; the
    // replay skips everything up to here (T4).
    snap_bound: Option<(i64, i64)>,
    execution_path: Option<PathBuf>,
    // Journal mode: the highest trade id stored in PG for this symbol
    // (read by main before the thread starts: no DB here).
    stored_last_trade_id: Option<u64>,
    // PG-seeded boot: stored orders of this symbol to close with a
    // CANCELED update (crate::boot).
    boot_closes: Vec<crate::boot::BootClose>,
    // PG-seeded boot found this symbol's book crossed: refuse every input.
    halted: bool,
    gate: Arc<crate::catalog::Gate>,
    initialize_pair: bool,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name(format!("match-{}", symbol))
        .spawn(move || {
            let role = std::env::var("MATCHER_ROLE").or_else(|_| std::env::var("MATCHER_EXPERIMENT_ROLE")).ok();
            let slot = match role.as_deref() { Some("a") => Some(0usize), Some("b") => Some(1usize), _ => None };
            let control_dir = std::env::var_os("MATCHER_CONTROL_DIR").map(PathBuf::from);
            let endpoint = slot.is_some().then(|| control::Endpoint::open(
                control_dir.as_ref().unwrap(), role.as_deref().unwrap(), &symbol).expect("matcher control endpoint"));
            // Spawn before pinning the matching thread. Disk writes must use a housekeeping CPU.
            let mut input_wal = std::env::var_os("MATCHER_WAL_DIR").filter(|_| role.as_deref() == Some("primary") || initialize_pair).map(|dir| {
                let history = std::env::var("MATCHER_WAL_HISTORY").expect("WAL history id")
                    .parse().expect("numeric WAL history id");
                let path = std::path::PathBuf::from(dir).join(format!("{orders_stream}.wal",
                    orders_stream = orders_stream_for_symbol(&symbol)));
                wal::InputWal::create(&path, &symbol, history, 1, wal::queue_capacity(), core_index)
                    .unwrap_or_else(|err| panic!("[{symbol}] create input WAL at {}: {err}", path.display()))
            });
            let orders_stream = orders_stream_for_symbol(&symbol);
            let history = std::env::var("MATCHER_WAL_HISTORY").ok().map(|s| s.parse().expect("numeric WAL history id"));
            let wal_dir = std::env::var_os("MATCHER_WAL_DIR").map(PathBuf::from);
            // Unmanaged primary only; a managed pair starts it when the grant is released.
            let mut wal_copy = if role.as_deref() == Some("primary") {
                wal_dir.as_ref().zip(history).and_then(|(dir, h)|
                    wal_publisher::from_env(dir.join(format!("{orders_stream}.wal")), &symbol, h, 0))
            } else { None };
            let mut pair = slot.map(|s| pair_thread::PairThread::spawn(control_dir.clone().unwrap(), wal_dir.clone().unwrap(),
                symbol.clone(), s, orders_stream, history.unwrap(), core_index, gate.clone()).expect("spawn symbol sequencer"));
            pin_current_thread_to_core("ENGINE_MATCH_CORES", core_index, "matching");
            let snapshot_pool_thread = pool; // T4: PG handle for periodic save
            let client = Arc::new(AeronClient::new(&aeron_dir()).expect("AeronClient"));
            let secondary = role.as_deref() == Some("secondary");
            // `MATCHER_PROMOTE=1` on a secondary: follow Redpanda to its end, then become the primary
            // on this machine. The operator sets it only after the old primary is stopped or isolated.
            let promote = secondary && std::env::var("MATCHER_PROMOTE").as_deref() == Ok("1");
            let mut standby = role.as_deref() == Some("standby") || secondary || slot.is_some();
            let mut subscriber = (!standby).then(|| AeronOrderSubscriber::new(client.clone(), &orders_channel(), orders_stream)
                .unwrap_or_else(|e| panic!("[{symbol}] subscriber: {e}")));
            let replica_session_file = wal_dir.as_ref().map(|dir| dir.join(format!("{orders_stream}.session")));
            let replica_session = if standby && slot.is_none() && !secondary { replica_session_file.as_ref().map(|path|
                std::fs::read_to_string(path).expect("read WAL source session").parse().expect("WAL source session"))
            } else { None };
            let mut replica_rx = (standby && slot.is_none() && !secondary).then(|| replica::receiver(&client, -orders_stream, history, replica_session));
            let mut replica_pub = (role.as_deref() == Some("primary")).then(|| client
                .add_exclusive_publication("aeron:ipc", -orders_stream).expect("replica IPC publication"));
            let mut seq = 0u64;
            let mut failed = 0u64;
            let mut proof_at = std::env::var("MATCHER_EXPERIMENT_PROOF_AT").ok().map(|n| n.parse::<u64>().expect("proof position"));
            let response_count = response_stream_count();
            let mut ou_pubs: Vec<AeronOrderUpdatePublisher> = (0..if standby && slot.is_none() && !promote { 0 } else { response_count })
                .map(|desk_id| {
                    let stream = order_update_stream_for_desk(desk_id);
                    AeronOrderUpdatePublisher::new(client.clone(), &order_update_channel(), stream)
                        .unwrap_or_else(|e| {
                            panic!("[{}] ou_pub stream {}: {}", symbol, stream, e)
                        }).for_symbol(&symbol)
                })
                .collect();
            let mut ou_seqs = vec![0_u64; usize::from(response_count)];
            // (close index, stream index) still to publish: built here at
            // boot, only shrunk in place afterwards.
            let mut boot_pending: Vec<(u32, u16)> = (0..boot_closes.len())
                .flat_map(|close| (0..ou_pubs.len()).map(move |stream| (close as u32, stream as u16)))
                .collect();
            let boot_deadline = Instant::now() + BOOT_CLOSE_RETRY;
            let mut trade_pub = (!standby || slot.is_some() || promote).then(||
                AeronTradePublisher::new(client.clone(), &trade_channel(), TRADE_STREAM)
                    .unwrap_or_else(|e| panic!("[{}] trade_pub: {}", symbol, e)));
            let mut md_pub = (!standby || slot.is_some() || promote).then(|| AeronMarketDataPublisher::new(
                client.clone(),
                &depth_channel(),
                DEPTH_STREAM,
                DEPTH50_STREAM,
                LEVEL2_STREAM,
            )
            .unwrap_or_else(|e| panic!("[{}] md_pub: {}", symbol, e)));

            let mut engine = engine;
            // Listed: one of SYMBOLS, which main checks before spawning.
            let rules = SymbolRules::for_symbol(&symbol);
            // Metrics counters resolved ONCE (registry lookup takes a lock);
            // the hot path only calls .inc() (one relaxed atomic add).
            let m_orders = lightning_infra::metrics::counter("engine_orders_total");
            let m_trades = lightning_infra::metrics::counter("engine_trades_total");
            let m_cb_trips =
                lightning_infra::metrics::counter("engine_circuit_breaker_trips_total");
            let m_halted_inputs =
                lightning_infra::metrics::counter("engine_halted_symbol_inputs_total");
            let mut halted_refused: u64 = 0;
            // order_id → participant_id: populated on ACCEPTED, used on CANCEL to route
            // the update back to the correct user even when cancel doesn't carry uid.
            let mut uid_map = uid_map;
            let mut depth_seq: u64 = 0;
            let depth_interval = Duration::from_millis(10);
            let mut last_depth = Instant::now();
            // T4: periodic engine snapshot. SNAPSHOT_INTERVAL_SECS=0 (or no
            // journal) disables it. Uses a current-thread runtime to run
            // the async PG save from this sync engine thread; called at
            // most once per interval so the cost is negligible.
            let snapshot_interval_secs: u64 = std::env::var("SNAPSHOT_INTERVAL_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or_else(|| {
                    if lightning_transport::aeron::journal::archive_config_from_env().is_some() {
                        60
                    } else {
                        0
                    }
                });
            let snapshot_rt = if snapshot_interval_secs > 0 {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .ok()
            } else {
                None
            };
            let mut last_snapshot = Instant::now();
            let sym_bytes_fixed = symbol_bytes(&symbol);

            tracing::info!("[{}] matching thread started", symbol);

            // Burst telemetry: how many msgs per poll-batch + how long the
            // batch took. Logged every 10s so we can tell whether tail p99 is
            // dominated by big bursts (MM 20-quote cancel-replace) or by
            // long per-msg matching, without adding more beacon milestones.
            let mut stats_iters: u64 = 0;
            let mut stats_msgs: u64 = 0;
            let mut stats_burst_max: u32 = 0;
            let mut stats_burst_5: u64 = 0;
            let mut stats_burst_10: u64 = 0;
            let mut stats_burst_20: u64 = 0;
            let mut stats_dur_sum_us: u64 = 0;
            let mut stats_dur_max_us: u64 = 0;
            let mut stats_last = Instant::now();
            // Matching is latency-critical: default to infinite spin so a
            // warm order stream does not wait behind a sleep wake-up. Shared
            // dev hosts can opt into bounded spinning with ENGINE_IDLE_SPINS.
            //
            // ENGINE_IDLE_SPINS=0 or unset means infinite spin. A positive
            // value spins that many idle loops, then backs off (yield, park).
            let mut idle = lightning_infra::idle::Idle::new(
                std::env::var("ENGINE_IDLE_SPINS")
                    .ok()
                    .and_then(|s| s.parse::<u32>().ok())
                    .filter(|spins| *spins > 0)
                    .map(|spins| lightning_infra::idle::BackoffIdleCfg {
                        spins,
                        ..lightning_infra::idle::BackoffIdleCfg::from_env()
                    }),
            );
            // Band width: per-symbol rules value, overridable engine-wide
            // via ENGINE_PRICE_BAND_BPS.
            let price_band_bps = std::env::var("ENGINE_PRICE_BAND_BPS")
                .ok()
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(rules.price_band_bps);
            // Circuit breaker: halt (cancel-only) on extreme intra-window
            // moves. ENGINE_CB_BPS=0 (default) disables.
            let cb_bps = std::env::var("ENGINE_CB_BPS")
                .ok()
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);
            let cb_window_ms = std::env::var("ENGINE_CB_WINDOW_MS")
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(10_000);
            let cb_cooldown_ms = std::env::var("ENGINE_CB_COOLDOWN_MS")
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(60_000);
            let mut breaker =
                CircuitBreaker::new(cb_bps, cb_window_ms * 1_000_000, cb_cooldown_ms * 1_000_000);
            // Per-order / per-participant limits. 0 disables a limit.
            let max_order_lots = std::env::var("ENGINE_MAX_ORDER_LOTS")
                .ok()
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
            let max_order_notional = std::env::var("ENGINE_MAX_ORDER_NOTIONAL")
                .ok()
                .and_then(|s| s.parse::<i128>().ok())
                .unwrap_or(0);
            let max_open_orders = std::env::var("ENGINE_MAX_OPEN_ORDERS_PER_USER")
                .ok()
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);
            tracing::info!(
                "[{}] limits: band_bps={} max_order_lots={} max_order_notional={} max_open_orders={}",
                symbol, price_band_bps, max_order_lots, max_order_notional, max_open_orders,
            );
            // O(1) per-participant resting-order counts, kept in lockstep
            // with uid_map (see open_count_inc/dec).
            let mut open_counts: HashMap<u64, u32> = HashMap::new();
            // Band fallback anchor when the book is empty/one-sided.
            let mut last_trade_ticks: i64 = 0;
            let mut halted = halted;
            let mut dr_source = None;
            let secondary_snapshot_every: u64 = std::env::var("MATCHER_SECONDARY_SNAPSHOT_EVERY").ok()
                .and_then(|v| v.parse().ok()).unwrap_or(1_000_000);
            let mut next_secondary_snapshot = 0u64;
            // Secondary promotion: sequence the feed must reach, and when the topic was last asked.
            let mut promote_goal: Option<u64> = None;
            let mut secondary_feed: Option<std::rc::Rc<std::cell::RefCell<secondary_feed::RedpandaFeed>>> = None;
            let mut dr_store = None;
            if let Some(wal_dir) = std::env::var_os("MATCHER_WAL_DIR").map(PathBuf::from) {
                let history = std::env::var("MATCHER_WAL_HISTORY").expect("WAL history id")
                    .parse().expect("numeric WAL history id");
                let id = dr_snapshot::Identity { symbol: sym_bytes_fixed, history, policy: [
                    rules.price_tick.to_bits(), rules.quantity_step.to_bits(), rules.price_tick_atoms as u64,
                    rules.quantity_step_atoms as u64, rules.min_notional.to_bits(), rules.notional_scale as u64,
                    rules.default_leverage as u64, rules.maintenance_rate_bps as u64, rules.margin_call_rate_bps as u64,
                    rules.price_band_bps as u64, rules.max_position_lots as u64, rules.max_symbol_oi_lots as u64,
                    price_band_bps as u64, breaker.threshold_bps as u64, breaker.window_ns, breaker.cooldown_ns,
                    max_order_lots as u64, max_order_notional as u64, (max_order_notional >> 64) as u64,
                    max_open_orders as u64, response_count as u64,
                ] };
                let origin = wal_dir.join(format!("{orders_stream}.origin"));
                if !standby || initialize_pair {
                    assert!(boot_closes.is_empty(), "resolve pending PG boot closes before starting WAL history");
                    if !standby { for (user, _) in uid_map.values() { open_count_inc(&mut open_counts, *user); } }
                    std::fs::create_dir(&origin).expect("new WAL history must have a fresh origin");
                    dr_snapshot::save(&origin, &id, &dr_snapshot::Snapshot {
                        sequence: 0, book: engine.snapshot_fifo(), routes: uid_map.clone(), outputs: ou_seqs.clone(),
                        depth_seq, last_trade_ticks, halted, window_start: breaker.window_start_ns,
                        window_open: breaker.window_open_ticks, halted_until: breaker.halted_until_ns,
                    }).expect("persist initial state before accepting sequenced inputs");
                    use aeron_wrapper::Pub;
                    use std::io::Write;
                    let save_session = |path: &std::path::Path, session| {
                        let mut file = std::fs::File::create_new(path).expect("create WAL source session");
                        write!(file, "{session}").expect("write WAL source session");
                        file.sync_all().expect("sync WAL source session");
                    };
                    if initialize_pair {
                        assert_eq!(input_wal.take().unwrap().finish().expect("finish initial WAL"), 0);
                    } else {
                        save_session(replica_session_file.as_ref().unwrap(), replica_pub.as_ref().unwrap().session_id());
                    }
                    std::fs::File::open(&wal_dir).and_then(|f| f.sync_all()).expect("sync WAL origin directory");
                }
                if standby {
                    let dir = PathBuf::from(std::env::var_os("MATCHER_DR_DIR").unwrap()).join(&symbol);
                    std::fs::create_dir_all(&dir).expect("create standby snapshot directory");
                    let path = wal_dir.join(format!("{orders_stream}.wal"));
                    let initial = dr_snapshot::latest(&origin, &id).expect("read WAL origin").expect("missing WAL origin");
                    assert_eq!(initial.sequence, 0, "invalid WAL origin sequence");
                    let saved = dr_snapshot::latest(&dir, &id).expect("read standby snapshot").unwrap_or(initial);
                    let mut files = (!secondary).then(|| {
                        let mut reader = wal::WalReader::open_from(&path, &symbol, history, saved.sequence).expect("open standby input WAL");
                        reader.advance_to(saved.sequence).expect("snapshot not covered by WAL");
                        reader
                    });
                    assert_eq!(saved.outputs.len(), ou_seqs.len(), "snapshot output stream count");
                    engine = MatchingEngine::from_fifo(PoolConfig::default(), &saved.book).expect("restore standby book");
                    uid_map = saved.routes;
                    for (user, _) in uid_map.values() { open_count_inc(&mut open_counts, *user); }
                    ou_seqs = saved.outputs;
                    seq = saved.sequence;
                    depth_seq = saved.depth_seq;
                    halted = saved.halted;
                    last_trade_ticks = saved.last_trade_ticks;
                    breaker.window_start_ns = saved.window_start;
                    breaker.window_open_ticks = saved.window_open;
                    breaker.halted_until_ns = saved.halted_until;
                    tracing::info!("[{symbol}] restored standby snapshot at {seq}");
                    next_secondary_snapshot = seq + secondary_snapshot_every;
                    if secondary {
                        // No WAL file and no Aeron here: Redpanda is the only input.
                        let brokers = wal_publisher::brokers_from_env().expect("secondary needs MATCHER_REDPANDA_BROKERS");
                        let start = secondary_feed::load_offset(&dir).expect("read secondary resume offset")
                            .filter(|(at, _)| *at <= saved.sequence).map_or(0, |(_, offset)| offset);
                        let feed = std::rc::Rc::new(std::cell::RefCell::new(secondary_feed::RedpandaFeed::open(
                            brokers, wal_publisher::topic(history, &symbol), format!("matcher-secondary-{symbol}"), start)
                            .expect("open secondary Redpanda input")));
                        let reading = feed.clone();
                        secondary_feed = Some(feed);
                        dr_source = Some(replica::RecoveringInput::remote(Box::new(move || reading.borrow_mut().next()
                            .unwrap_or_else(|error| panic!("secondary input failed: {error}")))
                            as Box<dyn FnMut() -> Option<(u64, u64, InboundMsg)>>));
                    } else {
                        let overlap = wal::WalReader::open_from(&path, &symbol, history, saved.sequence).expect("open WAL overlap cursor");
                        let receive = match slot {
                            Some(s) => replica::managed_receiver(client.clone(), wal_dir.clone(), orders_stream, s, history),
                            None => Box::new(replica_rx.take().unwrap()),
                        };
                        dr_source = Some(replica::RecoveringInput::new(receive, files.take().unwrap(), overlap));
                    }
                    dr_store = Some((dir, id));
                }
            }


            let pending_outputs = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let output_identity = slot.map(|_| {
                let mut sessions = Vec::new();
                for p in &mut ou_pubs { p.require_delivery(pending_outputs.clone()); sessions.push(p.stream_session()); }
                let trade = trade_pub.as_mut().unwrap();
                trade.require_delivery(pending_outputs.clone());
                sessions.push(trade.stream_session());
                control::output_identity(&aeron_dir(), &sessions).expect("identify required output publications")
            });
            let mut execution_log = execution_path.as_ref().map(|path| {
                ExecutionLog::open(path)
                    .unwrap_or_else(|error| panic!("[{symbol}] open execution log: {error}"))
            });
            let replay_end = execution_log.as_ref().map_or(0, ExecutionLog::last_sequence);
            let mut replay_next = 1;
            let mut captured = execution_log.as_ref().map(|_| Vec::new());
            if execution_log.is_some() && replay_end == 0 {
                tracing::info!("[{symbol}] local execution replay complete: 0 commands");
            }

            // ── Input-stream journal (EXCHANGE_ARCHIVE_CONTROL) ──────────
            // Order of operations matters:
            //   1. live subscriber already exists (created above) — frames
            //      arriving during replay wait in its image buffer;
            //   2. list PRIOR recordings (this lifetime's recording does
            //      not exist yet, so we never replay our own empty tail);
            //   3. start recording this lifetime's input;
            //   4. replay the prior recordings through the normal handler
            //      with `live == false` (state rebuilt, nothing published,
            //      response sequences untouched);
            //   5. switch to the live subscriber.
            // All archive control calls run on THIS thread, which drives
            // this client's conductor — per the archive threading contract.
            let journal_cfg =
                lightning_transport::aeron::journal::archive_config_from_env();
            let mut journal_replayer = None;
            let mut journal_pending: std::collections::VecDeque<aeron_wrapper::RecordingSummary> =
                Default::default();
            let mut _journal_recorder = None;
            if let Some(cfg) = &journal_cfg {
                let mut replayer =
                    lightning_transport::aeron::journal::JournalReplayer::connect(&client, cfg)
                        .unwrap_or_else(|e| panic!("[{symbol}] journal connect: {e}"));
                let recordings = replayer
                    .recordings("aeron", orders_stream)
                    .unwrap_or_else(|e| panic!("[{symbol}] journal list: {e}"));
                tracing::info!(
                    "[{}] journal: {} prior recording(s) to replay",
                    symbol,
                    recordings.len()
                );
                if let Some(last) = empty_journal_trade_seed(
                    snap_bound.is_some(),
                    recordings.len(),
                    replay_end,
                    stored_last_trade_id,
                ) {
                    engine.seed_trade_sequence(last);
                    tracing::info!("[{symbol}] journal empty: trade ids continue after stored {last}");
                }
                journal_pending.extend(recordings);
                journal_replayer = Some(replayer);
                _journal_recorder = Some(
                    lightning_transport::aeron::journal::JournalRecorder::start(
                        &client,
                        cfg,
                        &orders_channel(),
                        orders_stream,
                    )
                    .unwrap_or_else(|e| panic!("[{symbol}] journal record: {e}")),
                );
            }
            let journal_replay_stream = orders_stream
                + lightning_transport::aeron::journal::ORDERS_REPLAY_STREAM_OFFSET;
            let mut replay_sub: Option<AeronOrderSubscriber> = None;
            let mut deferred_liquidation = None;

            loop {
                if let (Some(admin), Some(pair)) = (&endpoint, &mut pair) {
                    pair.check_worker().expect("symbol sequencer failed");
                    if stop.load(std::sync::atomic::Ordering::Acquire) {
                        pair.stop_intake(seq).expect("stop sequencer intake");
                    }
                    admin.serve(|req| {
                        use anyhow::{Context, ensure};
                        let backfilled;
                        let req = if req["cmd"] == "backfill" {
                            // Crash takeover: the old writer is gone. Make the WAL file contain everything
                            // this standby already executed, so promotion can resume at exactly `seq`.
                            ensure!(!pair.owns_writer(), "backfill requires standby");
                            let source = dr_source.as_ref().context("backfill requires a standby input source")?;
                            let path = wal_dir.as_ref().context("missing WAL directory")?
                                .join(format!("{}.wal", orders_stream_for_symbol(&symbol)));
                            let report = wal::backfill(&path, &symbol, history.unwrap(), seq, |s| source.recent(s))?;
                            tracing::warn!("[{symbol}] takeover backfill: WAL now ends at {}, appended {} frames from the standby, cut {} bytes of damaged tail",
                                report.last, report.appended, report.discarded_bytes);
                            backfilled = serde_json::json!({"cmd":"status"});
                            &backfilled
                        } else { req };
                        let drained = !pending_outputs.load(std::sync::atomic::Ordering::Relaxed);
                        if req["cmd"] == "snapshot" {
                            ensure!(!pair.owns_writer(), "snapshot requires standby");
                            dr_source.as_mut().unwrap().sync_through(seq)?;
                            let (dir, id) = dr_store.as_ref().unwrap();
                            dr_snapshot::save(dir, id, &dr_snapshot::Snapshot {
                                sequence: seq, book: engine.snapshot_fifo(), routes: uid_map.clone(),
                                outputs: ou_seqs.clone(), depth_seq, last_trade_ticks, halted,
                                window_start: breaker.window_start_ns, window_open: breaker.window_open_ticks,
                                halted_until: breaker.halted_until_ns,
                            })?;
                            if let (Some(wal_dir), Some(covered)) = (&wal_dir, dr_snapshot::oldest_kept(dir, id)?) {
                                let base = wal_dir.join(format!("{}.wal", orders_stream_for_symbol(&symbol)));
                                let removed = wal::trim(&base, wal_publisher::trim_bound(&base, covered))?;
                                if removed > 0 { tracing::info!("[{symbol}] removed {removed} WAL segments covered by snapshot {covered}"); }
                            }
                        }
                        let mut state = pair.command(req, seq, drained, &mut depth_seq)?;
                        state.as_object_mut().unwrap().extend(serde_json::json!({"outputs":ou_seqs,
                            "publications":output_identity, "depth":depth_seq, "pid":std::process::id(),
                            "symbols":hosted_symbols, "stop_receipt_version":1,
                            "version":std::env::var("MATCHER_VERSION").ok()}).as_object().unwrap().clone());
                        Ok(state)
                    });
                }
                if pending_outputs.load(std::sync::atomic::Ordering::Relaxed) {
                    client.do_work();
                    let mut drained = trade_pub.as_mut().unwrap().flush_pending();
                    for stream in &mut ou_pubs { drained &= stream.flush_pending(); }
                    pending_outputs.store(!drained, std::sync::atomic::Ordering::Relaxed);
                    if !drained { continue; }
                }
                // Ask for the topic end at the start and again each time the previous end is reached;
                // promote only when a fresh answer shows nothing beyond what is applied.
                if promote && dr_source.is_some() && promote_goal.is_none_or(|goal| seq >= goal) {
                    let brokers = wal_publisher::brokers_from_env().expect("promotion needs MATCHER_REDPANDA_BROKERS");
                    let topic = wal_publisher::topic(history.unwrap(), &symbol);
                    let end = wal_publisher::topic_end(&brokers, &topic).expect("read the end of the WAL topic").map_or(0, |e| e.1);
                    promote_goal = Some(end);
                    if end <= seq {
                        gate.check_promotion().expect("DR catalog check before promotion");
                        // Everything the old primary published is applied. Stop reading the old topic for good.
                        let epoch = secondary_feed.as_ref().map_or(0, |f| f.borrow().max_epoch()) + 1;
                        let (dir, id) = dr_store.take().expect("promotion needs the snapshot directory");
                        let snapshot = dr_snapshot::Snapshot { sequence: seq, book: engine.snapshot_fifo(), routes: uid_map.clone(),
                            outputs: ou_seqs.clone(), depth_seq, last_trade_ticks, halted, window_start: breaker.window_start_ns,
                            window_open: breaker.window_open_ticks, halted_until: breaker.halted_until_ns };
                        dr_snapshot::save(&dir, &id, &snapshot).expect("save the promotion snapshot");
                        dr_source = None;
                        secondary_feed = None;
                        let base = wal_dir.as_ref().expect("promotion needs MATCHER_WAL_DIR").join(format!("{orders_stream}.wal"));
                        input_wal = Some(wal::InputWal::create(&base, &symbol, history.unwrap(), seq + 1, wal::queue_capacity(), core_index)
                            .unwrap_or_else(|err| panic!("[{symbol}] create the promoted WAL at {}: {err}", base.display())));
                        replica_pub = Some(client.add_exclusive_publication("aeron:ipc", -orders_stream).expect("replica IPC publication"));
                        subscriber = Some(AeronOrderSubscriber::new(client.clone(), &orders_channel(), orders_stream)
                            .unwrap_or_else(|e| panic!("[{symbol}] subscriber: {e}")));
                        wal_copy = wal_publisher::from_env(base, &symbol, history.unwrap(), epoch);
                        standby = false;
                        promote_goal = None;
                        tracing::warn!("[{symbol}] PROMOTED to primary at sequence {seq}, epoch {epoch}; accepting orders");
                    }
                }
                // A secondary has nothing else to restart from, so it snapshots on its own schedule.
                if let (Some(feed), Some((dir, id))) = (&secondary_feed, &dr_store) {
                    if seq >= next_secondary_snapshot {
                        let snapshot = dr_snapshot::Snapshot { sequence: seq, book: engine.snapshot_fifo(), routes: uid_map.clone(),
                            outputs: ou_seqs.clone(), depth_seq, last_trade_ticks, halted, window_start: breaker.window_start_ns,
                            window_open: breaker.window_open_ticks, halted_until: breaker.halted_until_ns };
                        dr_snapshot::save(dir, id, &snapshot).expect("save secondary snapshot");
                        if let Some(offset) = feed.borrow().offset_for(seq) {
                            secondary_feed::save_offset(dir, seq, offset).expect("save secondary resume offset");
                        }
                        next_secondary_snapshot = seq + secondary_snapshot_every;
                    }
                }
                if dr_store.is_some() && stop.load(std::sync::atomic::Ordering::Acquire)
                    && pair.as_mut().is_none_or(|p| p.finish_if_drained(seq, true).expect("finish sequencer WAL")) {
                    let (dir, id) = dr_store.as_ref().unwrap();
                    dr_source.as_mut().unwrap().sync_through(seq).expect("sync WAL through standby snapshot");
                    let snapshot = dr_snapshot::Snapshot { sequence: seq, book: engine.snapshot_fifo(),
                        routes: uid_map, outputs: ou_seqs, depth_seq, last_trade_ticks, halted,
                        window_start: breaker.window_start_ns, window_open: breaker.window_open_ticks,
                        halted_until: breaker.halted_until_ns };
                    dr_snapshot::save(dir, id, &snapshot).expect("save standby shutdown snapshot");
                    if let Some(feed) = &secondary_feed {
                        if let Some(offset) = feed.borrow().offset_for(seq) {
                            secondary_feed::save_offset(dir, seq, offset).expect("save secondary resume offset");
                        }
                    }
                    tracing::info!("[{symbol}] persisted standby snapshot at {seq}");
                    return;
                }
                if input_wal.is_some() && stop.load(std::sync::atomic::Ordering::Acquire)
                    && deferred_liquidation.is_none()
                    && !subscriber.as_ref().is_some_and(|sub| sub.has_pending()) {
                    let last = input_wal.take().unwrap().finish().expect("drain and sync input WAL");
                    if let Some(copy) = wal_copy.take() { copy.shutdown(); }
                    assert_eq!(last, seq, "WAL shutdown endpoint");
                    return;
                }
                // Journal replay phase: start the next pending recording.
                if replay_sub.is_none() {
                    if let Some(rec) = journal_pending.pop_front() {
                        let replayer = journal_replayer.as_mut().expect("replayer");
                        // T4 snapshot bound: the restored book already
                        // reflects everything up to (snap_rec, snap_pos).
                        // Skip recordings older than the snapshot's; for
                        // the snapshot's own recording, replay only the
                        // tail from snap_pos (replay_from); newer
                        // recordings replay in full (below).
                        if snap_bound.is_some_and(|(snap_rec, _)| rec.recording_id < snap_rec) {
                            continue; // fully reflected in the snapshot
                        }
                        // Hand-off boundary: if this recording's session is
                        // STILL ACTIVE, the live subscription also receives
                        // its frames from the image's join position onward.
                        // Replay — full or snapshot-bounded tail — must stop
                        // AT the join position: replaying to max-recorded
                        // would apply the overlap twice (caught by the Gate-2
                        // engine chaos drill for the full replay, and by the
                        // snapshot drill for the tail: a command sent during
                        // the boot executed silently in the replay and again
                        // live). Wait for the session's image to join so the
                        // boundary is known; on timeout (publication vanished
                        // since listing) fall back to max-recorded — nothing
                        // live overlaps a dead publication.
                        let upper = if rec.stopped_at_ms().is_none() {
                            let deadline =
                                std::time::Instant::now() + std::time::Duration::from_secs(5);
                            let mut join = None;
                            while join.is_none() && std::time::Instant::now() < deadline {
                                client.do_work();
                                join = subscriber.as_ref().unwrap()
                                    .image_joins()
                                    .into_iter()
                                    .find(|(s, _)| *s == rec.session_id)
                                    .map(|(_, pos)| pos);
                                if join.is_none() {
                                    std::thread::sleep(std::time::Duration::from_millis(10));
                                }
                            }
                            if join.is_none() {
                                tracing::warn!(
                                    "[{}] journal: active recording {} session {} never joined live — full replay",
                                    symbol, rec.recording_id, rec.session_id
                                );
                            }
                            join
                        } else {
                            None
                        };
                        if let Some((snap_rec, snap_pos)) = snap_bound
                            && rec.recording_id == snap_rec
                        {
                            // The snapshot holds every frame of this session
                            // up to snap_pos. When the live join is before
                            // it, the live image re-delivers [join, snap_pos):
                            // drop those, nothing is replayed.
                            subscriber.as_ref().unwrap().skip_through(rec.session_id, snap_pos);
                            match replayer.replay_from(
                                &rec, snap_pos, upper, &orders_channel(), journal_replay_stream,
                            ) {
                                Ok(Some(r)) => {
                                    tracing::info!(
                                        "[{}] journal: snapshot-bounded replay of recording {} from pos {} to {} (live join {:?})",
                                        symbol, r.recording_id, snap_pos, r.bounded_to, upper
                                    );
                                    replay_sub = Some(
                                        AeronOrderSubscriber::new_for_replay(
                                            client.clone(),
                                            &orders_channel(),
                                            journal_replay_stream,
                                        )
                                        .unwrap_or_else(|e| panic!("[{symbol}] replay sub: {e}")),
                                    );
                                }
                                Ok(None) => tracing::info!(
                                    "[{}] journal: nothing to replay past snapshot pos {} (live join {:?})",
                                    symbol, snap_pos, upper
                                ),
                                Err(e) => panic!("[{symbol}] snapshot-bounded replay: {e}"),
                            }
                            continue;
                        }
                        match replayer.replay_bounded_to(
                            &rec,
                            upper,
                            &orders_channel(),
                            journal_replay_stream,
                        ) {
                            Ok(Some(r)) => {
                                tracing::info!(
                                    "[{}] journal: replaying recording {} ({} bytes)",
                                    symbol, r.recording_id, r.bounded_to
                                );
                                replay_sub = Some(
                                    AeronOrderSubscriber::new_for_replay(
                                        client.clone(),
                                        &orders_channel(),
                                        journal_replay_stream,
                                    )
                                    .unwrap_or_else(|e| {
                                        panic!("[{symbol}] journal replay sub: {e}")
                                    }),
                                );
                            }
                            Ok(None) => continue, // empty recording
                            Err(e) => panic!("[{symbol}] journal replay: {e}"),
                        }
                    }
                }
                // Publishing requires: replay finished AND (no election
                // configured OR we are the leader). A standby keeps
                // applying input silently until it wins the lease.
                let leader_epoch = match &leadership {
                    None => Some(0),
                    Some(h) => h.current_epoch(),
                };
                let live = (!standby || pair.as_ref().is_some_and(|p| p.owns_writer())) && replay_sub.is_none()
                    && journal_pending.is_empty()
                    && leader_epoch.is_some();
                // Boot closes: every response stream (the engine cannot
                // know which OMS shard owns the user; a shard drops updates
                // for users it does not own). A refused publish is retried
                // on later loops until BOOT_CLOSE_RETRY after the thread
                // started, without blocking input.
                if !boot_pending.is_empty() {
                    if Instant::now() >= boot_deadline {
                        // One line per stream with its count (runs once).
                        for stream in 0..ou_pubs.len() {
                            let left = boot_pending.iter().filter(|&&(_, s)| usize::from(s) == stream).count();
                            if left > 0 {
                                tracing::warn!(
                                    "[{}] {} of {} boot close(s) not published on stream {} after {:?} (no OMS subscribed there, or not leader); a later OMS is to catch up from the future Redpanda copy",
                                    symbol, left, boot_closes.len(), order_update_stream_for_desk(stream as u16), BOOT_CLOSE_RETRY
                                );
                            }
                        }
                        boot_pending.clear();
                    } else if live {
                        let (epoch, ts) = (leader_epoch.unwrap_or(0), now_ns());
                        boot_pending.retain(|&(close, stream)| {
                            !publish_boot_close(&mut ou_pubs, &mut ou_seqs, stream as usize, &boot_closes[close as usize], epoch, ts)
                        });
                        if boot_pending.is_empty() {
                            tracing::info!("[{}] {} stored order close(s) published on every stream", symbol, boot_closes.len());
                        }
                    }
                }

                // Only the subscriber needs do_work() — it processes the incoming IPC ring.
                // IPC publishers write directly to mapped memory; no do_work() needed.
                match replay_sub.as_mut() {
                    Some(rs) => rs.do_work(),
                    None => {
                        client.do_work();
                        // Answers Aeron could not take wait here, in order; nothing spins for them.
                        for stream in &mut ou_pubs { stream.flush_backlog(); }
                        if let Some(trade) = trade_pub.as_mut() { trade.flush_backlog(); }
                    }
                }

                let batch_start = Instant::now();
                let mut batch_count: u32 = 0;
                loop {
                    // Bounded batch: under input that never pauses the
                    // drain would never end, and the periodic work below
                    // (snapshots, depth, stats, boot-close retries) would
                    // never run. The batch ends only once the inbound ring
                    // is empty (at most one poll's fragments later), so
                    // every frame delivered so far is applied and a
                    // snapshot after the batch can be tagged.
                    if batch_count >= MAX_INPUT_BATCH
                        && !match replay_sub.as_ref() {
                            Some(rs) => rs.has_pending(),
                            None => subscriber.as_ref().is_some_and(|sub| sub.has_pending()),
                        }
                    {
                        break;
                    }
                    if let Some(wal) = &mut input_wal {
                        if stop.load(std::sync::atomic::Ordering::Relaxed)
                            && deferred_liquidation.is_none()
                            && !subscriber.as_ref().is_some_and(|sub| sub.has_pending()) { break; }
                        if !wal.has_capacity().expect("input WAL writer failed") { break; }
                    }
                    let recovered = if replay_next <= replay_end {
                        Some(execution_log.as_mut().unwrap().read(replay_next).unwrap_or_else(|error| {
                            panic!("[{symbol}] read execution {replay_next}: {error}")
                        }))
                    } else {
                        None
                    };
                    let (msg, recovered_time) = if let Some(record) = recovered.as_ref() {
                        let (timestamp, msg) = execution_journal::decode_command(record)
                            .unwrap_or_else(|| panic!("[{symbol}] invalid recorded input {replay_next}"));
                        (msg, Some(timestamp))
                    } else if let Some(source) = &mut dr_source {
                        let input = if let Some(owner) = pair.as_mut().filter(|p| p.owns_writer()) {
                            owner.poll(seq).expect("receive local sequenced input")
                        } else { source.poll(seq).expect("recover sequenced input") };
                        let Some((next, ts, msg)) = input else { break };
                        seq = next;
                        (msg, Some(ts))
                    } else if let Some(rx) = &mut replica_rx {
                        let Some((next, ts, msg)) = rx() else { break };
                        assert!(replica::is_next(seq, next), "[{symbol}] replica gap: after {seq} received {next}");
                        seq = next;
                        (msg, Some(ts))
                    } else {
                        let msg = deferred_liquidation.take().or_else(|| match replay_sub.as_mut() {
                            Some(rs) => rs.poll(),
                            None => subscriber.as_mut().unwrap().poll(),
                        });
                        let Some(msg) = msg else { break };
                        if let InboundMsg::NewOrder(req) = &msg {
                            lightning_transport::trace::record(
                                lightning_transport::trace::MS_ENG_ORDER_RECV,
                                req.trace_id(),
                            );
                        }
                        (msg, None)
                    };
                    let timestamp = recovered_time.unwrap_or_else(now_ns);
                    // Hold a forced IOC at input head and let the WAL drain.
                    // Other commands get the usual unsequenced overload refusal.
                    if recovered_time.is_none() && input_wal.as_ref().is_some_and(|wal| wal.ring_full()) {
                        if matches!(&msg, InboundMsg::NewOrder(order) if order.is_liquidation_ioc()) {
                            deferred_liquidation = Some(msg);
                            break;
                        }
                        let (stream, reply) = publish::overload_reply(&msg, timestamp);
                        let idx = response_stream_index(stream, ou_pubs.len());
                        if let Some(p) = ou_pubs.get_mut(idx) { p.try_publish(&reply); }
                        continue;
                    }
                    let mut msg = msg;
                    if recovered_time.is_none() && replay_sub.is_none()
                        && let InboundMsg::NewOrder(req) = &mut msg {
                        gate.mark_order(req);
                    }
                    if let Some(p) = &replica_pub {
                        seq += 1;
                        let frame = wal::Frame::new(seq, timestamp, &msg);
                        if let Some(wal) = &mut input_wal {
                            wal.append_frame(seq, frame).expect("reserved input WAL slot");
                        }
                        if !replica::send(p, history.unwrap_or(0), &frame) {
                            failed += 1;
                            if failed == 1 { tracing::error!("[{symbol}] first replica publication failure at {seq}"); }
                        }
                    }
                    let live = live && recovered.is_none();
                    let encoded = if let Some(log) = execution_log.as_mut() {
                        let Some((id, command)) = execution_journal::encode_command(&msg, timestamp) else {
                            tracing::warn!("[{symbol}] invalid execution command identifier");
                            continue;
                        };
                        if recovered.is_none() {
                            if let Some(seq) = log.sequence_for(id) {
                                let original = log.read(seq).expect("verified execution record");
                                if original.command[8..] == command[8..] {
                                    tracing::debug!("[{symbol}] duplicate command {id}, original execution {seq}");
                                } else {
                                    tracing::warn!("[{symbol}] conflicting command ID {id}");
                                }
                                continue;
                            }
                        }
                        Some((id, command))
                    } else {
                        None
                    };
                    batch_count += 1;
                    // Refresh Aeron client heartbeat every 256 msgs so a
                    // big burst (e.g. MM cancel-replace × 40 quotes × N
                    // re-quotes) can't keep the matching thread inside
                    // this loop for >10 s — which kills the AeronClient
                    // conductor (we measured 245 K-msg batches → 18 s
                    // process time → "service interval exceeded").
                    // do_work() is a cheap pointer + counter update on
                    // the conductor heartbeat; ~50 ns when nothing to do.
                    if batch_count & 0xff == 0 {
                        client.do_work();
                    }
                    // Trace id of a live new order (0 for replays and cancels).
                    let command_trace = match &msg {
                        InboundMsg::NewOrder(req) if recovered_time.is_none() => req.trace_id(),
                        _ => 0,
                    };
                    let detailed = command_trace != 0 && lightning_transport::trace::order_timings();
                    let mut update_trace = UpdateTrace::new(if detailed { command_trace } else { 0 });
                    'command: {
                    if halted {
                        // Crossed book at boot: no input touches the book.
                        // A new order is refused like one for a halted
                        // instrument; a cancel is ignored.
                        if live {
                            m_halted_inputs.inc();
                        }
                        // This symbol's own count (the metric is shared by
                        // all symbols and frozen on a standby).
                        halted_refused += 1;
                        if halted_refused == 1 || halted_refused % 10_000 == 0 {
                            tracing::warn!("[{}] halted (crossed book at boot): input refused (total {})", symbol, halted_refused);
                        }
                        if let Some((stream_id, reply)) = halted_reply(&msg, timestamp) {
                            publish_order_update(
                                &mut ou_pubs,
                                &mut ou_seqs,
                                stream_id,
                                &reply,
                                live,
                                leader_epoch.unwrap_or(0),
                                &mut captured,
                                &mut update_trace,
                            );
                        }
                        break 'command;
                    }
                    match msg {
                        InboundMsg::NewOrder(req) => {
                            if live {
                                m_orders.inc();
                            }
                            let req_symbol = symbol_from_bytes(&req.symbol);
                            let response_stream_id = req.response_stream_id;
                            if req_symbol != symbol {
                                let client_order_id = req.client_order_id;
                                let participant_id = req.participant_id;
                                tracing::warn!(
                                    "[{}] rejecting order {} for mismatched symbol {}",
                                    symbol,
                                    client_order_id,
                                    req_symbol,
                                );
                                publish_order_update(
                                    &mut ou_pubs,
                                    &mut ou_seqs,
                                    response_stream_id,
                                    &OrderUpdateMsg::rejected(
                                        client_order_id,
                                        participant_id,
                                        OrderReason::EngineSymbolMismatch,
                                        timestamp,
                                    ),
                                    live,
                                    leader_epoch.unwrap_or(0),
                                    &mut captured,
                                    &mut update_trace,
                                );
                                break 'command;
                            }
                            // if let Some(ref t) = tracer {
                            //     t.record_sym(MS_AERON_ORDER_RECV, req.client_order_id, &req.symbol);
                            // }
                            let ts = timestamp;
                            // Unknown side / TIF codes are rejected, never defaulted.
                            let (side, tif) = match decode_new_order(&req) {
                                Ok(decoded) => decoded,
                                Err(reason) => {
                                    publish_order_update(
                                        &mut ou_pubs,
                                        &mut ou_seqs,
                                        response_stream_id,
                                        &OrderUpdateMsg::rejected(
                                            req.client_order_id,
                                            req.participant_id,
                                            reason,
                                            ts,
                                        ),
                                        live,
                                        leader_epoch.unwrap_or(0),
                                        &mut captured,
                                        &mut update_trace,
                                    );
                                    break 'command;
                                }
                            };
                            let quantity_lots = req.quantity_lots;
                            if quantity_lots <= 0 {
                                publish_order_update(
                                    &mut ou_pubs,
                                    &mut ou_seqs,
                                    response_stream_id,
                                    &OrderUpdateMsg::rejected(
                                        req.client_order_id,
                                        req.participant_id,
                                        OrderReason::InvalidQuantity,
                                        ts,
                                    ),
                                    live,
                                    leader_epoch.unwrap_or(0),
                                    &mut captured,
                                    &mut update_trace,
                                );
                                break 'command;
                            }
                            if breaker.is_halted(ts) {
                                // Cancel-only mode: reject new orders during
                                // the cooldown; cancels are handled below.
                                publish_order_update(
                                    &mut ou_pubs,
                                    &mut ou_seqs,
                                    response_stream_id,
                                    &OrderUpdateMsg::rejected(
                                        req.client_order_id,
                                        req.participant_id,
                                        OrderReason::CircuitBreaker,
                                        ts,
                                    ),
                                    live,
                                    leader_epoch.unwrap_or(0),
                                    &mut captured,
                                    &mut update_trace,
                                );
                                break 'command;
                            }
                            if outside_price_band(
                                &engine,
                                side,
                                req.price_ticks,
                                price_band_bps,
                                last_trade_ticks,
                            ) {
                                publish_order_update(
                                    &mut ou_pubs,
                                    &mut ou_seqs,
                                    response_stream_id,
                                    &OrderUpdateMsg::rejected(
                                        req.client_order_id,
                                        req.participant_id,
                                        OrderReason::PriceOutOfBand,
                                        ts,
                                    ),
                                    live,
                                    leader_epoch.unwrap_or(0),
                                    &mut captured,
                                    &mut update_trace,
                                );
                                break 'command;
                            }
                            // reject_reason 6 (was realtime STP) is retired:
                            // self-trade handling moved to offline compliance
                            // surveillance over trade metadata.
                            if exceeds_order_limits(
                                req.price_ticks,
                                quantity_lots,
                                max_order_lots,
                                max_order_notional,
                            ) {
                                publish_order_update(
                                    &mut ou_pubs,
                                    &mut ou_seqs,
                                    response_stream_id,
                                    &OrderUpdateMsg::rejected(
                                        req.client_order_id,
                                        req.participant_id,
                                        OrderReason::AboveMaxOrderQty,
                                        ts,
                                    ),
                                    live,
                                    leader_epoch.unwrap_or(0),
                                    &mut captured,
                                    &mut update_trace,
                                );
                                break 'command;
                            }
                            let participant_id: u64 = req.participant_id;
                            if max_open_orders > 0
                                && participant_id != 0
                                && open_counts
                                    .get(&participant_id)
                                    .is_some_and(|&c| c >= max_open_orders)
                            {
                                publish_order_update(
                                    &mut ou_pubs,
                                    &mut ou_seqs,
                                    response_stream_id,
                                    &OrderUpdateMsg::rejected(
                                        req.client_order_id,
                                        req.participant_id,
                                        OrderReason::TooManyOpenOrders,
                                        ts,
                                    ),
                                    live,
                                    leader_epoch.unwrap_or(0),
                                    &mut captured,
                                    &mut update_trace,
                                );
                                break 'command;
                            }
                            let order = if req.price_ticks == 0 {
                                Order::new_market(req.client_order_id, side, quantity_lots, ts)
                            } else {
                                Order::new(
                                    req.client_order_id,
                                    side,
                                    req.price_ticks,
                                    quantity_lots,
                                    tif,
                                    ts,
                                )
                            };

                            let placed = engine.place_order(order);
                            lightning_transport::trace::record(
                                lightning_transport::trace::MS_ENG_MATCHED,
                                command_trace,
                            );
                            match placed {
                                Err(e) => {
                                    tracing::warn!("[{}] place_order failed: {:?}", symbol, e);
                                    // if let Some(ref t) = tracer {
                                    //     t.record_sym(
                                    //         MS_MATCHING_DONE,
                                    //         req.client_order_id,
                                    //         &req.symbol,
                                    //     );
                                    // }
                                    publish_order_update(
                                        &mut ou_pubs,
                                        &mut ou_seqs,
                                        response_stream_id,
                                        &OrderUpdateMsg::rejected(
                                            req.client_order_id,
                                            req.participant_id,
                                            engine_error_reason(&e),
                                            ts,
                                        ),
                                    live,
                                    leader_epoch.unwrap_or(0),
                                    &mut captured,
                                    &mut update_trace,
                                );
                                    // if let Some(ref t) = tracer {
                                    //     t.record_sym(
                                    //         MS_AERON_UPDATE_SEND,
                                    //         req.client_order_id,
                                    //         &req.symbol,
                                    //     );
                                    // }
                                }
                                Ok(result) => {
                                    // if let Some(ref t) = tracer {
                                    //     t.record_sym(
                                    //         MS_MATCHING_DONE,
                                    //         req.client_order_id,
                                    //         &req.symbol,
                                    //     );
                                    // }
                                    let last_price = result
                                        .fills
                                        .last()
                                        .map(|f| rules.ticks_to_price(f.1))
                                        .unwrap_or_else(|| rules.ticks_to_price(req.price_ticks));
                                    let filled_qty = rules.lots_to_quantity(result.filled_lots);
                                    let total_qty = rules.lots_to_quantity(req.quantity_lots);
                                    let update = match result.status {
                                        OrderStatus::Open => {
                                            if uid_map
                                                .insert(
                                                    result.order_id,
                                                    (req.participant_id, response_stream_id),
                                                )
                                                .is_none()
                                            {
                                                open_count_inc(
                                                    &mut open_counts,
                                                    req.participant_id,
                                                );
                                            }
                                            OrderUpdateMsg::accepted(
                                                result.order_id,
                                                req.client_order_id,
                                                req.participant_id,
                                                ts,
                                            )
                                        }
                                        OrderStatus::Filled => {
                                            if let Some((pid, _)) =
                                                uid_map.remove(&result.order_id)
                                            {
                                                open_count_dec(&mut open_counts, pid);
                                            }
                                            OrderUpdateMsg::filled(
                                                result.order_id,
                                                req.client_order_id,
                                                req.participant_id,
                                                last_price,
                                                filled_qty,
                                                ts,
                                            )
                                        }
                                        OrderStatus::PartiallyFilled => {
                                            // GTC partials remain live and need cancel routing.
                                            if uid_map
                                                .insert(
                                                    result.order_id,
                                                    (req.participant_id, response_stream_id),
                                                )
                                                .is_none()
                                            {
                                                open_count_inc(
                                                    &mut open_counts,
                                                    req.participant_id,
                                                );
                                            }
                                            OrderUpdateMsg::partial_fill(
                                                result.order_id,
                                                req.client_order_id,
                                                req.participant_id,
                                                last_price,
                                                filled_qty,
                                                total_qty - filled_qty,
                                                ts,
                                            )
                                        }
                                        // IOC / market partial: the remainder was dropped.
                                        // Encode remaining=0 so the desk can apply the fill
                                        // and then release the residual margin.
                                        OrderStatus::Canceled if result.filled_lots > 0 => {
                                            OrderUpdateMsg::partial_fill(
                                                result.order_id,
                                                req.client_order_id,
                                                req.participant_id,
                                                last_price,
                                                filled_qty,
                                                0.0,
                                                ts,
                                            )
                                        }
                                        // Zero-fill IOC / market / FOK / PostOnly. The engine
                                        // never reports Rejected / Pending / Untriggered.
                                        OrderStatus::Canceled
                                        | OrderStatus::Rejected
                                        | OrderStatus::Pending
                                        | OrderStatus::Untriggered => OrderUpdateMsg::rejected(
                                            req.client_order_id,
                                            req.participant_id,
                                            {
                                                // matching-core gives every Canceled a reason
                                                // (ioc_remainder / fok_not_filled /
                                                // post_only_would_take).
                                                debug_assert!(result.reason.is_some());
                                                result.reason.unwrap_or(OrderReason::IocRemainder)
                                            },
                                            ts,
                                        ),
                                    };
                                    // Publish trades before the terminal order update so desk can
                                    // settle while runtime order metadata is still live.
                                    for (i, &(maker_order_id, fill_price_ticks, fill_qty_lots)) in
                                        result.fills.iter().enumerate()
                                    {
                                        // The engine's snapshotted trade sequence: unique and
                                        // gap-free per symbol across restore and replay.
                                        let trade_id = result.first_trade_id + i as u64;
                                        if live {
                                            m_trades.inc();
                                        }
                                        last_trade_ticks = fill_price_ticks;
                                        if breaker.on_trade(ts, fill_price_ticks) {
                                            if live {
                                                m_cb_trips.inc();
                                            }
                                            tracing::warn!(
                                                "[{}] CIRCUIT BREAKER tripped at {} ticks — cancel-only for {}ms",
                                                symbol, fill_price_ticks, cb_cooldown_ms,
                                            );
                                        }
                                        let fill_price = rules.ticks_to_price(fill_price_ticks);
                                        let fill_qty = rules.lots_to_quantity(fill_qty_lots);
                                        let trade = TradeNotification {
                                            sequence: trade_id,
                                            taker_order_id: req.client_order_id,
                                            maker_order_id,
                                            price: fill_price,
                                            quantity: fill_qty,
                                            side: side_to_wire(side),
                                            _pad: [0; 7],
                                            symbol: sym_bytes_fixed,
                                        };
                                        publish_order_update(
                                            &mut ou_pubs, &mut ou_seqs, response_stream_id,
                                            &OrderUpdateMsg::taker_execution(
                                                req.client_order_id, maker_order_id, req.participant_id,
                                                fill_price, fill_qty, ts, trade_id,
                                            ), live, leader_epoch.unwrap_or(0),
                                    &mut captured,
                                    &mut update_trace,
                                        );
                                        if let Some(events) = &mut captured {
                                            events.push(ExecutionEvent::Trade(trade));
                                        } else if live {
                                            let _ = trade_pub.as_mut().unwrap().publish(&trade);
                                        }
                                        // GC routing metadata for makers this fill fully
                                        // consumed (the engine has already evicted them).
                                        // O(1) per fill; also fixes uid_map growing
                                        // unboundedly with filled maker entries.
                                        if !engine.contains_order(maker_order_id)
                                            && let Some((pid, _)) = uid_map.remove(&maker_order_id)
                                        {
                                            open_count_dec(&mut open_counts, pid);
                                        }
                                    }
                                    publish_order_update(
                                        &mut ou_pubs,
                                        &mut ou_seqs,
                                        response_stream_id,
                                        &update,
                                    live,
                                    leader_epoch.unwrap_or(0),
                                    &mut captured,
                                    &mut update_trace,
                                );
                                    // if let Some(ref t) = tracer {
                                    //     t.record_sym(
                                    //         MS_AERON_UPDATE_SEND,
                                    //         req.client_order_id,
                                    //         &req.symbol,
                                    //     );
                                    // }
                                }
                            }
                        }

                        InboundMsg::CancelOrder(req) => {
                            let ts = timestamp;
                            let cancel_oid: u64 = req.order_id;
                            let request_stream_id = req.response_stream_id;
                            if req.participant_id != 0
                                && uid_map.get(&cancel_oid).is_some_and(|(owner, _)| *owner != req.participant_id)
                            {
                                tracing::warn!("[{symbol}] rejected cancel from a non-owner");
                                break 'command;
                            }
                            match engine.cancel_order(cancel_oid) {
                                Ok(res) => {
                                    // Prefer uid_map; fall back to participant_id in the request
                                    // (covers ghost orders never inserted into uid_map).
                                    let removed = uid_map.remove(&cancel_oid);
                                    if let Some((pid, _)) = removed {
                                        open_count_dec(&mut open_counts, pid);
                                    }
                                    let (participant_id, response_stream_id) =
                                        cancel_reply_route(removed, req.participant_id, request_stream_id);
                                    publish_order_update(
                                        &mut ou_pubs,
                                        &mut ou_seqs,
                                        response_stream_id,
                                        &OrderUpdateMsg::cancelled(
                                            req.order_id,
                                            0,
                                            participant_id,
                                            rules.lots_to_quantity(res.cancelled_quantity),
                                            ts,
                                        ),
                                    live,
                                    leader_epoch.unwrap_or(0),
                                    &mut captured,
                                    &mut update_trace,
                                );
                                }
                                Err(_) => {
                                    // Order not in this engine (wrong symbol or already gone).
                                    // Send CANCELED with qty=0 so the caller can unblock.
                                    // Use participant_id from the request — uid_map won't have it.
                                    let participant_id = req.participant_id;
                                    if participant_id != 0 {
                                        publish_order_update(
                                            &mut ou_pubs,
                                            &mut ou_seqs,
                                            request_stream_id,
                                            &OrderUpdateMsg::cancelled(
                                                req.order_id,
                                                0,
                                                participant_id,
                                                0.0,
                                                ts,
                                            ),
                                    live,
                                    leader_epoch.unwrap_or(0),
                                    &mut captured,
                                    &mut update_trace,
                                );
                                    }
                                }
                            }
                        }
                    } }
                    if let Some((id, command)) = encoded {
                        let events = captured.as_mut().unwrap();
                        let bodies: Vec<_> = events.iter().map(ExecutionEvent::encode).collect();
                        if let Some(record) = recovered {
                            assert!(
                                crate::execution_journal::replay_matches(&record.events, &bodies),
                                "[{symbol}] execution replay diverged at {replay_next}: recorded {:?}, replayed {:?}",
                                record.events, bodies,
                            );
                            replay_next += 1;
                            if replay_next > replay_end {
                                tracing::info!("[{symbol}] local execution replay complete: {replay_end} commands");
                            }
                        } else {
                            let buffer: Vec<_> = bodies.iter().map(|(stream, body)| (*stream, body.as_slice())).collect();
                            execution_log.as_mut().unwrap().commit(id, &command, &buffer)
                                .unwrap_or_else(|error| panic!("[{symbol}] execution commit: {error}"));
                            for output in events.iter() {
                                output.publish(&mut ou_pubs, trade_pub.as_mut().unwrap(), &mut update_trace)
                                    .unwrap_or_else(|error| panic!("[{symbol}] committed execution publication: {error:?}"));
                            }
                        }
                        events.clear();
                    }
                    if !detailed {
                        lightning_transport::trace::record(
                            lightning_transport::trace::MS_ENG_UPDATE_SENT,
                            command_trace,
                        );
                    }

                    if pending_outputs.load(std::sync::atomic::Ordering::Relaxed) { break; }
                }

                if proof_at == Some(seq) && batch_count == 0 {
                    use std::hash::{DefaultHasher, Hash, Hasher};
                    let mut digest = DefaultHasher::new();
                    let book = engine.snapshot_resting();
                    lightning_matching_core::recovery::engine_snapshot::serialize(&book).hash(&mut digest);
                    for order in &book.orders { uid_map.get(&order.id).hash(&mut digest); }
                    let mut counts: Vec<_> = open_counts.iter().collect();
                    counts.sort_unstable_by_key(|(owner, _)| *owner);
                    counts.hash(&mut digest);
                    (last_trade_ticks, halted, breaker.window_start_ns, breaker.window_open_ticks,
                        breaker.halted_until_ns, &ou_seqs).hash(&mut digest);
                    let failed = pair.as_ref().map_or(failed, |p| p.failures());
                    tracing::info!("replica-proof symbol={symbol} seq={seq} failed={failed} trades={} book={} digest={:016x}",
                        book.trade_sequence, book.orders.len(), digest.finish());
                    proof_at = None;
                }
                // Journal replay end detection: the bounded replay closes
                // its image at the configured length — image-close plus a
                // drained ring is the exact completion signal.
                if let Some(rs) = &replay_sub {
                    if batch_count == 0 && rs.replay_image_closed() {
                        replay_sub = None;
                        if journal_pending.is_empty() {
                            tracing::info!(
                                "[{}] journal: replay complete — switching to live input",
                                symbol
                            );
                        }
                        continue;
                    }
                }

                // Burst telemetry: only count non-empty batches so the avg
                // reflects real work, not idle spin loops.
                if batch_count > 0 {
                    let dur_us = batch_start.elapsed().as_micros() as u64;
                    stats_iters += 1;
                    stats_msgs += batch_count as u64;
                    if batch_count > stats_burst_max { stats_burst_max = batch_count; }
                    if batch_count >= 5 { stats_burst_5 += 1; }
                    if batch_count >= 10 { stats_burst_10 += 1; }
                    if batch_count >= 20 { stats_burst_20 += 1; }
                    stats_dur_sum_us += dur_us;
                    if dur_us > stats_dur_max_us { stats_dur_max_us = dur_us; }
                }
                if stats_last.elapsed() >= Duration::from_secs(10) {
                    if stats_iters > 0 {
                        let dur_avg = stats_dur_sum_us / stats_iters;
                        let msgs_per_iter = stats_msgs as f64 / stats_iters as f64;
                        tracing::info!(
                            "[{}] burst stats (10s): iters={} msgs={} msgs/iter={:.1} burst_max={} ≥5={} ≥10={} ≥20={} batch_dur_us avg={} max={}",
                            symbol, stats_iters, stats_msgs, msgs_per_iter,
                            stats_burst_max, stats_burst_5, stats_burst_10, stats_burst_20,
                            dur_avg, stats_dur_max_us,
                        );
                    }
                    stats_iters = 0; stats_msgs = 0; stats_burst_max = 0;
                    stats_burst_5 = 0; stats_burst_10 = 0; stats_burst_20 = 0;
                    stats_dur_sum_us = 0; stats_dur_max_us = 0;
                    stats_last = Instant::now();
                }

                // T4: periodic snapshot (live only), tagged with the end
                // position of the last order frame the engine APPLIED, in
                // the recording of that frame's session. On restart the
                // replay resumes there. Taken only once every delivered
                // frame has left the inbound ring (a capped batch can leave
                // some): `applied_through` is None until then, and the
                // next iteration retries.
                let due = live
                    && snapshot_interval_secs > 0
                    && Instant::now().duration_since(last_snapshot).as_secs() >= snapshot_interval_secs;
                let step = if due {
                    snapshot_step(true, subscriber.as_ref().unwrap().applied_through(), subscriber.as_ref().unwrap().live_images())
                } else {
                    SnapshotStep::Wait
                };
                if let SnapshotStep::SkipPublishers(publishers) = step {
                    last_snapshot = Instant::now();
                    // One (recording, position) tag cannot describe the
                    // input of several concurrent publishers, and the
                    // journal replays recordings one after another.
                    tracing::warn!(
                        "[{}] snapshot skipped: {} publishers on the order stream (journal mode supports one)",
                        symbol, publishers
                    );
                }
                if let SnapshotStep::Take { session, position: pos } = step {
                    last_snapshot = Instant::now();
                    if let (Some(rt), true) = (snapshot_rt.as_ref(), journal_replayer.is_some()) {
                        // The session's recording, from the archive's
                        // counter in the shared counters file. Not an archive
                        // request: those block while the archive is busy
                        // writing, without keeping this thread's Aeron
                        // client alive, and the driver then drops the client
                        // with the order subscription.
                        match aeron_wrapper::RecordingPositionCounter::find_by_session(&client, session) {
                            Ok(Some(counter)) => {
                                let rec_id = counter.recording_id();
                                let snap = engine.snapshot_resting();
                                let n = snap.orders.len();
                                if let Err(e) = rt.block_on(
                                    lightning_matching_core::recovery::engine_snapshot::save(
                                        &snapshot_pool_thread, &symbol, &snap, rec_id, pos,
                                    ),
                                ) {
                                    tracing::warn!("[{}] snapshot save failed: {e}", symbol);
                                } else {
                                    tracing::info!(
                                        "[{}] snapshot saved: {} orders @ recording {} pos {}",
                                        symbol, n, rec_id, pos
                                    );
                                }
                            }
                            Ok(None) => tracing::warn!(
                                "[{}] snapshot skipped: no active recording of order session {}",
                                symbol, session
                            ),
                            Err(e) => tracing::warn!("[{}] snapshot skipped: {e}", symbol),
                        }
                    }
                }

                // Depth snapshot every 10ms (suppressed while replaying).
                let now = Instant::now();
                let mut did_work = batch_count > 0;
                // A halted (crossed) book is not published as market data.
                if live && pair.as_ref().is_none_or(|p| p.accepting()) && !halted && now.duration_since(last_depth) >= depth_interval {
                    last_depth = now;
                    depth_seq += 1;
                    let mut snap = DepthSnapshotEvent::new(now_ns(), depth_seq);
                    snap.symbol = sym_bytes_fixed;
                    let mut bids = [(0, 0); 20];
                    let mut asks = [(0, 0); 20];
                    let num_bids = engine.fill_top_levels(true, &mut bids);
                    let num_asks = engine.fill_top_levels(false, &mut asks);
                    for (i, (p, q)) in bids.iter().take(num_bids).enumerate() {
                        snap.bids[i] = (rules.ticks_to_price(*p), rules.lots_to_quantity(*q));
                    }
                    for (i, (p, q)) in asks.iter().take(num_asks).enumerate() {
                        snap.asks[i] = (rules.ticks_to_price(*p), rules.lots_to_quantity(*q));
                    }
                    snap.num_bids = num_bids as u8;
                    snap.num_asks = num_asks as u8;
                    if num_bids > 0 && num_asks > 0 {
                        let _ = md_pub.as_mut().unwrap().publish_depth(&snap);
                        did_work = true;
                    }
                }

                idle.idle(did_work);
            }
        })
        .expect("failed to spawn symbol thread")
}
