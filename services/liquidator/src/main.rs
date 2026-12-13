//! Consumes owner state and sends commands to the owning OMS.
mod cases;
mod mark_feed;
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::time::{Duration, Instant};

use aeron_wrapper::{AeronClient, Error, ExclusivePublisher, Pub};
use liquidator::catalog::{CATALOG_URL_ENV, InstrumentCatalog};
use liquidator::channel::with_term_length;
use liquidator::command::{COMMAND_STREAM, MAX_BATCH_BYTES, MAX_BATCH_RECORDS, LiquidationCommand, batch_capacity_using, batch_stream, encode_batch_using};
use liquidator::snapshot_claims::{SnapshotAssembler, claim_bytes};
use lightning_transport::aeron::aeron_channels::aeron_dir;
use liquidator::{Decision, Position, assess, roster::{MarkEvaluation, Roster}, wire::{AccountFrame, MarkFrame, Sweep}};
use std::cell::RefCell;
use lightning_domain::risk::RiskStatus;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let channel = with_term_length(&std::env::var("LIQUIDATOR_STATE_CHANNEL")
        .unwrap_or_else(|_| "aeron:ipc".to_owned()))?;
    let client = AeronClient::new(&aeron_dir())?;
    let mut output = match std::env::var("LIQUIDATOR_COMMAND_CHANNEL") {
        Ok(channel) => Some(CommandOutput::open(&client, &with_term_length(&channel)?)?),
        Err(std::env::VarError::NotPresent) => None,
        Err(e) => return Err(e.into()),
    };
    let output_epoch = output.as_ref().map(|output| output.epoch);
    let indexed_live = output.as_ref().is_some_and(|output| output.batched);
    let shadow = output.is_none();
    let outbound = RefCell::new(Vec::with_capacity(128));
    let record_adl = std::env::var("LIQUIDATOR_RECORD_ADL").as_deref() == Ok("1") && output.is_some();
    let plan_adl = std::env::var(liquidator::adl::ADL_PLAN_ENV).as_deref() == Ok("1");
    let quote_ttl = Duration::from_millis(lightning_domain::risk::mark_policy::mark_stale_ms());
    let owner_ttl = Duration::from_millis(std::env::var("LIQUIDATOR_OWNER_SWEEP_TTL_MS").ok()
        .and_then(|value| value.parse().ok()).unwrap_or(500));
    let mut owner_count = None;
    let roster = if record_adl || shadow || indexed_live {
        match std::env::var("OMS_SHARD_COUNT") {
        Ok(value) => {
            let count = value.parse::<u16>()?;
            if !(1..=100).contains(&count) { return Err("invalid OMS_SHARD_COUNT".into()); }
            owner_count = Some(count);
            let mut roster = Roster::new(count).with_owner_ttl(owner_ttl);
            if shadow || indexed_live { roster = roster.with_mark_boundaries(); }
            if indexed_live && !record_adl { roster = roster.without_adl(); }
            if plan_adl { roster = roster.with_adl_plans(); }
            Some(roster)
        }
        Err(std::env::VarError::NotPresent) => None,
        Err(e) => return Err(e.into()),
        }
    } else {
        None
    };
    let recorder = match (std::env::var("LIQUIDATOR_RECORD_ADL").as_deref(), &output) {
        (Ok("1"), Some(output)) => {
            if roster.is_none() { return Err("ADL requires OMS_SHARD_COUNT".into()); }
            Some(cases::start(output.epoch)?)
        }
        _ => None,
    };
    let roster = RefCell::new(roster);
    let retry_ioc = RefCell::new(BTreeSet::new());
    let terminal_iocs = RefCell::new(BTreeMap::new());
    let propose_ioc = |frame: &AccountFrame, position: &Position, status, now, epoch| {
        // Decide ADL on the complete owner roster before replacing a terminal IOC.
        if recorder.is_some() && status == RiskStatus::Bankruptcy {
            if let Some(remainder) = position.liquidation_remainder {
                let grace_elapsed = ioc_grace_elapsed(
                    terminal_iocs.borrow_mut().entry((frame.user_id, position.symbol))
                        .or_insert((remainder.order_id, now)),
                    remainder.order_id, now,
                );
                if !grace_elapsed && !retry_ioc.borrow_mut().remove(&(frame.user_id, position.symbol, remainder.order_id)) {
                    return;
                }
            }
        }
        outbound.borrow_mut().push(LiquidationCommand::new(frame, position, epoch));
    };
    let feed = mark_feed::start()?;
    let direct = RefCell::new(DirectMarks::default());
    let mut snapshots = SnapshotAssembler::new(owner_count);
    let state_poll_fragments = if indexed_live { MAX_BATCH_RECORDS } else { 64 };
    let mut input = client.add_local_subscription(&channel, liquidator::wire::STATE_STREAM, state_poll_fragments, |bytes| {
        if let Some(sweep) = Sweep::decode(bytes) {
            snapshots.discard_through(sweep.owner, sweep.epoch, sweep.end);
            if let Some(roster) = roster.borrow_mut().as_mut() {
                let now = Instant::now();
                let mut marks = direct.borrow_mut();
                marks.expire_adl(now, quote_ttl);
                let crossings = roster.complete_with_feed(sweep, now, |symbol| marks.adl_price(symbol));
                if (recorder.is_some() || shadow) && marks.online {
                    if std::mem::take(&mut marks.adl_dirty) {
                        roster.refresh_adl_marks(|symbol| marks.adl_price(symbol));
                    }
                    drop(marks);
                    let mut retry_ioc = retry_ioc.borrow_mut();
                    retry_ioc.clear();
                    if let Some((pairs, accounts)) = roster.ready(Instant::now(), owner_ttl) {
                        if !roster.fresh(Instant::now(), owner_ttl) {
                            return;
                        }
                        if let Some(recorder) = &recorder {
                            {
                                let paired: HashSet<_> = pairs.iter().map(|pair| (pair.bankrupt.owner,
                                    pair.bankrupt.user_id, pair.symbol, pair.ioc_order_id)).collect();
                                let mut seen = BTreeSet::new();
                                for account in accounts {
                                    for position in &account.positions {
                                        if let Some(remainder) = position.liquidation_remainder {
                                            seen.insert((account.user_id, position.symbol));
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
                }
                for (_, (quote, evaluated)) in crossings {
                    if let Some(epoch) = output_epoch {
                        roster.visit_liquidations(quote, &evaluated, |account, position, status|
                            propose_ioc(account, position, status, now, epoch));
                    } else {
                        log_mark_evaluation(quote, &evaluated);
                    }
                }
            }
            return;
        }
        let now = Instant::now();
        match snapshots.receive(bytes) {
            Ok(Some(mut frame)) => {
                let quotes = direct.borrow();
                for position in &mut frame.positions {
                    position.mark_ticks = quotes.last_price(&position.symbol);
                }
                if let Some(roster) = roster.borrow_mut().as_mut() {
                    let prices = quotes.prices.iter().filter_map(|(symbol, quote)| Some((*symbol, quote.last?)));
                    roster.seed_feed_marks(frame.owner, frame.owner_epoch, prices, now);
                }
                for decision in assess(frame.cash_atoms, &frame.positions) {
                    if let Some(epoch) = output_epoch {
                        if let Decision::Liquidate { symbol, status } = decision {
                            if let Some(p) = frame.positions.iter().find(|p| p.symbol == symbol) {
                                propose_ioc(&frame, p, status, now, epoch);
                            }
                        }
                    } else {
                        let remainder = match decision {
                            liquidator::Decision::Liquidate { symbol, .. } => frame.positions.iter()
                                .find(|position| position.symbol == symbol)
                                .and_then(|position| position.liquidation_remainder),
                            _ => None,
                        };
                        eprintln!("liquidator shadow owner={} epoch={} seq={} user={} account={} version={} decision={decision:?} ioc_remainder={remainder:?}",
                        frame.owner, frame.owner_epoch, frame.sequence, frame.user_id,
                        frame.trading_account_no, frame.account_version);
                    }
                }
                if let Some(roster) = roster.borrow_mut().as_mut() {
                    roster.account(frame, Instant::now());
                }
            }
            Ok(None) => {}
            Err(_) => eprintln!("liquidator rejected invalid account frame"),
        }
    })?;
    loop {
        client.do_work();
        let mut feed_work = false;
        while let Ok(update) = feed.try_recv() {
            feed_work = true;
            let mut quotes = direct.borrow_mut();
            if update.reset {
                quotes.invalidate_adl();
            }
            quotes.online = update.online;
            if update.marks.is_empty() { continue; }
            let mut roster = roster.borrow_mut();
            let now = Instant::now();
            for quote in update.marks {
                let Some(price) = quotes.update(quote.symbol, quote.price, quote.as_of, quote.at) else { continue };
                let symbol = quote.symbol;
                if let (Some(roster), Some(count)) = (roster.as_mut(), owner_count) {
                    for owner in 0..count {
                        let Some(frame) = roster.feed_frame(owner, symbol, Some(price)) else { continue };
                        if let Some(epoch) = output_epoch {
                            roster.liquidate_on_mark(frame, now, owner_ttl, |account, position, status|
                                propose_ioc(account, position, status, now, epoch));
                        } else {
                            let evaluated = roster.evaluate_mark(frame, now, owner_ttl);
                            log_mark_evaluation(frame, &evaluated);
                        }
                    }
                }
            }
        }
        let account_frames = input.poll();
        let sent = if let Some(output) = output.as_mut() {
            output.enqueue(outbound.borrow_mut().drain(..))?;
            output.flush()?
        } else {
            0
        };
        if account_frames < 0 {
            return Err("liquidator state subscription poll failed".into());
        }
        if account_frames == 0 && !feed_work && sent == 0 {
            std::thread::sleep(Duration::from_micros(100));
        }
    }
}


#[derive(Default)]
struct DirectQuote {
    last: Option<i64>,
    as_of: u64,
    fresh_at: Option<Instant>,
}

#[derive(Default)]
struct DirectMarks {
    prices: BTreeMap<[u8; 16], DirectQuote>,
    online: bool,
    adl_dirty: bool,
}

impl DirectMarks {
    fn last_price(&self, symbol: &[u8; 16]) -> Option<i64> {
        self.prices.get(symbol)?.last
    }

    fn adl_price(&self, symbol: &[u8; 16]) -> Option<i64> {
        let quote = self.prices.get(symbol)?;
        quote.fresh_at.and(quote.last)
    }

    fn update(&mut self, symbol: [u8; 16], price: Option<i64>, as_of: u64, observed: Option<Instant>)
        -> Option<i64> {
        let quote = self.prices.entry(symbol).or_default();
        let Some(observed) = observed else {
            self.adl_dirty |= quote.fresh_at.take().is_some();
            return None;
        };
        if as_of < quote.as_of { return None; }
        quote.as_of = as_of;
        let Some(price) = price else {
            self.adl_dirty |= quote.fresh_at.take().is_some();
            return None;
        };
        let changed = quote.last.replace(price) != Some(price);
        self.adl_dirty |= quote.fresh_at.replace(observed).is_none() || changed;
        changed.then_some(price)
    }

    fn invalidate_adl(&mut self) {
        for quote in self.prices.values_mut() {
            self.adl_dirty |= quote.fresh_at.take().is_some();
        }
    }

    fn expire_adl(&mut self, now: Instant, ttl: Duration) {
        for quote in self.prices.values_mut() {
            if quote.fresh_at.is_some_and(|at| now.saturating_duration_since(at) > ttl) {
                quote.fresh_at = None;
                self.adl_dirty = true;
            }
        }
    }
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
    catalog: Option<InstrumentCatalog>,
    owners: Vec<(ExclusivePublisher, PendingCommands)>,
}

impl CommandOutput {
    fn open(client: &AeronClient, channel: &str) -> anyhow::Result<Self> {
        let epoch: u64 = std::env::var("LIQUIDATOR_EPOCH")?.parse()?;
        anyhow::ensure!(epoch > 0, "LIQUIDATOR_EPOCH must be positive");
        let batched = std::env::var("LIQUIDATOR_BATCH_COMMANDS").as_deref() == Ok("1");
        let catalog = match std::env::var(CATALOG_URL_ENV) {
            Ok(url) => {
                anyhow::ensure!(batched, "the instrument catalog requires LIQUIDATOR_BATCH_COMMANDS=1");
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
                Some(rt.block_on(InstrumentCatalog::load(&url))?)
            }
            Err(std::env::VarError::NotPresent) => None,
            Err(error) => return Err(error.into()),
        };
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
            anyhow::ensure!(if batched { batch_capacity_using(payload, catalog.is_some()) > 0 }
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
            sent += queue.flush(self.batched, publisher.max_payload_length(), self.catalog.as_ref(),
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
            side: command.side.to_u8(),
            qty_lots: command.qty_lots,
        }
    }
}

impl PendingCommands {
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
                let count = batch_capacity_using(message_bytes, catalog.is_some()).min(records.len());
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
    fn adl_quote_expiry_never_discards_the_last_force_liquidation_price() {
        let now = Instant::now();
        let mut quotes = DirectMarks::default();
        let btc = [1; 16];
        let eth = [2; 16];
        quotes.update(btc, Some(80), 100, Some(now - Duration::from_secs(3)));
        quotes.update(eth, Some(90), 200, Some(now));
        quotes.expire_adl(now, Duration::from_secs(1));
        assert_eq!(quotes.adl_price(&btc), None);
        assert_eq!(quotes.adl_price(&eth), Some(90));
        assert_eq!(quotes.last_price(&btc), Some(80));
        assert_eq!(quotes.update(btc, Some(120), 99, Some(now)), None);
        assert_eq!(quotes.last_price(&btc), Some(80));
        quotes.invalidate_adl();
        assert_eq!(quotes.adl_price(&eth), None);
        assert_eq!(quotes.last_price(&eth), Some(90));
    }

    #[test]
    fn a_blocked_oms_keeps_all_distinct_liquidations_and_others_can_publish() {
        use liquidator::command::LiquidationBatch;
        use lightning_domain::risk::PositionSide;
        let command = LiquidationCommand {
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
