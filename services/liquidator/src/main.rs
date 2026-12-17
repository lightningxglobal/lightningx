//! Consumes owner state and sends commands to the owning OMS.
mod cases;
mod mark_feed;
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::time::{Duration, Instant, SystemTime};
use std::sync::Arc;

use aeron_wrapper::{AeronClient, Error, ExclusivePublisher, Pub};
use liquidator::catalog::{InstrumentCatalog, RiskPolicy};
use lightning_catalog::{CatalogClient, TradingConfig, WorkerGroup};
use liquidator::channel::with_term_length;
use liquidator::persist_intake::{self, AccountBook};
use liquidator::command::{COMMAND_STREAM, MAX_BATCH_BYTES, MAX_BATCH_RECORDS, LiquidationCommand, batch_capacity_for, batch_stream, encode_batch_using};
use liquidator::snapshot_claims::claim_bytes;
use lightning_transport::aeron::aeron_channels::aeron_dir;
use liquidator::{Decision, Position, assess, roster::{MarkEvaluation, Roster}, wire::{AccountFrame, MarkFrame}};
use std::cell::{Cell, RefCell};
use lightning_domain::risk::{RiskStatus, mark_snapshot::{MarkClock, MarkSnapshot, MarkSnapshots}};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt().with_ansi(false).init();
    let cfg: TradingConfig = serde_json::from_slice(&std::fs::read(std::env::var("CATALOG_CONFIG")?)?)?;
    // The SDK continues to service Redpanda and gRPC after the SQL baseline load.
    let db_runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build()?;
    let approved = Arc::new(db_runtime.block_on(cfg.approved())?);
    let catalog = Arc::new(InstrumentCatalog::approved(&approved)?);
    for i in approved.listed_instruments() {
        lightning_catalog::leverage_tiers(i)?;
    }
    lightning_domain::symbol_rules::SymbolRules::install_trading_rules(
        lightning_catalog::trading_rules(&approved)?,
    )?;
    lightning_transport::wire::instruments::install_rows(approved.instruments().iter()
        .map(|i| (i.instrument_id as i32, i.symbol.clone())))
        .map_err(|e| anyhow::anyhow!("instrument ids: {e}"))?;
    let reference = approved.clone();
    let (client_sdk, mut workers) = db_runtime.block_on(CatalogClient::start_with(cfg.catalog, 0, |initial| {
        WorkerGroup::new(initial, 1, cfg.catalog_worker_capacity, move |latest, _| {
            Ok(RiskPolicy::compile(&reference, latest))
        })
    }))?;
    let policy = RefCell::new(workers.pop().expect("one liquidation worker"));
    let client_sdk = Arc::new(client_sdk);
    let max_id = catalog.instruments().map(|(id, _)| id).max().expect("nonempty catalog");
    let marks = Arc::new(MarkSnapshots::new(catalog.instruments().map(|(id, _)| id)));
    let visible_marks = RefCell::new(vec![None::<MarkSnapshot>; usize::from(max_id) + 1]);
    let clock = MarkClock::new(Instant::now(), risk_feed::unix_ms(SystemTime::now()));
    let client = Arc::new(AeronClient::new(&aeron_dir())?);
    let mut output = match std::env::var("LIQUIDATOR_COMMAND_CHANNEL") {
        Ok(channel) => Some(CommandOutput::open(&client, &with_term_length(&channel)?,
            Some(Arc::clone(&catalog)))?),
        Err(std::env::VarError::NotPresent) => None,
        Err(e) => return Err(e.into()),
    };
    let output_epoch = output.as_ref().map(|output| output.epoch);
    let indexed_live = output.as_ref().is_some_and(|output| output.batched);
    let shadow = output.is_none();
    let outbound = RefCell::new(Vec::with_capacity(128));
    // The OMS refuses a command whose sequence is not above the last one it took, so number commands
    // as they are issued, starting above anything an earlier run could have sent.
    let next_command_sequence = Cell::new(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH).map_or(1, |elapsed| elapsed.as_micros() as u64).max(1));
    let fund = lightning_storage::pg::insurance::Policy::load()?;
    let insured = fund.is_some();
    if insured {
        if output.is_none() { return Err("insurance requires liquidation output".into()); }
        let url = lightning_infra::db::database_url_from_env().ok_or("insurance needs DATABASE_URL")?;
        db_runtime.block_on(async {
            let pool = sqlx::PgPool::connect(&url).await?;
            lightning_storage::pg::insurance::configure(&pool, fund).await
        })?;
    } else {
        lightning_domain::risk::adl_guard::require_from_env(&["LIQUIDATOR_RECORD_ADL", liquidator::adl::ADL_PLAN_ENV])?;
    }
    let record_adl = insured || std::env::var("LIQUIDATOR_RECORD_ADL").as_deref() == Ok("1") && output.is_some();
    let plan_adl = insured || std::env::var(liquidator::adl::ADL_PLAN_ENV).as_deref() == Ok("1");
    let quote_ttl_ms = lightning_domain::risk::mark_policy::mark_stale_ms();
    let owner_count = match std::env::var("OMS_SHARD_COUNT") {
        Ok(value) => {
            let count = value.parse::<u16>()?;
            if !(1..=100).contains(&count) { return Err("invalid OMS_SHARD_COUNT".into()); }
            Some(count)
        }
        Err(std::env::VarError::NotPresent) => None,
        Err(e) => return Err(e.into()),
    };
    let roster = match owner_count {
        Some(count) if record_adl || shadow || indexed_live => {
            let mut roster = Roster::new(count);
            if shadow || indexed_live { roster = roster.with_mark_boundaries(); }
            if indexed_live && !record_adl { roster = roster.without_adl(); }
            if plan_adl { roster = roster.with_adl_plans(); }
            Some(roster)
        }
        _ => None,
    };
    let recorder = match (record_adl, &output) {
        (true, Some(output)) => {
            if roster.is_none() { return Err("ADL requires OMS_SHARD_COUNT".into()); }
            Some(cases::start(output.epoch)?)
        }
        _ => None,
    };
    let roster = RefCell::new(roster);
    let retry_ioc = RefCell::new(BTreeSet::new());
    let terminal_iocs = RefCell::new(BTreeMap::new());
    let paused = RefCell::new(Paused::new());
    let mut recovering = Paused::new();
    let propose_ioc = |frame: &AccountFrame, position: &Position, status, now, epoch| {
        let Some(kind) = position.mode.kind() else { return };
        if !policy.borrow().current().allows_mode(&frame.positions, &position.symbol, Some(kind), false) {
            paused.borrow_mut().insert((frame.user_id, position.symbol, kind), frame.account_version);
            return;
        }
        // Decide ADL on the complete owner roster before replacing a terminal IOC.
        if recorder.is_some() && status == RiskStatus::Bankruptcy {
            if let Some(remainder) = position.liquidation_remainder {
                let grace_elapsed = ioc_grace_elapsed(
                    terminal_iocs.borrow_mut().entry((frame.user_id, position.symbol, kind))
                        .or_insert((remainder.order_id, now)),
                    remainder.order_id, now,
                );
                if !grace_elapsed && !retry_ioc.borrow_mut().remove(&(frame.user_id, position.symbol, remainder.order_id)) {
                    return;
                }
            }
        }
        let mut command = LiquidationCommand::new(frame, position, epoch);
        command.sequence = next_command_sequence.replace(next_command_sequence.get() + 1);
        outbound.borrow_mut().push(command);
    };
    mark_feed::start(Arc::clone(&catalog), Arc::clone(&marks), clock, client_sdk.clone(), approved.version())?;
    let adl_dirty = Cell::new(true);
    let last_adl_sweep_ms = Cell::new(0);
    // One account changed (or was loaded): judge it against the quotes held, keep the indexes current.
    let handle_account = |mut frame: AccountFrame, now: Instant| {
        let quotes = visible_marks.borrow();
        for position in &mut frame.positions {
            position.mark_ticks = catalog.id(&position.symbol)
                .and_then(|id| quotes[usize::from(id)]).and_then(|mark| mark.price_ticks);
        }
        for decision in assess(frame.cash_atoms, &frame.positions) {
            if let Some(epoch) = output_epoch {
                if let Decision::Liquidate { symbol, mode, status } = decision {
                    if let Some(p) = frame.positions.iter().find(|p| p.symbol == symbol && p.mode.kind() == Some(mode)) {
                        propose_ioc(&frame, p, status, now, epoch);
                    }
                }
            } else {
                let remainder = match decision {
                    liquidator::Decision::Liquidate { symbol, mode, .. } => frame.positions.iter()
                        .find(|position| position.symbol == symbol && position.mode.kind() == Some(mode))
                        .and_then(|position| position.liquidation_remainder),
                    _ => None,
                };
                eprintln!("liquidator shadow owner={} user={} account={} version={} decision={decision:?} ioc_remainder={remainder:?}",
                    frame.owner, frame.user_id, frame.trading_account_no, frame.account_version);
            }
        }
        if let Some(roster) = roster.borrow_mut().as_mut() {
            for (_, (quote, evaluated)) in roster.update(frame) {
                if let Some(epoch) = output_epoch {
                    roster.visit_liquidations(quote, &evaluated, |account, position, status|
                        propose_ioc(account, position, status, now, epoch));
                } else {
                    log_mark_evaluation(quote, &evaluated);
                }
            }
        }
        adl_dirty.set(true);
    };
    // ADL pairs from the account state as currently held; run after changes and on a short timer.
    let run_adl = |now: Instant, book: &AccountBook| {
        let mut roster = roster.borrow_mut();
        let Some(roster) = roster.as_mut() else { return };
        if !((recorder.is_some() || shadow) && marks.online()) { return; }
        let now_ms = clock.timestamp(now);
        let quotes = visible_marks.borrow();
        let adl_price = |symbol: &[u8; 16]| {
            quotes[usize::from(catalog.id(symbol)?)].and_then(|mark| mark.eligible_price(now_ms, quote_ttl_ms))
        };
        let previous_ms = last_adl_sweep_ms.replace(now_ms);
        let expired = catalog.instruments().any(|(id, _)| {
            quotes[usize::from(id)].is_some_and(|quote| {
                quote.eligible_price(previous_ms, quote_ttl_ms).is_some()
                    && quote.eligible_price(now_ms, quote_ttl_ms).is_none()
            })
        });
        if adl_dirty.replace(false) || expired {
            roster.refresh_adl_marks(adl_price);
        }
        let mut retry_ioc = retry_ioc.borrow_mut();
        retry_ioc.clear();
        if let Some((mut pairs, accounts)) = roster.ready() {
            pairs.retain(|pair| [&pair.bankrupt, &pair.counterparty].into_iter().all(|leg|
                book.get(leg.user_id).is_some_and(|account| policy.borrow().current()
                    .allows_mode(&account.positions, &pair.symbol, Some(leg.mode), true))));
            if let Some(recorder) = &recorder {
                if insured {
                    pairs.retain(|pair| pair.settlement.is_some_and(|plan| plan.bankrupt.insurance_delta_atoms == 0));
                }
                {
                    let paired: HashSet<_> = pairs.iter().map(|pair| (pair.bankrupt.owner,
                        pair.bankrupt.user_id, pair.symbol, pair.ioc_order_id)).collect();
                    let mut seen = BTreeSet::new();
                    for account in accounts {
                        for position in &account.positions {
                            if let Some(remainder) = position.liquidation_remainder {
                                if let Some(kind) = position.mode.kind() { seen.insert((account.user_id, position.symbol, kind)); }
                                if !paired.contains(&(account.owner, account.user_id,
                                    position.symbol, remainder.order_id)) {
                                    retry_ioc.insert((account.user_id, position.symbol, remainder.order_id));
                                }
                            }
                        }
                    }
                    terminal_iocs.borrow_mut().retain(|key, _| seen.contains(key));
                }
                recorder.publish(pairs);
            } else {
                for pair in pairs {
                    eprintln!("liquidator shadow ADL pair {pair:?}");
                }
            }
        }
    };

    // Start from the database, then follow the OMS's persist events.
    let owner_epoch = match std::env::var("LIQUIDATOR_OWNER_EPOCH") {
        Ok(value) => value.parse::<u64>().ok().filter(|epoch| *epoch > 0).ok_or("invalid LIQUIDATOR_OWNER_EPOCH")?,
        // The OMS drops every command whose owner epoch differs from its own, so a live liquidator
        // must be told the value rather than guess.
        Err(_) if output_epoch.is_some() => return Err("liquidator needs LIQUIDATOR_OWNER_EPOCH (the OMS's value)".into()),
        Err(_) => liquidator::baseline::BASELINE_EPOCH,
    };
    let count = owner_count.ok_or("liquidator needs OMS_SHARD_COUNT to know whose accounts it holds")?;
    let db_url = std::env::var("LIQUIDATOR_DB_URL").map_err(|_| "liquidator needs LIQUIDATOR_DB_URL")?;
    let pool = db_runtime.block_on(sqlx::postgres::PgPoolOptions::new().max_connections(2).connect(&db_url))?;
    let symbols: Vec<([u8; 16], i64)> = catalog.instruments().map(|(_, symbol)| {
        let name = String::from_utf8_lossy(&symbol).trim_end_matches('\0').to_owned();
        (symbol, lightning_domain::symbol_rules::SymbolRules::for_symbol(&name).notional_scale)
    }).collect();
    let start_timeout = Duration::from_secs(std::env::var("LIQUIDATOR_START_TIMEOUT_S").ok()
        .and_then(|value| value.parse().ok()).unwrap_or(60));
    let (mut persist, mut book): (_, AccountBook) =
        persist_intake::start(Arc::clone(&client), &db_runtime, &pool, count, owner_epoch, symbols, start_timeout)?;
    eprintln!("liquidator loaded {} accounts from the database", book.accounts().count());
    {
        let now = Instant::now();
        if let Some(roster) = roster.borrow_mut().as_mut() {
            for owner in 0..count {
                roster.load(owner, owner_epoch, book.accounts().filter(|a| a.owner == owner).map(AccountFrame::duplicate), now);
            }
        }
        let accounts: Vec<_> = book.accounts().map(AccountFrame::duplicate).collect();
        marks.drain_changes(|id| {
            if let Some(mark) = marks.read(id) { visible_marks.borrow_mut()[usize::from(id)] = Some(mark); }
        });
        // The first quote of each symbol gives every loaded holder its price boundaries, like a live
        // price move. Accounts already past a limit are judged by the pass over all accounts below.
        {
            let mut roster = roster.borrow_mut();
            if let Some(roster) = roster.as_mut() {
                let quotes = visible_marks.borrow();
                for (id, symbol) in catalog.instruments() {
                    let Some(price) = quotes[usize::from(id)].and_then(|mark| mark.price_ticks) else { continue };
                    for owner in 0..count {
                        let Some(frame) = roster.feed_frame(owner, symbol, Some(price)) else { continue };
                        roster.evaluate_mark(frame, now);
                    }
                }
            }
        }
        for account in accounts {
            handle_account(account, now);
        }
        adl_dirty.set(true);
    }
    // Include baseline proposals in the first policy change's queue recheck.
    if let Some(output) = output.as_mut() {
        output.enqueue(outbound.borrow_mut().drain(..))?;
    }
    let mut last_adl_run = Instant::now();
    loop {
        client.do_work();
        persist.do_work();
        if policy.borrow_mut().poll() {
            adl_dirty.set(true);
            if let Some(recorder) = &recorder {
                recorder.publish(Vec::new());
            }
            if let Some(output) = output.as_mut() {
                for (_, queue) in &mut output.owners {
                    queue.recheck(policy.borrow().current(), &book, &mut paused.borrow_mut());
                }
                recovering.append(&mut paused.borrow_mut());
            }
        }
        let mut feed_work = false;
        marks.drain_changes(|id| {
            feed_work = true;
            let Some(symbol) = catalog.symbol(id) else { return };
            let Some(mark) = marks.read(id) else { return };
            let previous = visible_marks.borrow_mut()[usize::from(id)].replace(mark);
            let now = Instant::now();
            if adl_changed(previous, mark, last_adl_sweep_ms.get(), clock.timestamp(now), quote_ttl_ms) {
                adl_dirty.set(true);
            }
            if previous.and_then(|mark| mark.price_ticks) == mark.price_ticks {
                return;
            }
            let Some(price) = mark.price_ticks else { return };
            let mut roster = roster.borrow_mut();
            if let Some(roster) = roster.as_mut() {
                for owner in 0..count {
                    let Some(frame) = roster.feed_frame(owner, symbol, Some(price)) else { continue };
                    if let Some(epoch) = output_epoch {
                        roster.liquidate_on_mark(frame, now, |account, position, status|
                            propose_ioc(account, position, status, now, epoch));
                    } else {
                        let evaluated = roster.evaluate_mark(frame, now);
                        log_mark_evaluation(frame, &evaluated);
                    }
                }
            }
        });
        let mut events = 0usize;
        while events < MAX_BATCH_RECORDS {
            let Some(frame) = persist.poll() else { break };
            events += 1;
            if let Some(user_id) = book.apply(&frame)? {
                if let Some(account) = book.get(user_id) {
                    handle_account(account.duplicate(), Instant::now());
                }
            }
        }
        let now = Instant::now();
        // At most every 100 ms: every account event marks ADL dirty, and each run walks every account.
        if now.duration_since(last_adl_run) >= Duration::from_millis(100) {
            if let Some(epoch) = output_epoch {
                let quotes = visible_marks.borrow();
                retry_paused(&mut recovering, &book, |symbol| {
                    quotes[usize::from(catalog.id(symbol)?)].and_then(|m| m.eligible_price(clock.timestamp(now), quote_ttl_ms))
                }, |a, p, status| {
                    propose_ioc(a, p, status, now, epoch);
                    !paused.borrow().contains_key(&(a.user_id, p.symbol, p.mode.kind().unwrap()))
                });
            }
            run_adl(now, &book);
            last_adl_run = now;
        }
        let sent = if let Some(output) = output.as_mut() {
            output.enqueue(outbound.borrow_mut().drain(..))?;
            output.flush()?
        } else {
            0
        };
        if events == 0 && !feed_work && sent == 0 {
            std::thread::sleep(Duration::from_micros(100));
        }
    }
}

fn adl_changed(previous: Option<MarkSnapshot>, mark: MarkSnapshot, indexed_at_ms: u64, now_ms: u64, ttl_ms: u64) -> bool {
    previous.and_then(|old| old.eligible_price(indexed_at_ms, ttl_ms)) != mark.eligible_price(now_ms, ttl_ms)
}

fn log_mark_evaluation(frame: MarkFrame, evaluated: &MarkEvaluation) {
    if !evaluated.isolated.is_empty() {
        let accounts = &evaluated.isolated;
        eprintln!("liquidator shadow isolated mark owner={} epoch={} sequence={} symbol={:?} price={:?} accounts={accounts:?}",
            frame.owner, frame.epoch, frame.sequence, frame.symbol, frame.price_ticks);
    }
    if !evaluated.cross.is_empty() {
        eprintln!("liquidator shadow cross mark owner={} epoch={} sequence={} symbol={:?} accounts={:?}",
            frame.owner, frame.epoch, frame.sequence, frame.symbol, evaluated.cross);
    }
}

struct CommandOutput {
    epoch: u64,
    batched: bool,
    catalog: Option<Arc<InstrumentCatalog>>,
    owners: Vec<(ExclusivePublisher, PendingCommands)>,
}

impl CommandOutput {
    fn open(client: &AeronClient, channel: &str, catalog: Option<Arc<InstrumentCatalog>>) -> anyhow::Result<Self> {
        let epoch: u64 = std::env::var("LIQUIDATOR_EPOCH")?.parse()?;
        anyhow::ensure!(epoch > 0, "LIQUIDATOR_EPOCH must be positive");
        let batched = catalog.is_some() || std::env::var("LIQUIDATOR_BATCH_COMMANDS").as_deref() == Ok("1");
        let count = if batched {
            let count = std::env::var("OMS_SHARD_COUNT")?.parse::<u16>()?;
            anyhow::ensure!((1..=100).contains(&count), "invalid OMS_SHARD_COUNT");
            count
        } else {
            1
        };
        let mut owners = Vec::with_capacity(usize::from(count));
        for owner in 0..count {
            let stream = if batched { batch_stream(owner) } else { COMMAND_STREAM };
            let publication = client.add_exclusive_publication(channel, stream)?;
            let payload = publication.max_payload_length();
            anyhow::ensure!(if batched { batch_capacity_for(payload, catalog.as_deref()) > 0 }
                else { payload >= liquidator::command::COMMAND_BYTES },
                "Aeron claim cannot hold a liquidation command");
            owners.push((publication, PendingCommands::default()));
        }
        Ok(Self { epoch, batched, catalog, owners })
    }

    fn enqueue(&mut self, commands: impl IntoIterator<Item = LiquidationCommand>) -> anyhow::Result<()> {
        for command in commands {
            let index = if self.batched { usize::from(command.owner) } else { 0 };
            let (_, queue) = self.owners.get_mut(index).ok_or_else(||
                anyhow::anyhow!("unconfigured liquidation command owner {}", command.owner))?;
            queue.push(command, self.batched);
        }
        Ok(())
    }

    fn flush(&mut self) -> anyhow::Result<usize> {
        let mut sent = 0;
        for (publisher, queue) in &mut self.owners {
            sent += queue.flush(self.batched, publisher.max_payload_length(), self.catalog.as_deref(),
                |bytes| claim_bytes(publisher, bytes))?;
        }
        Ok(sent)
    }
}

#[derive(Default)]
struct PendingCommands {
    owner_epoch: u64,
    order: VecDeque<LiquidationCommand>,
    pending: HashSet<PendingCommandKey>,
    last_unknown_instrument: Option<Instant>,
}

#[derive(Eq, Hash, PartialEq)]
struct PendingCommandKey {
    owner: u16,
    owner_epoch: u64,
    liquidator_epoch: u64,
    user_id: i64,
    trading_account_no: u16,
    account_version: u64,
    symbol: [u8; 16],
    mode: lightning_model::MarginKind,
    side: u8,
    qty_lots: i64,
}

impl From<LiquidationCommand> for PendingCommandKey {
    fn from(command: LiquidationCommand) -> Self {
        Self {
            owner: command.owner,
            owner_epoch: command.owner_epoch,
            liquidator_epoch: command.liquidator_epoch,
            user_id: command.user_id,
            trading_account_no: command.trading_account_no,
            account_version: command.account_version,
            symbol: command.symbol,
            mode: command.mode,
            side: command.side.to_u8(),
            qty_lots: command.qty_lots,
        }
    }
}

type Paused = BTreeMap<(i64, [u8; 16], lightning_model::MarginKind), u64>;

// A price crossing is consumed once. Reassess only deferred candidates until
// OMS advances their account version or the position is healthy again.
fn retry_paused(
    candidates: &mut Paused, book: &AccountBook,
    price: impl Fn(&[u8; 16]) -> Option<i64>,
    mut propose: impl FnMut(&AccountFrame, &Position, RiskStatus) -> bool,
) {
    candidates.retain(|&(user, symbol, mode), version| {
        let Some(account) = book.get(user) else { return false };
        if account.account_version != *version { return false; }
        let mut frame = account.duplicate();
        for position in &mut frame.positions {
            position.mark_ticks = price(&position.symbol);
        }
        let Some(p) = frame.positions.iter().find(|p| p.symbol == symbol && p.mode.kind() == Some(mode)) else { return false };
        if p.mark_ticks.is_none() || (p.mode == liquidator::MarginMode::Cross &&
            frame.positions.iter().any(|other| other.mode == liquidator::MarginMode::Cross && other.mark_ticks.is_none())) {
            return true;
        }
        for decision in assess(frame.cash_atoms, &frame.positions) {
            if let Decision::Liquidate { symbol: target, mode: target_mode, status } = decision {
                if target == symbol && mode == target_mode {
                    return propose(&frame, p, status);
                }
            }
        }
        false
    });
}

impl PendingCommands {
    fn recheck(&mut self, policy: &RiskPolicy, book: &AccountBook, paused: &mut Paused) {
        self.order.retain(|cmd| {
            let keep = book.get(cmd.user_id).is_some_and(|a| {
                if a.account_version != cmd.account_version { return false; }
                if policy.allows_mode(&a.positions, &cmd.symbol, Some(cmd.mode), false) { return true; }
                paused.insert((cmd.user_id, cmd.symbol, cmd.mode), cmd.account_version);
                false
            });
            if !keep {
                self.pending.remove(&(*cmd).into());
            }
            keep
        });
    }

    fn push(&mut self, command: LiquidationCommand, batched: bool) {
        if batched {
            if command.owner_epoch < self.owner_epoch {
                return;
            }
            if command.owner_epoch > self.owner_epoch {
                self.owner_epoch = command.owner_epoch;
                self.order.clear();
                self.pending.clear();
            }
        }
        // A new account version can still liquidate after OMS rejects an older one.
        // Only coalesce snapshots that propose the same versioned close.
        if self.pending.insert(command.into()) {
            self.order.push_back(command);
        }
    }

    fn flush(
        &mut self, batched: bool, message_bytes: usize, catalog: Option<&InstrumentCatalog>,
        mut send: impl FnMut(&[u8]) -> Result<(), Error>,
    ) -> anyhow::Result<usize> {
        let mut sent = 0;
        let mut wire = [0; MAX_BATCH_BYTES];
        // Limit work per owner so a large liquidation cannot starve other OMSes.
        for _ in 0..64 {
            let Some(first) = self.order.front().copied() else { break };
            let (result, count, sent_records) = if batched {
                let (records, _) = self.order.as_slices();
                let count = batch_capacity_for(message_bytes, catalog).min(records.len());
                let batch = encode_batch_using(&records[..count], &mut wire, catalog)
                    .ok_or_else(|| anyhow::anyhow!("invalid liquidation batch"))?;
                let result = if batch.records == 0 { Ok(()) } else { send(&wire[..batch.bytes]) };
                (result, count, batch.records)
            } else {
                (send(&first.encode()), 1, 1)
            };
            match result {
                Ok(()) => {
                    for record in self.order.drain(..count) {
                        self.pending.remove(&record.into());
                    }
                    sent += sent_records;
                    if sent_records < count && self.last_unknown_instrument
                        .is_none_or(|warned| warned.elapsed() >= Duration::from_secs(60))
                    {
                        eprintln!("liquidator skipped {} commands with instruments absent from the catalog for OMS {}",
                            count - sent_records, first.owner);
                        self.last_unknown_instrument = Some(Instant::now());
                    }
                }
                Err(Error::BackPressured | Error::NotConnected) => break,
                Err(error) => return Err(error.into()),
            }
        }
        Ok(sent)
    }
}

fn ioc_grace_elapsed(state: &mut (u64, Instant), order_id: u64, now: Instant) -> bool {
    if state.0 != order_id {
        *state = (order_id, now);
    }
    now.duration_since(state.1) >= Duration::from_secs(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_price_timestamp_refresh_leaves_adl_ranks_alone_until_eligibility_changes() {
        let marks = MarkSnapshots::new([1]);
        marks.publish(1, Some(90), 1000, 1);
        let original = marks.read(1).unwrap();
        marks.publish(1, Some(90), 1010, 1);
        let renewed = marks.read(1).unwrap();
        assert!(!adl_changed(Some(original), renewed, 1005, 1025, 100));
        marks.publish(1, None, 0, 1);
        let revoked = marks.read(1).unwrap();
        assert!(adl_changed(Some(renewed), revoked, 1020, 1025, 100));
        assert!(adl_changed(Some(renewed), revoked, 1020, 1115, 100));
        assert_eq!(revoked.price_ticks, Some(90));
        marks.publish(1, Some(90), 1110, 1);
        assert!(adl_changed(Some(renewed), marks.read(1).unwrap(), 1111, 1115, 100));
    }


    #[test]
    fn blocked_crossing_survives_backpressure_and_a_late_oms_without_another_tick() {
        use liquidator::{MarginMode, baseline::Baseline};
        let symbol = [1; 16];
        let position = Position {
            symbol, mode: MarginMode::Isolated { collateral_atoms: 6 }, side: lightning_domain::risk::PositionSide::Long,
            qty_lots: 1, entry_ticks: 100, cost_atoms: Some(100), initial_margin_atoms: None,
            notional_scale: 1_000_000, mark_ticks: Some(100), maintenance_atoms: 4,
            liquidation_remainder: None, bankruptcy_ticks: None,
        };
        let frame = AccountFrame {
            owner: 0, owner_epoch: 1, sequence: 1, user_id: 7, trading_account_no: 0,
            account_version: 20, cash_atoms: 100, used_margin_atoms: Some(6), positions: vec![position],
        };
        let command = LiquidationCommand::new(&frame, &frame.positions[0], 3);
        let book = AccountBook::new(1, 1, vec![], Baseline {
            checkpoints: BTreeMap::new(), accounts: BTreeMap::from([(7, frame)]),
        });
        let mut queue = PendingCommands::default();
        queue.push(command, true);
        let mut paused = Paused::new();
        queue.recheck(&RiskPolicy::default(), &book, &mut paused);
        assert!(queue.order.is_empty() && queue.pending.is_empty());
        assert_eq!(paused.len(), 1);
        let mut sent = vec![];
        for price in [90, 90, 100] {
            retry_paused(&mut paused, &book, |_| Some(price), |a, p, _| { sent.push((a.user_id, p.mark_ticks)); true });
        }
        assert_eq!(sent, [(7, Some(90)), (7, Some(90))]);
        assert!(paused.is_empty());
    }

    #[test]
    fn a_blocked_oms_keeps_all_distinct_liquidations_and_others_can_publish() {
        use liquidator::command::LiquidationBatch;
        use lightning_domain::risk::PositionSide;
        let command = LiquidationCommand {
            mode: lightning_model::MarginKind::Cross,
            owner: 0, owner_epoch: 2, liquidator_epoch: 1, sequence: 1,
            user_id: 1, trading_account_no: 0, account_version: 1,
            symbol: [1; 16], side: PositionSide::Long, qty_lots: 2,
        };
        let mut blocked = PendingCommands::default();
        let mut ready = PendingCommands::default();
        for seq in 1..=5_000 {
            blocked.push(LiquidationCommand { sequence: seq, user_id: seq as i64, ..command }, true);
            blocked.push(LiquidationCommand { sequence: seq, user_id: seq as i64, ..command }, true);
        }
        blocked.push(LiquidationCommand { sequence: 5_001, ..command }, true);
        let revised = LiquidationCommand { sequence: 5_002, account_version: 2, qty_lots: 1, ..command };
        blocked.push(revised, true);
        ready.push(LiquidationCommand { owner: 1, ..command }, true);
        assert_eq!(blocked.flush(true, MAX_BATCH_BYTES, None, |_| Err(Error::BackPressured)).unwrap(), 0);
        assert_eq!(ready.flush(true, MAX_BATCH_BYTES, None, |_| Ok(())).unwrap(), 1);

        let mut records = Vec::new();
        while !blocked.order.is_empty() {
            blocked.flush(true, MAX_BATCH_BYTES, None, |bytes| {
                records.extend(LiquidationBatch::decode(bytes).unwrap().commands());
                Ok(())
            }).unwrap();
        }
        assert_eq!(records[..5_000].iter().map(|c| c.sequence).collect::<Vec<_>>(),
            (1..=5_000).collect::<Vec<_>>());
        assert_eq!(&records[5_000..], &[revised]);
    }

    #[test]
    #[ignore = "requires a dedicated Aeron IPC media driver"]
    fn large_liquidation_sets_use_claims_within_mtu() {
        use lightning_domain::risk::PositionSide;
        use liquidator::command::LiquidationBatch;
        use lightning_transport::wire::persist_event::pack_str;

        let client = AeronClient::new(&aeron_dir()).unwrap();
        let channel = "aeron:ipc?term-length=1m|mtu=1408";
        let stream = batch_stream(1);
        let instruments = InstrumentCatalog::from_entries([(65_535, "BTC_USDT")]).unwrap();
        let received = RefCell::new(Vec::new());
        let mut sub = client.add_local_subscription(channel, stream, 4, |bytes| {
            let batch = LiquidationBatch::decode_using(bytes, Some(&instruments)).unwrap();
            received.borrow_mut().push((bytes.len(), batch.commands().collect::<Vec<_>>()));
        }).unwrap();
        let publisher = client.add_exclusive_publication(channel, stream).unwrap();
        let payload = publisher.max_payload_length();
        assert_eq!(payload, 1376);

        let mut pending = PendingCommands::default();
        let mut next_user = 1;
        for (count, wire_bytes, catalog) in [
            (64, &[1356, 1356, 642][..], None),
            (128, &[1356, 1356, 1356, 1356, 1254], None),
            (1, &[81], None),
            (128, &[1364, 1364, 1074], Some(&instruments)),
        ] {
            let mut expected: Vec<_> = (next_user..next_user + count as i64).map(|user_id| LiquidationCommand {
                mode: lightning_model::MarginKind::ALL[user_id as usize % 2],
                owner: 1, owner_epoch: 2, liquidator_epoch: 3, sequence: user_id as u64,
                user_id, trading_account_no: 0, account_version: 7, symbol: pack_str("BTC_USDT"),
                side: PositionSide::Long, qty_lots: 4,
            }).collect();
            next_user += count as i64;
            for &command in &expected { pending.push(command, true); }
            if catalog.is_some() {
                expected.iter_mut().for_each(|command| command.sequence = 0);
            }

            let start = Instant::now();
            loop {
                assert!(start.elapsed() < Duration::from_secs(2), "batch of {count} did not arrive");
                client.do_work();
                pending.flush(true, payload, catalog, |bytes| claim_bytes(&publisher, bytes)).unwrap();
                sub.poll();
                if received.borrow().len() == wire_bytes.len() { break; }
                std::thread::sleep(Duration::from_millis(1));
            }
            let records = received.take();
            assert_eq!(records.iter().map(|(size, _)| *size).collect::<Vec<_>>(), wire_bytes);
            assert_eq!(records.into_iter().flat_map(|(_, commands)| commands).collect::<Vec<_>>(), expected);
        }
    }

    #[test]
    fn slow_owner_updates_do_not_extend_the_ioc_grace_period() {
        let first = Instant::now();
        let mut state = (42, first);
        assert!(!ioc_grace_elapsed(&mut state, 42, first));
        let next = first + Duration::from_millis(1200);
        assert!(ioc_grace_elapsed(&mut state, 42, next));
        assert!(!ioc_grace_elapsed(&mut state, 43, next));
    }
}
