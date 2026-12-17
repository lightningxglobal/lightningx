//! The OMS side of the external liquidator: command intake and ADL revalidation.
use crate::entry::rest::UserTxRegistry;
use crate::gateway_link::{UserLock, user_state_lock};
use aeron_wrapper::AeronClient;
use lightning_domain::risk::{AccountSnapshot, AdlReservation, RiskEngine, RiskStatus, assessment::AccountAssessment, engine::AdlClose};
use lightning_domain::symbol_rules::SymbolRules;
use lightning_storage::pg::adl::{AdlPostedLeg, AdlProjection};
use lightning_transport::aeron::aeron_channels::aeron_dir;
use lightning_transport::wire::persist_event::{AdlPreparePayload, PersistFrame, pack_str, unpack_str};
use lightning_transport::wire::ws_sbe::PerpPositionUpdate;
use liquidator::{MarginMode, Position, wire::AccountFrame};
use liquidator::catalog::InstrumentCatalog;
use liquidator::channel::term_channel;
use liquidator::command::{LiquidationCommand, command_backlog_slots};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;

fn snapshot(
    engine: &RiskEngine, symbols: &[([u8; 16], i64)], owner: u16, owner_epoch: u64,
    sequence: u64, user_id: i64, max_age: Option<Duration>, adl_inputs: bool,
) -> Option<AccountFrame> {
    let acct = engine.accounts.get(&user_id)?;
    let cash_atoms = acct.cash();
    let used_margin = acct.used_margin;
    let account_version = acct.version.load(Ordering::Relaxed);
    drop(acct);
    let mut positions = Vec::new();
    for &(symbol, notional_scale) in symbols {
        let instrument = lightning_transport::wire::instruments::id_of(&symbol);
        for kind in lightning_model::MarginKind::ALL {
            let Some(p) = engine.positions.get(&(user_id, instrument, kind)).map(|p| p.clone()) else { continue };
            let mark_ticks = match max_age {
                Some(max_age) => engine.liquidation_mark_ticks(instrument, max_age),
                None => engine.last_posted_mark_ticks(instrument),
            };
            let mode = MarginMode::from_kind(kind, p.initial_margin);
            positions.push(Position { symbol, mode, side: p.side,
                qty_lots: p.qty_lots, entry_ticks: p.entry_price_ticks, cost_atoms: Some(p.cost_atoms),
                initial_margin_atoms: Some(p.initial_margin), notional_scale,
                mark_ticks, maintenance_atoms: p.maintenance_margin,
                liquidation_remainder: p.liquidation_remainder,
                bankruptcy_ticks: (adl_inputs && p.bankruptcy_price_ticks > 0).then_some(p.bankruptcy_price_ticks) });
        }
    }
    // A zero-margin position can be missing without changing the margin total.
    let complete_for_adl = adl_inputs && engine.symbol_position_index.iter().all(|holders|
        lightning_model::MarginKind::ALL.into_iter().all(|kind|
            !holders.contains(&(user_id, kind)) || positions.iter().any(|position|
                position.mode.kind() == Some(kind) &&
                lightning_transport::wire::instruments::id_of(&position.symbol) == *holders.key())));
    Some(AccountFrame { owner, owner_epoch, sequence, user_id, trading_account_no: 0,
        account_version, cash_atoms, used_margin_atoms: complete_for_adl.then_some(used_margin), positions })
}

fn configured_symbols(configured: &str) -> Vec<([u8; 16], i64)> {
    let mut symbols: Vec<_> = configured.split(',').map(str::trim).filter(|s| !s.is_empty())
        .map(|s| (pack_str(s), SymbolRules::for_symbol(s).notional_scale)).collect();
    symbols.sort_unstable_by_key(|(symbol, _)| *symbol);
    symbols.dedup_by_key(|(symbol, _)| *symbol);
    symbols
}

pub(super) struct CommandTransport {
    channel: String,
    pub slots: usize,
    catalog: InstrumentCatalog,
    policy: crate::catalog::View,
}

impl CommandTransport {
    pub fn configured(orders: Option<&crate::catalog::Orders>) -> anyhow::Result<Option<Self>> {
        let channel = match std::env::var("LIQUIDATOR_COMMAND_CHANNEL") {
            Ok(value) => value,
            Err(std::env::VarError::NotPresent) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let (channel, term_bytes) = term_channel(&channel)?;
        let orders = orders.ok_or_else(|| anyhow::anyhow!("external liquidation requires CATALOG_CONFIG"))?;
        let catalog = InstrumentCatalog::approved(&orders.approved)?;
        let slots = command_backlog_slots(term_bytes, true, true);
        Ok(Some(Self { channel, slots, catalog, policy: orders.view.clone() }))
    }
}

pub(super) struct CommandInput {
    policy: crate::catalog::View,
    pub queue: Arc<crossbeam_queue::ArrayQueue<liquidator::command::LiquidationCommand>>,
    pub ready: Arc<tokio::sync::Notify>,
    pub batched: bool,
    shard: u16,
    count: u16,
    owner_epoch: u64,
    decision_epoch: u64,
    symbols: Vec<([u8; 16], i64)>,
    max_age: Duration,
}

impl CommandInput {
    pub async fn start(transport: CommandTransport, shard: u16, count: u16, configured: &str, max_age: Duration) -> anyhow::Result<Self> {
        let CommandTransport { channel, slots, catalog, policy } = transport;
        let owner_epoch = std::env::var("LIQUIDATOR_OWNER_EPOCH")?.parse()?;
        let decision_epoch = std::env::var("LIQUIDATOR_EPOCH")?.parse()?;
        anyhow::ensure!(owner_epoch > 0 && decision_epoch > 0, "invalid liquidator epochs");
        let symbols = configured_symbols(configured);
        let queue = Arc::new(crossbeam_queue::ArrayQueue::new(slots));
        tracing::info!(shard, slots, payload_bytes = slots * size_of::<LiquidationCommand>(),
            "liquidator command backlog allocated");
        let send = Arc::clone(&queue);
        let ready = Arc::new(tokio::sync::Notify::new());
        let notify = Arc::clone(&ready);
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new().name("liq-command".into()).spawn(move || {
            let run = || -> anyhow::Result<()> {
                let client = AeronClient::new(&aeron_dir())?;
                use liquidator::command::{LiquidationBatch, LiquidationCommand,
                    MAX_BATCH_RECORDS, batch_stream};
                let poll_fragments = 4;
                // A poll can finish at most one batch per consumed fragment.
                let required = poll_fragments * MAX_BATCH_RECORDS;
                let stream = batch_stream(shard);
                let route = |cmd: LiquidationCommand| {
                    if cmd.owner == shard && cmd.owner_epoch == owner_epoch
                        && cmd.liquidator_epoch == decision_epoch
                        && cmd.user_id % i64::from(count) == i64::from(shard) {
                        assert!(send.push(cmd).is_ok(), "liquidator receiver exceeded its poll reservation");
                    }
                };
                let rejected_batch = std::cell::Cell::new(false);
                let mut sub = client.add_local_subscription(&channel, stream, poll_fragments, |bytes| {
                    if let Some(batch) = LiquidationBatch::decode_using(bytes, Some(&catalog)) {
                        if batch.owner == shard && batch.owner_epoch == owner_epoch
                            && batch.liquidator_epoch == decision_epoch {
                            batch.commands().for_each(&route);
                            if batch.unknown_instruments != 0 { rejected_batch.set(true); }
                        }
                    } else {
                        rejected_batch.set(true);
                    }
                })?;
                ready_tx.send(())?;
                let mut last_warning = None::<std::time::Instant>;
                loop {
                    client.do_work();
                    if send.capacity() - send.len() >= required && sub.poll() > 0 {
                        notify.notify_one();
                    } else {
                        std::thread::sleep(Duration::from_micros(100));
                    }
                    if rejected_batch.replace(false)
                        && last_warning.is_none_or(|warned| warned.elapsed() >= Duration::from_secs(60)) {
                        tracing::warn!(shard, "rejected an invalid liquidation batch or unknown instrument ID");
                        last_warning = Some(std::time::Instant::now());
                    }
                }
            };
            if let Err(e) = run() { tracing::error!(error = %e, "liquidator command receiver stopped"); }
        })?;
        ready_rx.recv()?;
        Ok(Self { policy, queue, ready, batched: true, shard, count, owner_epoch, decision_epoch, symbols, max_age })
    }

    pub fn next_before_maintenance(
        &self, deferred: &mut Option<LiquidationCommand>, now: tokio::time::Instant, maintenance_at: tokio::time::Instant,
    ) -> Option<LiquidationCommand> {
        if now >= maintenance_at {
            return None;
        }
        deferred.take().or_else(|| self.queue.pop())
    }

    /// Caller holds the user's state lock until the IOC enters the matching queue.
    pub fn recheck(&self, engine: &RiskEngine, cmd: &liquidator::command::LiquidationCommand)
        -> Option<lightning_domain::risk::LiquidationEvent> {
        self.recheck_current(engine, cmd, false)
    }

    /// A validated instruction can outlive its initial account version while the
    /// OMS cancels orders. Reassess the current positions with the latest marks.
    pub fn recheck_after_cancel(&self, engine: &RiskEngine, cmd: &LiquidationCommand)
        -> Option<lightning_domain::risk::LiquidationEvent> {
        self.recheck_current(engine, cmd, true)
    }

    fn recheck_current(&self, engine: &RiskEngine, cmd: &LiquidationCommand, after_cancel: bool)
        -> Option<lightning_domain::risk::LiquidationEvent> {
        if cmd.user_id % i64::from(self.count) != i64::from(self.shard)
            || engine.adl_account_reserved(cmd.user_id) {
            return None;
        }
        let current = snapshot(engine, &self.symbols, self.shard, self.owner_epoch, cmd.sequence,
            cmd.user_id, None, false)?;
        if !self.policy.allows_liquidation(&current.positions, &cmd.symbol, Some(cmd.mode), false) {
            return None;
        }
        let account_version = if after_cancel { current.account_version } else { cmd.account_version };
        let qty_lots = LiquidationCommand { account_version, ..*cmd }
            .rechecked_lots(&current, self.decision_epoch)?;
        let instrument = lightning_transport::wire::instruments::id_of(&cmd.symbol);
        let position = engine.positions.get(&(cmd.user_id, instrument, cmd.mode))?;
        Some(lightning_domain::risk::LiquidationEvent { margin_mode: cmd.mode, user_id: cmd.user_id, instrument_id: lightning_transport::wire::instruments::id_of(&cmd.symbol),
            side: position.side, qty_lots, liq_price_ticks: position.liquidation_price_ticks })
    }

    // Another proposal may have arrived while this account was busy.
    // Only rearm after the original leg is gone, never spin on an unfilled IOC.
    pub fn finish_ioc(&self, engine: &RiskEngine, key: lightning_domain::risk::PositionKey) -> bool {
        self.release_liquidation(engine, key.0) && !engine.positions.contains_key(&key)
    }

    /// Closing a tranche can rearm the old status before the account is safe.
    /// The owner checks current exposure under its state lock before unfreezing.
    pub fn release_liquidation(&self, engine: &RiskEngine, user: i64) -> bool {
        let Some(current) = snapshot(engine, &self.symbols, self.shard, self.owner_epoch, 0,
            user, Some(self.max_age), false) else { return false };
        let restricted = !liquidator::assess(current.cash_atoms, &current.positions).is_empty();
        if let Some(mut account) = engine.accounts.get_mut(&user) {
            if restricted {
                account.status = RiskStatus::LiquidationPending;
            } else if matches!(account.status,
                RiskStatus::Liquidating | RiskStatus::LiquidationPending | RiskStatus::Bankruptcy)
            {
                account.status = if current.positions.is_empty() { RiskStatus::Normal } else { RiskStatus::MarginCall };
            }
            account.liquidation_blocked = false;
        }
        restricted
    }
}

type PositionKey = (i64, u16, [u8; 16], lightning_model::MarginKind);

pub(super) enum LiquidationSequences {
    Legacy { sequence: u64, symbols: HashSet<([u8; 16], lightning_model::MarginKind)> },
    Batch(HashMap<PositionKey, u64>),
}

impl LiquidationSequences {
    pub(super) fn new(batched: bool) -> Self {
        if batched {
            Self::Batch(HashMap::new())
        } else {
            Self::Legacy { sequence: 0, symbols: HashSet::new() }
        }
    }

    fn key(command: LiquidationCommand) -> PositionKey {
        (command.user_id, command.trading_account_no, command.symbol, command.mode)
    }

    pub(super) fn accept(&self, command: LiquidationCommand) -> bool {
        match self {
            Self::Legacy { sequence, symbols } => command.sequence > *sequence
                || (command.sequence == *sequence && !symbols.contains(&(command.symbol, command.mode))),
            Self::Batch(submitted) => command.sequence == 0 || submitted.get(&Self::key(command))
                .is_none_or(|&sequence| command.sequence > sequence),
        }
    }

    pub(super) fn record_submitted(&mut self, command: LiquidationCommand) {
        if command.sequence == 0 { return; }
        match self {
            Self::Legacy { sequence, symbols } => {
                if command.sequence > *sequence {
                    *sequence = command.sequence;
                    symbols.clear();
                }
                if command.sequence == *sequence {
                    symbols.insert((command.symbol, command.mode));
                }
            }
            Self::Batch(submitted) => {
                submitted.insert(Self::key(command), command.sequence);
            }
        }
    }
}

#[derive(sqlx::FromRow)]
struct AdlOwnerCase {
    margin_mode: i16,
    symbol: String,
    ioc_order_id: String,
    bankrupt_user_id: i64,
    bankrupt_epoch: String,
    decision_epoch: String,
    user_id: i64,
    owner_epoch: String,
    version: String,
    side: i16,
    qty_lots: i64,
    bankrupt: bool,
    settlement_price_ticks: Option<i64>,
    settlement_plan: Option<sqlx::types::Json<serde_json::Value>>,
}

#[derive(Debug, PartialEq, Eq)]
enum AdlCheck {
    Eligible(Option<AdlProjection>),
    SetPrice(i64),
    Retry,
    Abort,
}

fn project_adl_account(account: &AccountFrame, symbol: [u8; 16], mode: lightning_model::MarginKind, close: &AdlClose) -> Option<AdlProjection> {
    let mut equity = i128::from(close.cash_atoms);
    let mut assessment = AccountAssessment::new(close.cash_atoms);
    let mut worst = RiskStatus::Normal;
    for mut position in account.positions.iter().copied() {
        if position.symbol == symbol && position.mode.kind() == Some(mode) {
            let Some(remaining) = &close.remaining_position else { continue };
            position.qty_lots = remaining.qty_lots;
            position.cost_atoms = Some(remaining.cost_atoms);
            position.maintenance_atoms = remaining.maintenance_margin;
            if matches!(position.mode, MarginMode::Isolated { .. }) {
                position.mode = MarginMode::Isolated { collateral_atoms: remaining.initial_margin };
            }
        }
        let pnl = position.unrealized_pnl()?;
        equity += i128::from(pnl);
        match position.mode {
            MarginMode::Cross => assessment.add_cross(pnl, position.maintenance_atoms),
            MarginMode::Isolated { collateral_atoms } => {
                let status = assessment.add_isolated(collateral_atoms, pnl, position.maintenance_atoms);
                worst = [worst, status].into_iter().max_by_key(|s| s.to_u8())?;
            }
            MarginMode::Portfolio => return None,
        }
    }
    let status = [worst, assessment.cross_status()].into_iter().max_by_key(|s| s.to_u8())?;
    // Match update_external_admission so a deposit can reopen admission.
    let status = match status {
        RiskStatus::Bankruptcy => RiskStatus::LiquidationPending,
        other => other,
    };
    Some(AdlProjection { equity_atoms: i64::try_from(equity).ok()?, status: status.as_db_str().to_owned() })
}

impl AdlOwnerCase {
    fn reservation(&self) -> Option<AdlReservation> {
        Some(AdlReservation { mode: lightning_model::MarginKind::from_code(self.margin_mode.try_into().ok()?)?, instrument_id: lightning_transport::wire::instruments::id_of(&pack_str(&self.symbol)), bankrupt_user_id: self.bankrupt_user_id,
            bankrupt_epoch: self.bankrupt_epoch.parse().ok()?, ioc_order_id: self.ioc_order_id.parse().ok()?,
            bankrupt: self.bankrupt })
    }

    fn ledger_preparation(
        &self, engine: &RiskEngine, reservation: AdlReservation, shard: u16, epoch: u64, decision_epoch: u64,
    ) -> Option<PersistFrame> {
        let (account_version, cash_atoms, used_margin_atoms) = {
            let account = engine.accounts.get(&self.user_id)?;
            (account.version.load(Ordering::Relaxed), account.cash(), account.used_margin)
        };
        let position = engine.positions.get(&(self.user_id, reservation.instrument_id, reservation.mode))?;
        if self.version.parse::<u64>() != Ok(account_version) {
            return None;
        }
        Some(PersistFrame::adl_prepare(AdlPreparePayload {
            symbol: lightning_transport::wire::instruments::symbol_bytes(reservation.instrument_id),
            user_id: self.user_id,
            bankrupt_user_id: reservation.bankrupt_user_id,
            ioc_order_id: reservation.ioc_order_id,
            bankrupt_epoch: reservation.bankrupt_epoch,
            owner_epoch: epoch,
            decision_epoch,
            account_version,
            price_ticks: self.settlement_price_ticks?,
            qty_lots: self.qty_lots,
            cash_atoms,
            used_margin_atoms,
            position_lots: position.qty_lots,
            cost_atoms: position.cost_atoms,
            position_margin_atoms: position.initial_margin,
            owner: shard,
            position_side: position.side.to_u8(),
            bankrupt: u8::from(reservation.bankrupt),
            margin_mode: reservation.mode as u8, _pad: [0; 3],
        }))
    }

    fn recheck(
        &self, policy: &crate::catalog::View, engine: &RiskEngine, symbols: &[([u8; 16], i64)],
        shard: u16, epoch: u64, decision_epoch: u64, max_age: Duration,
    ) -> AdlCheck {
        use lightning_domain::risk::PositionSide;
        use liquidator::Decision;

        let (Ok(owner_epoch), Ok(case_decision_epoch)) = (
            self.owner_epoch.parse::<u64>(),
            self.decision_epoch.parse::<u64>(),
        ) else {
            return AdlCheck::Retry;
        };
        if owner_epoch > epoch || case_decision_epoch > decision_epoch {
            return AdlCheck::Retry;
        }
        if owner_epoch < epoch || case_decision_epoch < decision_epoch {
            return AdlCheck::Abort;
        }
        let plan = if let Some(plan) = &self.settlement_plan {
            let Ok(plan) = liquidator::adl::SettlementPlan::deserialize(&plan.0) else {
                return AdlCheck::Abort;
            };
            Some(plan)
        } else {
            None
        };
        let symbol = pack_str(&self.symbol);
        if !symbols.iter().any(|(s, _)| *s == symbol) {
            return AdlCheck::Abort;
        }
        let Some(account) = snapshot(engine, symbols, shard, epoch, 1, self.user_id, Some(max_age),
            true) else {
            return AdlCheck::Abort;
        };
        let Some(reservation) = self.reservation() else { return AdlCheck::Abort };
        let mode = reservation.mode;
        if !policy.allows_liquidation(&account.positions, &symbol, Some(mode), true) {
            return AdlCheck::Abort;
        }
        if self.version.parse::<u64>() != Ok(account.account_version) {
            return AdlCheck::Abort;
        }
        let Some(position) = account.positions.iter().find(|p| p.symbol == symbol && p.mode.kind() == Some(mode)) else {
            return AdlCheck::Abort;
        };
        if position.mode == MarginMode::Cross && account.used_margin_atoms.is_none() {
            return AdlCheck::Retry;
        }
        let expected_side = u8::try_from(self.side).ok().and_then(PositionSide::from_u8);
        let direction_matches = expected_side.is_some_and(|side| (position.side == side) == self.bankrupt);
        if !direction_matches || self.qty_lots <= 0 || self.qty_lots > position.qty_lots {
            return AdlCheck::Abort;
        }

        let decisions = liquidator::assess(account.cash_atoms, &account.positions);
        if position.mark_ticks.is_none() || decisions.iter().any(|d| {
            matches!(d, Decision::MissingMark { symbol: missing } if
                position.mode == MarginMode::Cross && account.positions.iter()
                    .any(|p| p.symbol == *missing && p.mode == MarginMode::Cross))
        }) {
            return AdlCheck::Retry;
        }
        let settle_ticks = if self.bankrupt {
            let still_bankrupt = decisions.iter().any(|d| matches!(d,
                Decision::Liquidate { symbol: breached, status: RiskStatus::Bankruptcy, mode: kind } if *breached == symbol && *kind == mode));
            let remainder_matches = position.liquidation_remainder.is_some_and(|r|
                Ok(r.order_id) == self.ioc_order_id.parse::<u64>() && r.qty_lots >= self.qty_lots);
            if !still_bankrupt || !remainder_matches {
                return AdlCheck::Abort;
            }
            let Some(price) = liquidator::adl::adl_settlement_price_ticks(&account, position) else {
                return AdlCheck::Abort;
            };
            if self.settlement_price_ticks.is_some_and(|agreed| agreed != price) {
                return AdlCheck::Abort;
            }
            price
        } else {
            let distressed = decisions.iter().any(|d| matches!(d,
                Decision::Liquidate { symbol: breached, mode: kind, .. } if *breached == symbol && *kind == mode));
            if distressed || !position.unrealized_pnl().is_some_and(|pnl| pnl > 0) {
                return AdlCheck::Abort;
            }
            let Some(price) = self.settlement_price_ticks else { return AdlCheck::Retry };
            price
        };
        let rules = SymbolRules::for_symbol(&self.symbol);
        let Some(preview) = engine.preview_close_for((self.user_id, reservation.instrument_id, mode), position.side, self.qty_lots,
            settle_ticks, self.bankrupt, rules.notional_scale, rules.maintenance_rate_bps) else {
            return AdlCheck::Abort;
        };
        if !self.bankrupt && (preview.realized_pnl_atoms < 0 || preview.insurance_delta_atoms < 0) {
            return AdlCheck::Abort;
        }
        let projection = if let Some(plan) = plan {
            let expected = if self.bankrupt { plan.bankrupt } else { plan.counterparty };
            let remaining = preview.remaining_position.as_ref();
            if self.settlement_price_ticks != Some(plan.price_ticks) || account.used_margin_atoms.is_none()
                || position.cost_atoms.and_then(|cost| cost.checked_sub(remaining.map_or(0, |p| p.cost_atoms)))
                    != Some(expected.cost_reduction_atoms)
                || position.initial_margin_atoms.and_then(|margin| margin.checked_sub(remaining.map_or(0, |p| p.initial_margin)))
                    != Some(expected.margin_release_atoms)
                || preview.realized_pnl_atoms != expected.realized_pnl_atoms
                || preview.cash_atoms.checked_sub(account.cash_atoms) != Some(expected.cash_delta_atoms)
                || preview.insurance_delta_atoms != expected.insurance_delta_atoms
            {
                return AdlCheck::Abort;
            }
            let Some(projection) = project_adl_account(&account, symbol, mode, &preview) else { return AdlCheck::Retry };
            Some(projection)
        } else {
            None
        };
        if self.bankrupt && self.settlement_price_ticks.is_none() {
            AdlCheck::SetPrice(settle_ticks)
        } else {
            AdlCheck::Eligible(projection)
        }
    }
}

async fn expire_adl(
    pool: &sqlx::PgPool, shard: u16, epoch: u64, decision_epoch: u64, restarting: bool,
) -> anyhow::Result<()> {
    // A process with an older epoch cannot cancel a newer owner's preparation.
    sqlx::query(
        "UPDATE adl_cases SET status = 'aborted'
         WHERE status = 'pending' AND decision_epoch <= $3::text::numeric
           AND ((bankrupt_owner = $1 AND bankrupt_epoch <= $2::text::numeric
                 AND bankrupt_prepared_until IS NOT NULL AND ($4 OR bankrupt_prepared_until <= clock_timestamp()))
             OR (counterparty_owner = $1 AND counterparty_epoch <= $2::text::numeric
                 AND counterparty_prepared_until IS NOT NULL AND ($4 OR counterparty_prepared_until <= clock_timestamp())))",
    ).bind(shard as i16).bind(epoch.to_string()).bind(decision_epoch.to_string())
        .bind(restarting).execute(pool).await?;
    Ok(())
}

pub(super) async fn invalidate_old_adl_preparations(pool: &sqlx::PgPool, shard: u16) -> anyhow::Result<()> {
    if let (Ok(owner), Ok(decision)) = (std::env::var("LIQUIDATOR_OWNER_EPOCH"), std::env::var("LIQUIDATOR_EPOCH")) {
        expire_adl(pool, shard, owner.parse()?, decision.parse()?, true).await?;
    }
    // The shard lock is already held. If this process cannot cancel a
    // prior owner's preparation, admission waits for the database deadline.
    while sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM adl_cases WHERE status = 'pending'
            AND ((bankrupt_owner = $1 AND bankrupt_prepared_until > clock_timestamp())
              OR (counterparty_owner = $1 AND counterparty_prepared_until > clock_timestamp())))",
    ).bind(shard as i16).fetch_one(pool).await? {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}

pub(super) fn start_adl_revalidation(
    policy: crate::catalog::View,
    pool: Arc<sqlx::PgPool>, engine: Arc<RiskEngine>, locks: Arc<[UserLock]>, user_tx: Arc<UserTxRegistry>,
    shard: u16, count: u16, configured: &str, max_age: Duration,
    pending_orders: Arc<dashmap::DashMap<u64, lightning_transport::OrderMeta>>,
    open_orders: Arc<dashmap::DashMap<u64, super::OrderRuntimeMeta>>,
    persist: Arc<crossbeam_queue::ArrayQueue<PersistFrame>>,
) -> anyhow::Result<()> {
    let insured = std::env::var_os("INSURANCE_FUND_CONFIG").is_some();
    if !insured && std::env::var("LIQUIDATOR_VALIDATE_ADL").as_deref() != Ok("1") {
        return Ok(());
    }
    let epoch: u64 = std::env::var("LIQUIDATOR_OWNER_EPOCH")?.parse()?;
    let decision_epoch: u64 = std::env::var("LIQUIDATOR_EPOCH")?.parse()?;
    anyhow::ensure!(epoch > 0 && decision_epoch > 0, "invalid ADL epochs");
    let symbols = configured_symbols(configured);
    let prepare = insured || std::env::var("LIQUIDATOR_PREPARE_ADL").as_deref() == Ok("1");
    tokio::spawn(async move {
        use crate::risk::adl_reservation::{self, HeldAdl};
        let mut held: HashMap<i64, HeldAdl> = HashMap::new();
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let preparation_cut = if prepare {
                if let Err(error) = expire_adl(&pool, shard, epoch, decision_epoch, false).await {
                    tracing::error!(%error, "OMS could not expire ADL preparations");
                    continue;
                }
                // Retry ambiguous writes by canceling the same pending case. A
                // committed decision wins and keeps the reservation in place.
                for (&user, hold) in &mut held {
                    if hold.uncertain && adl_reservation::abort(&pool, user, hold.reservation).await.is_ok() {
                        hold.uncertain = false;
                    }
                }
                match adl_reservation::preparation_results(&pool, &held, shard, epoch, decision_epoch).await {
                    Ok(results) => for (user, aborted, receipt) in results {
                        let hold = held.get_mut(&user).expect("held ADL user");
                        hold.prepare = None;
                        if !aborted && receipt.is_none() { continue; }
                        let lock = user_state_lock(&locks, user);
                        let guard = lock.state.lock()
                            .unwrap_or_else(|poison| poison.into_inner());
                        let position = if let Some(sqlx::types::Json(leg)) = receipt {
                            let Some(position) = install_receipt(&engine, user, hold.reservation, &leg) else {
                                drop(guard);
                                if !hold.reported_receipt_mismatch {
                                    tracing::error!(user, ioc_order_id = hold.reservation.ioc_order_id,
                                        "OMS held account does not match its committed ADL receipt");
                                    hold.reported_receipt_mismatch = true;
                                }
                                continue;
                            };
                            Some(position)
                        } else {
                            engine.release_adl_account(user, hold.reservation);
                            None
                        };
                        let mode = hold.reservation.mode;
                        held.remove(&user);
                        drop(guard);
                        if let Some(position) = position {
                            let symbol = position.symbol;
                            tokio::join!(
                                push_adl_update(&engine, &user_tx, lock, user, position),
                                crate::risk::risk_persist::refresh_liquidator(
                                    &engine, &persist, &lock.state, user, Some((&symbol, mode)),
                                ),
                            );
                        }
                    },
                    Err(error) => {
                        tracing::error!(%error, "OMS could not reconcile ADL reservations");
                        continue;
                    }
                }
                // An earlier transfer can have released its user lock before
                // reaching the writer. Retry the original record until that
                // ledger change arrives and preparation is confirmed.
                for hold in held.values() {
                    if let Some(frame) = hold.prepare && persist.push(frame).is_err() {
                        break;
                    }
                }
                match sqlx::query_scalar::<_, chrono::DateTime<chrono::Utc>>(
                    "SELECT clock_timestamp() + interval '2 seconds'"
                ).fetch_one(&*pool).await {
                    Ok(deadline) => Some(deadline),
                    Err(error) => {
                        tracing::error!(%error, "OMS could not establish ADL preparation deadline");
                        continue;
                    }
                }
            } else {
                None
            };
            let rows = sqlx::query_as::<_, AdlOwnerCase>(
                "SELECT symbol, ioc_order_id::text, bankrupt_user_id, bankrupt_epoch::text,
                        decision_epoch::text, bankrupt_user_id AS user_id,
                        bankrupt_epoch::text AS owner_epoch, bankrupt_version::text AS version,
                        bankrupt_side AS side, qty_lots, true AS bankrupt, settlement_price_ticks, settlement_plan, bankrupt_mode AS margin_mode
                 FROM adl_cases_readable WHERE status = 'pending' AND bankrupt_owner = $1
                 UNION ALL
                 SELECT symbol, ioc_order_id::text, bankrupt_user_id, bankrupt_epoch::text,
                        decision_epoch::text, counterparty_user_id, counterparty_epoch::text,
                        counterparty_version::text, bankrupt_side, qty_lots, false, settlement_price_ticks, settlement_plan, counterparty_mode
                 FROM adl_cases_readable WHERE status = 'pending' AND counterparty_owner = $1
                 ORDER BY ioc_order_id",
            ).bind(shard as i16).fetch_all(&*pool).await;
            let rows = match rows {
                Ok(rows) => rows,
                Err(error) => {
                    tracing::error!(%error, "OMS ADL case read failed");
                    continue;
                }
            };
            for row in rows {
                if row.user_id <= 0 || row.user_id % i64::from(count) != i64::from(shard) {
                    continue;
                }
                if engine.adl_account_reserved(row.user_id) {
                    continue;
                }
                let mut preparation = None;
                let result = {
                    let Ok(_guard) = user_state_lock(&locks, row.user_id).state.try_lock() else { continue };
                    let result = row.recheck(&policy, &engine, &symbols, shard, epoch, decision_epoch, max_age);
                    if let Some(expires_at) = preparation_cut
                        && let AdlCheck::Eligible(projection) = &result
                        && let Some(reservation) = row.reservation()
                        && engine.accounts.get(&row.user_id).is_some_and(|account| !account.liquidation_blocked)
                        && !pending_orders.iter().any(|order| order.user_id == row.user_id)
                        && !open_orders.iter().any(|order| order.user_id == row.user_id)
                    {
                        let frame = if row.settlement_plan.is_some() {
                            let Some(frame) = row.ledger_preparation(&engine, reservation, shard, epoch, decision_epoch)
                                else { continue };
                            Some(frame)
                        } else {
                            None
                        };
                        if engine.try_reserve_adl_account(row.user_id, reservation) {
                            preparation = Some((expires_at, reservation, frame, projection.clone()));
                        }
                    }
                    result
                };
                if let Some((expires_at, reservation, frame, projection)) = preparation {
                    let updated = sqlx::query(
                        "UPDATE adl_cases
                         SET bankrupt_prepared_until = CASE WHEN $6 THEN $7 ELSE bankrupt_prepared_until END,
                             counterparty_prepared_until = CASE WHEN $6 THEN counterparty_prepared_until ELSE $7 END,
                             bankrupt_projection = CASE WHEN $6 THEN $8 ELSE bankrupt_projection END,
                             counterparty_projection = CASE WHEN $6 THEN counterparty_projection ELSE $8 END
                         WHERE instrument_id = instrument_id_of($1) AND ioc_order_id = $2::text::numeric
                           AND bankrupt_user_id = $3 AND bankrupt_epoch = $4::text::numeric
                           AND decision_epoch = $5::text::numeric AND status = 'pending'
                           AND clock_timestamp() < $7
                           AND (CASE WHEN $6 THEN bankrupt_prepared_until ELSE counterparty_prepared_until END) IS NULL",
                    ).bind(&row.symbol).bind(&row.ioc_order_id)
                        .bind(row.bankrupt_user_id).bind(&row.bankrupt_epoch).bind(&row.decision_epoch)
                        .bind(row.bankrupt).bind(expires_at).bind(projection.map(sqlx::types::Json))
                        .execute(&*pool).await;
                    let uncertain = !matches!(&updated, Ok(result) if result.rows_affected() == 1);
                    let prepare = if uncertain { None } else { frame };
                    if let Some(frame) = prepare {
                        let _ = persist.push(frame);
                    }
                    held.insert(row.user_id, HeldAdl { reservation, uncertain, prepare, reported_receipt_mismatch: false });
                    if let Err(error) = updated {
                        tracing::error!(%error, "OMS ADL preparation outcome uncertain");
                    }
                    continue;
                }
                let query = match result {
                    AdlCheck::Abort => sqlx::query(
                        "UPDATE adl_cases SET status = 'aborted'
                         WHERE instrument_id = instrument_id_of($1) AND ioc_order_id = $2::text::numeric
                           AND bankrupt_user_id = $3 AND bankrupt_epoch = $4::text::numeric
                           AND decision_epoch = $5::text::numeric AND status = 'pending'",
                    ),
                    AdlCheck::SetPrice(_) => sqlx::query(
                        "UPDATE adl_cases SET settlement_price_ticks = $6
                         WHERE instrument_id = instrument_id_of($1) AND ioc_order_id = $2::text::numeric
                           AND bankrupt_user_id = $3 AND bankrupt_epoch = $4::text::numeric
                           AND decision_epoch = $5::text::numeric AND status = 'pending'
                           AND settlement_price_ticks IS NULL",
                    ),
                    AdlCheck::Eligible(_) | AdlCheck::Retry => continue,
                };
                let query = query.bind(&row.symbol).bind(&row.ioc_order_id)
                    .bind(row.bankrupt_user_id).bind(&row.bankrupt_epoch).bind(&row.decision_epoch);
                let query = if let AdlCheck::SetPrice(price) = result { query.bind(price) } else { query };
                if let Err(error) = query.execute(&*pool).await {
                    tracing::error!(%error, "OMS ADL case update failed");
                }
            }
        }
    });
    Ok(())
}

async fn push_adl_update(
    engine: &RiskEngine,
    user_tx: &UserTxRegistry,
    lock: &UserLock,
    user: i64,
    position: PerpPositionUpdate,
) {
    use tokio::sync::mpsc::error::TrySendError;

    let Some(tx) = user_tx.get(user) else { return };
    loop {
        // A later transfer or fill can run while the queue drains. Enqueue a
        // fresh balance while holding the user lock so it cannot go backward.
        let sent = {
            let _guard = lock.state.lock().unwrap_or_else(|poison| poison.into_inner());
            let Some(balance) = crate::risk::account_push::stored_frame(engine, user) else { return };
            tx.try_send((balance, 0))
        };
        match sent {
            Ok(()) => break,
            Err(TrySendError::Closed(_)) => return,
            Err(TrySendError::Full(_)) => tokio::task::yield_now().await,
        }
    }
    // Private position reason 1 denotes ADL. The reason follows the mandatory margin mode.
    let mut frame = position.encode();
    frame.push(1);
    let _ = tx.send((frame, 0)).await;
}

fn install_receipt(
    engine: &RiskEngine,
    user: i64,
    reservation: AdlReservation,
    leg: &AdlPostedLeg,
) -> Option<PerpPositionUpdate> {
    if user != leg.user_id || leg.margin_mode != reservation.mode as i16 { return None; }
    let (side, entry_price_ticks) = {
        let before = engine.positions.get(&(user, reservation.instrument_id, reservation.mode))?;
        (before.side, before.entry_price_ticks)
    };
    let account = AccountSnapshot {
        user_id: user, cash: leg.cash_atoms, equity: leg.equity_atoms, used_margin: leg.used_margin_atoms,
        order_margin: 0, version: u64::try_from(leg.version).ok()?, status: RiskStatus::from_db_str(&leg.status)?,
    };
    let position = (leg.position_lots, leg.position_cost_atoms, leg.position_margin_atoms);
    engine.install_adl_receipt(reservation, account, position, SymbolRules::for_symbol(unpack_str(&lightning_transport::wire::instruments::symbol_bytes(reservation.instrument_id))))?;
    Some(PerpPositionUpdate {
        margin_mode: reservation.mode,
        symbol: lightning_transport::wire::instruments::symbol_bytes(reservation.instrument_id),
        side: side.to_u8(),
        quantity_lots: leg.position_lots,
        entry_price_ticks: if leg.position_lots == 0 { 0 } else { entry_price_ticks },
        used_margin_atoms: leg.position_margin_atoms,
        account_version: account.version,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_model::Side;

    #[test]
    fn completed_ioc_rechecks_only_remaining_risk() {
        use lightning_model::MarginKind::{Cross, Isolated};
        let symbol = pack_str("BTC_USDT");
        let id = lightning_transport::wire::instruments::ensure(&symbol);
        let input = test_input(symbol);
        let engine = RiskEngine::new();
        let rules = SymbolRules::for_symbol("BTC_USDT");
        engine.initialize_account(7, 40);
        for mode in [Cross, Isolated] {
            engine.on_fill_for((7, id, mode), Side::Buy, 100, 2, 20, 0, rules.notional_scale, 10, rules.maintenance_rate_bps, 0);
        }
        engine.force_mark_price_for_test(id, 70);
        engine.set_mark_price(id, 70, rules.notional_scale);
        let key = (7, id, Isolated);
        for remaining in [true, false] {
            engine.set_liquidation_blocked(7, true);
            engine.on_fill_for(key, Side::Sell, 100, 1, 0, 0, rules.notional_scale, 10, rules.maintenance_rate_bps, 0);
            assert_eq!(input.finish_ioc(&engine, key), !remaining);
            assert!(!engine.accounts.get(&7).unwrap().liquidation_blocked);
        }
        engine.transfer_in(7, 100, |_| {}).unwrap();
        assert!(!input.finish_ioc(&engine, key));
    }

    #[test]
    fn liquidation_rechecks_position_after_an_ordinary_fill_during_cancel() {
        let symbol = pack_str("BTC_USDT");
        let input = test_input(symbol);
        let engine = RiskEngine::new();
        let user = 7;
        let rules = SymbolRules::for_symbol("BTC_USDT");
        engine.initialize_account(user, 30);
        engine.on_fill(user, lightning_transport::wire::instruments::ensure(&symbol), Side::Buy, 100, 2, 20, rules.notional_scale, 10, rules.maintenance_rate_bps, 0);
        engine.force_mark_price_for_test(lightning_transport::wire::instruments::ensure(&symbol), 70);
        engine.set_mark_price(lightning_transport::wire::instruments::ensure(&symbol), 70, rules.notional_scale);
        let command = LiquidationCommand {
            mode: lightning_model::MarginKind::Cross,
            owner: 1, owner_epoch: 3, liquidator_epoch: 4, sequence: 0, user_id: user,
            trading_account_no: 0, account_version: engine.account_snapshot(user).unwrap().version,
            symbol, side: lightning_domain::risk::PositionSide::Long, qty_lots: 2,
        };
        assert_eq!(input.recheck(&engine, &command).unwrap().qty_lots, 2);
        let mut changed = test_input(symbol);
        changed.policy = crate::catalog::tests::view("OPEN");
        assert!(changed.recheck(&engine, &command).is_some());
        changed.policy = crate::catalog::tests::unapproved();
        assert!(changed.recheck(&engine, &command).is_none());
        assert!(changed.recheck_after_cancel(&engine, &command).is_none());
        engine.set_liquidation_blocked(user, true);
        assert_eq!(engine.check_and_reserve_margin(user, 1), Err(lightning_model::OrderReason::AccountRestricted));

        engine.on_fill(user, lightning_transport::wire::instruments::ensure(&symbol), Side::Sell, 70, 1, 0, rules.notional_scale, 10, rules.maintenance_rate_bps, 0);
        engine.account_snapshot(user).unwrap();
        assert_eq!(engine.insurance_fund_atoms.load(Ordering::Relaxed), 0);
        assert!(input.recheck(&engine, &command).is_none());
        assert_eq!(input.recheck_after_cancel(&engine, &command).unwrap().qty_lots, 1);
        input.release_liquidation(&engine, user);
        let account = engine.accounts.get(&user).unwrap();
        assert!(!account.liquidation_blocked);
        assert_eq!(account.status, RiskStatus::LiquidationPending);
        drop(account);

        engine.transfer_in(user, 100, |_| {}).unwrap();
        assert!(input.recheck_after_cancel(&engine, &command).is_none());
    }

    #[test]
    fn local_adl_skips_accounts_while_ordinary_orders_are_draining() {
        let engine = RiskEngine::new();
        let symbol = pack_str("BTC_USDT");
        let rules = SymbolRules::for_symbol("BTC_USDT");
        for (user, side) in [(7, Side::Buy), (8, Side::Sell), (9, Side::Sell)] {
            engine.initialize_account(user, 30);
            engine.on_fill(user, lightning_transport::wire::instruments::ensure(&symbol), side, 100, 1, 10, rules.notional_scale, 10, rules.maintenance_rate_bps, 0);
        }
        engine.set_account_status(7, RiskStatus::Bankruptcy);
        let run = || engine.run_adl(lightning_transport::wire::instruments::ensure(&symbol), rules.notional_scale, 10, rules.maintenance_rate_bps, |_| ());
        engine.set_liquidation_blocked(7, true);
        assert!(run().is_empty());
        engine.set_liquidation_blocked(7, false);
        engine.set_liquidation_blocked(8, true);
        let events = run();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].counterparty_user_id, 9);
        assert_eq!(engine.positions.get(&engine.legacy_key(8, lightning_transport::wire::instruments::ensure(&symbol))).unwrap().qty_lots, 1);
    }

    #[tokio::test]
    async fn partial_adl_push_retries_with_current_balance_after_queue_pressure() {
        use crate::risk::account_push::tests::connect;
        use lightning_transport::wire::ws_sbe::decode_trading_account_update;

        let user = 7;
        let symbol = pack_str("BTC_USDT");
        let rules = SymbolRules::for_symbol("BTC_USDT");
        let engine = RiskEngine::new();
        engine.initialize_account(user, 30);
        engine.on_fill(user, lightning_transport::wire::instruments::ensure(&symbol), Side::Sell, 100, 2, 20, rules.notional_scale, 10, rules.maintenance_rate_bps, 0);
        let reservation = AdlReservation { mode: lightning_model::MarginKind::Cross, instrument_id: lightning_transport::wire::instruments::ensure(&symbol), bankrupt_user_id: 5, bankrupt_epoch: 1, ioc_order_id: 11, bankrupt: false };
        assert!(engine.try_reserve_adl_account(user, reservation));
        let version = engine.account_snapshot(user).unwrap().version + 1;
        let leg = AdlPostedLeg {
            margin_mode: 1,
            user_id: user, version: version as i64, cash_atoms: 20, equity_atoms: 20,
            used_margin_atoms: 10, status: "normal".into(), position_lots: 1,
            position_cost_atoms: 100, position_margin_atoms: 10,
        };
        let mut wrong_mode = leg.clone();
        wrong_mode.margin_mode = 2;
        assert!(install_receipt(&engine, user, reservation, &wrong_mode).is_none());
        let position = install_receipt(&engine, user, reservation, &leg).unwrap();
        assert!(install_receipt(&engine, user, reservation, &leg).is_none());

        let registry = UserTxRegistry::new();
        let mut rx = connect(&registry, user, 1);
        registry.get(user).unwrap().try_send((vec![0], 0)).unwrap();
        let lock = UserLock::default();
        let queue = crossbeam_queue::ArrayQueue::new(1);
        let refresh = crate::risk::risk_persist::refresh_liquidator(
            &engine, &queue, &lock.state, user, Some((&symbol, reservation.mode)),
        );
        tokio::pin!(refresh);
        assert!(futures::poll!(refresh.as_mut()).is_pending());
        let pos = queue.pop().unwrap().refresh_state().unwrap().as_position_upsert().unwrap();
        assert_eq!((pos.qty_lots, pos.remainder_qty_lots), (1, 0));
        drop(lock.state.try_lock().expect("full queue must release user lock"));
        refresh.await;
        let account = queue.pop().unwrap().refresh_state().unwrap().as_risk_account_set().unwrap();
        assert_eq!((account.version, account.cash_atoms), (version, 20));

        let push = push_adl_update(&engine, &registry, &lock, user, position);
        tokio::pin!(push);
        assert!(futures::poll!(push.as_mut()).is_pending());
        {
            let _guard = lock.state.try_lock().expect("notification must release the user lock");
            engine.transfer_in(user, 25, |_| {}).unwrap();
        }
        assert_eq!(rx.try_recv().unwrap().0, vec![0]);

        let (_, (balance, position)) = tokio::time::timeout(Duration::from_secs(1), async {
            tokio::join!(push, async { (rx.recv().await.unwrap().0, rx.recv().await.unwrap().0) })
        }).await.unwrap();
        let (equity, available, used, _, _, _, _) = decode_trading_account_update(&balance).unwrap();
        assert_eq!((equity, available, used), (45, 35, 10));
        assert_eq!(position[0], 17);
        assert_eq!(position[1..17], symbol);
        assert_eq!(position[17], 1);
        assert_eq!(&position[50..], &[1, 1], "cross mode and ADL reason");
        assert_eq!(i64::from_le_bytes(position[18..26].try_into().unwrap()), 1);
        assert_eq!(i64::from_le_bytes(position[26..34].try_into().unwrap()), 100);
        assert_eq!(i64::from_le_bytes(position[34..42].try_into().unwrap()), 10);
        assert_eq!(u64::from_le_bytes(position[42..50].try_into().unwrap()), version);
    }

    #[test]
    fn legacy_sequence_stays_eligible_until_the_ioc_is_queued() {
        let command = LiquidationCommand {
            mode: lightning_model::MarginKind::Cross,
            owner: 1, owner_epoch: 2, liquidator_epoch: 3, sequence: 102,
            user_id: 5, trading_account_no: 0, account_version: 4, symbol: [1; 16],
            side: lightning_domain::risk::PositionSide::Long, qty_lots: 7,
        };
        let mut seen = LiquidationSequences::new(false);
        assert!(seen.accept(command));
        assert!(seen.accept(command), "temporary pressure must not consume the sequence");
        seen.record_submitted(command);
        assert!(!seen.accept(command));
        assert!(seen.accept(LiquidationCommand { symbol: [2; 16], ..command }));
        assert!(!seen.accept(LiquidationCommand { sequence: 101, ..command }));
    }

    fn test_input(symbol: [u8; 16]) -> CommandInput {
        CommandInput {
            policy: crate::catalog::View::Standalone,
            queue: Arc::new(crossbeam_queue::ArrayQueue::new(1)),
            ready: Arc::new(tokio::sync::Notify::new()),
            batched: true,
            shard: 1,
            count: 2,
            owner_epoch: 3,
            decision_epoch: 4,
            symbols: vec![(symbol, 1_000_000)],
            max_age: Duration::from_secs(5),
        }
    }

    #[test]
    fn a_full_input_stops_at_the_maintenance_deadline_and_then_resumes_in_order() {
        let input = test_input(pack_str("BTC_USDT"));
        let first = LiquidationCommand {
            mode: lightning_model::MarginKind::Cross,
            owner: 1, owner_epoch: 3, liquidator_epoch: 4, sequence: 11,
            user_id: 7, trading_account_no: 0, account_version: 2, symbol: input.symbols[0].0,
            side: lightning_domain::risk::PositionSide::Long, qty_lots: 1,
        };
        let second = LiquidationCommand { sequence: 12, ..first };
        input.queue.push(second).unwrap();
        let mut deferred = Some(first);
        let deadline = tokio::time::Instant::now();
        assert!(input.next_before_maintenance(&mut deferred, deadline, deadline).is_none());
        assert_eq!(deferred, Some(first));
        assert_eq!(input.queue.len(), 1);
        let next_deadline = deadline + Duration::from_millis(10);
        assert_eq!(input.next_before_maintenance(&mut deferred, deadline, next_deadline), Some(first));
        assert_eq!(input.next_before_maintenance(&mut deferred, deadline, next_deadline), Some(second));
    }

    #[test]
    fn a_deferred_ioc_is_rechecked_against_a_deposit() {
        let engine = RiskEngine::new();
        let symbol = pack_str("BTC_USDT");
        engine.initialize_account(7, 5);
        engine.on_fill(7, lightning_transport::wire::instruments::ensure(&symbol), Side::Buy, 100, 1, 10, 1_000_000, 10, 50, 0);
        engine.set_mark_price(lightning_transport::wire::instruments::ensure(&symbol), 90, 1_000_000);
        let input = test_input(symbol);
        let frame = snapshot(&engine, &input.symbols, 1, 3, 11, 7, Some(input.max_age), false).unwrap();
        let command = LiquidationCommand::new(&frame, &frame.positions[0], 4);
        assert!(input.recheck(&engine, &command).is_some());

        let priority = crate::runtime::PriorityOrders::new(1);
        let held = priority.try_reserve().unwrap();
        assert!(priority.try_reserve().is_none());
        engine.transfer_in(7, 100, |_| {}).unwrap();
        drop(held);

        let slot = priority.try_reserve().unwrap();
        assert!(input.recheck(&engine, &command).is_none());
        drop(slot);
        assert!(priority.is_empty());
        assert!(priority.try_reserve().is_some());
    }

    #[test]
    fn expired_feed_quote_survives_cancel_first_but_does_not_restore_admission() {
        let engine = RiskEngine::new();
        let symbol = pack_str("BTC_USDT");
        let input = test_input(symbol);
        engine.initialize_account(7, 5);
        engine.on_fill(7, lightning_transport::wire::instruments::ensure(&symbol), Side::Buy, 100, 1, 10, 1_000_000, 10, 50, 0);
        let frame = snapshot(&engine, &input.symbols, 1, 3, 11, 7, None, false).unwrap();
        let command = LiquidationCommand::new(&frame, &frame.positions[0], 4);
        assert!(input.recheck(&engine, &command).is_none(), "fill mark is not a feed quote");
        engine.set_mark_price(lightning_transport::wire::instruments::ensure(&symbol), 90, 1_000_000);
        assert!(input.recheck(&engine, &command).is_some());
        let older = std::time::Instant::now() - Duration::from_secs(45);
        engine.refresh_mark_observation(lightning_transport::wire::instruments::ensure(&symbol), older);
        engine.dispute_mark(lightning_transport::wire::instruments::ensure(&symbol));
        assert!(input.recheck_after_cancel(&engine, &command).is_some());
        input.release_liquidation(&engine, 7);
        engine.update_external_admission();
        assert_eq!(engine.accounts.get(&7).unwrap().status, RiskStatus::LiquidationPending);
    }

    #[test]
    fn batch_ioc_dedup_tracks_only_successful_submissions_per_position() {
        use lightning_domain::risk::PositionSide;
        use liquidator::command::LiquidationCommand;
        let first = LiquidationCommand {
            mode: lightning_model::MarginKind::Cross,
            owner: 1, owner_epoch: 2, liquidator_epoch: 3, sequence: 102,
            user_id: 5, trading_account_no: 0, account_version: 4, symbol: [1; 16],
            side: PositionSide::Long, qty_lots: 7,
        };
        let second = LiquidationCommand { sequence: 101, user_id: 7, ..first };
        let mut seen = LiquidationSequences::new(true);
        assert!(seen.accept(first));
        assert!(seen.accept(first), "a failed recheck or enqueue leaves the position eligible");
        seen.record_submitted(first);
        let isolated = LiquidationCommand { mode: lightning_model::MarginKind::Isolated, ..first };
        assert!(seen.accept(isolated));
        seen.record_submitted(isolated);
        assert!(!seen.accept(isolated));
        assert!(seen.accept(second), "another user on the same contract has its own sequence");
        seen.record_submitted(second);
        assert!(!seen.accept(second));
        assert!(!seen.accept(LiquidationCommand { sequence: 99, ..first }));
        assert!(seen.accept(LiquidationCommand { sequence: 103, ..first }));
        assert!(seen.accept(LiquidationCommand { symbol: [2; 16], ..first }));

        let v3 = LiquidationCommand { sequence: 0, ..first };
        assert!(seen.accept(v3), "v3 uses account rechecks and in-flight IOC state");
        seen.record_submitted(v3);
        assert!(!seen.accept(first), "v3 does not clear the legacy sequence bound");
    }

    #[test]
    fn a_cached_mark_command_cannot_replace_an_ioc_that_just_left_an_adl_remainder() {
        use lightning_domain::risk::{LiquidationRemainder, PositionSide};
        let engine = RiskEngine::new();
        let symbol = pack_str("BTC_USDT");
        engine.initialize_account(7, 5);
        engine.on_fill(7, lightning_transport::wire::instruments::ensure(&symbol), Side::Buy, 100, 1, 10, 1_000_000, 10, 50, 0);
        engine.set_mark_price(lightning_transport::wire::instruments::ensure(&symbol), 90, 1_000_000);
        let symbols = [(symbol, 1_000_000)];
        let read = |sequence| snapshot(&engine, &symbols, 1, 3, sequence, 7, Some(Duration::from_secs(5)), false).unwrap();
        let cached = read(11);
        let command = LiquidationCommand {
            sequence: 0, ..LiquidationCommand::new(&cached, &cached.positions[0], 4)
        };
        assert_eq!(command.rechecked_lots(&cached, 4), Some(1));
        let remainder = LiquidationRemainder { order_id: 88, qty_lots: 1 };
        engine.record_liquidation_remainder(7, lightning_transport::wire::instruments::ensure(&symbol), PositionSide::Long, remainder);
        let updated = read(12);
        assert_eq!(updated.positions[0].liquidation_remainder, Some(remainder));
        assert_eq!(command.rechecked_lots(&updated, 4), None);
        let retry = LiquidationCommand {
            sequence: 0, ..LiquidationCommand::new(&updated, &updated.positions[0], 4)
        };
        engine.record_liquidation_remainder(7, lightning_transport::wire::instruments::ensure(&symbol), PositionSide::Long, remainder);
        assert_eq!(retry.rechecked_lots(&read(13), 4), Some(1), "duplicate terminal reports keep the version");
    }

    #[test]
    fn partial_adl_projection_allows_external_admission_to_recover() {
        use lightning_domain::risk::PositionSide;

        let engine = RiskEngine::new();
        let symbol = pack_str("BTC_USDT");
        let scale = 1_000_000;
        engine.initialize_account(7, 20);
        engine.on_fill(7, lightning_transport::wire::instruments::ensure(&symbol), Side::Buy, 100, 2, 20, scale, 10, 50, 0);
        engine.set_mark_price(lightning_transport::wire::instruments::ensure(&symbol), 85, scale);
        let account = snapshot(&engine, &[(symbol, scale)], 1, 3, 1, 7, Some(Duration::from_secs(5)), true).unwrap();
        let preview = engine.preview_adl_close(7, lightning_transport::wire::instruments::ensure(&symbol), PositionSide::Long, 1, 90, true, scale, 50).unwrap();
        let projected = project_adl_account(&account, symbol, lightning_model::MarginKind::Cross, &preview).unwrap();
        assert_eq!(projected.equity_atoms, -5);
        assert_eq!(projected.status, RiskStatus::LiquidationPending.as_db_str());

        engine.on_fill(7, lightning_transport::wire::instruments::ensure(&symbol), Side::Sell, 90, 1, 0, scale, 10, 50, 0);
        engine.set_mark_price(lightning_transport::wire::instruments::ensure(&symbol), 85, scale);
        engine.set_account_status(7, RiskStatus::from_db_str(&projected.status).unwrap());
        engine.transfer_in(7, 20, |_| {}).unwrap();
        engine.update_external_admission();
        assert_eq!(engine.accounts.get(&7).unwrap().status, RiskStatus::Normal);
    }

    #[test]
    fn owner_revalidation_distinguishes_recovery_from_missing_mark() {
        use lightning_domain::risk::{LiquidationRemainder, PositionSide};
        let engine = RiskEngine::new();
        let symbol = pack_str("BTC_USDT");
        engine.initialize_account(7, 5);
        engine.on_fill(7, lightning_transport::wire::instruments::ensure(&symbol), Side::Buy, 100, 1, 10, 1_000_000, 10, 50, 0);
        engine.record_liquidation_remainder(7, lightning_transport::wire::instruments::ensure(&symbol), PositionSide::Long,
            LiquidationRemainder { order_id: 88, qty_lots: 1 });
        let mut case = AdlOwnerCase { margin_mode: 1, symbol: "BTC_USDT".into(), ioc_order_id: "88".into(),
            settlement_price_ticks: None, settlement_plan: None,
            bankrupt_user_id: 7, bankrupt_epoch: "3".into(), decision_epoch: "4".into(),
            user_id: 7, owner_epoch: "3".into(),
            version: engine.accounts.get(&7).unwrap().version.load(Ordering::Relaxed).to_string(),
            side: 0,
            qty_lots: 1, bankrupt: true };
        let symbols = [(symbol, 1_000_000)];
        let validate = |case: &AdlOwnerCase| case.recheck(&crate::catalog::View::Standalone, &engine, &symbols, 1, 3, 4, Duration::from_secs(5));
        assert_eq!(validate(&case), AdlCheck::Retry);
        engine.set_mark_price(lightning_transport::wire::instruments::ensure(&symbol), 90, 1_000_000);
        assert_eq!(validate(&case), AdlCheck::SetPrice(95));
        case.settlement_price_ticks = Some(89);
        assert_eq!(validate(&case), AdlCheck::Abort);
        case.settlement_price_ticks = Some(95);
        assert_eq!(validate(&case), AdlCheck::Eligible(None));
        let bankrupt_amounts = lightning_domain::risk::calc::AdlCloseAmounts {
            cost_reduction_atoms: 100, margin_release_atoms: 10, realized_pnl_atoms: -5,
            cash_delta_atoms: -5, insurance_delta_atoms: 0,
        };
        let plan = liquidator::adl::SettlementPlan {
            price_ticks: 95, bankrupt: bankrupt_amounts,
            counterparty: lightning_domain::risk::calc::AdlCloseAmounts {
                realized_pnl_atoms: 5, cash_delta_atoms: 5, insurance_delta_atoms: 0, ..bankrupt_amounts
            },
        };
        case.settlement_plan = Some(sqlx::types::Json(serde_json::to_value(plan).unwrap()));
        assert_eq!(validate(&case), AdlCheck::Eligible(Some(AdlProjection {
            equity_atoms: 0, status: "normal".to_owned(),
        })));
        case.settlement_plan.as_mut().unwrap().0["bankrupt"]["insurance_delta_atoms"] = (-4).into();
        assert_eq!(validate(&case), AdlCheck::Abort);
        case.settlement_plan = Some(sqlx::types::Json(serde_json::json!({
            "price_ticks": 95, "bankrupt": {}, "counterparty": {}
        })));
        assert_eq!(validate(&case), AdlCheck::Abort);
        case.settlement_plan = Some(sqlx::types::Json(serde_json::to_value(plan).unwrap()));

        engine.initialize_account(9, 100);
        engine.on_fill(9, lightning_transport::wire::instruments::ensure(&symbol), Side::Sell, 100, 1, 10, 1_000_000, 10, 50, 0);
        engine.set_mark_price(lightning_transport::wire::instruments::ensure(&symbol), 90, 1_000_000);
        let mut counterparty = AdlOwnerCase {
            margin_mode: 1,
            user_id: 9, bankrupt: false, settlement_price_ticks: None, settlement_plan: None,
            symbol: case.symbol.clone(), ioc_order_id: case.ioc_order_id.clone(),
            bankrupt_user_id: 7, bankrupt_epoch: "3".into(), decision_epoch: "4".into(),
            owner_epoch: "3".into(), version: "0".into(), side: 0, qty_lots: 1,
        };
        assert_eq!(validate(&counterparty), AdlCheck::Retry);
        counterparty.settlement_price_ticks = Some(95);
        assert_eq!(validate(&counterparty), AdlCheck::Eligible(None));
        counterparty.settlement_plan = Some(sqlx::types::Json(serde_json::to_value(plan).unwrap()));
        assert_eq!(validate(&counterparty), AdlCheck::Eligible(Some(AdlProjection {
            equity_atoms: 105, status: "normal".to_owned(),
        })));
        counterparty.settlement_plan.as_mut().unwrap().0["counterparty"]["cash_delta_atoms"] = 9.into();
        assert_eq!(validate(&counterparty), AdlCheck::Abort);
        counterparty.settlement_plan = Some(sqlx::types::Json(serde_json::to_value(plan).unwrap()));
        counterparty.settlement_price_ticks = Some(101);
        assert_eq!(validate(&counterparty), AdlCheck::Abort);
        engine.set_mark_price(lightning_transport::wire::instruments::ensure(&symbol), 100, 1_000_000);
        assert_eq!(validate(&case), AdlCheck::Abort);
        assert_eq!(case.recheck(&crate::catalog::View::Standalone, &engine, &symbols, 1, 2, 4, Duration::from_secs(5)), AdlCheck::Retry);
        assert_eq!(case.recheck(&crate::catalog::View::Standalone, &engine, &symbols, 1, 4, 3, Duration::from_secs(5)), AdlCheck::Retry);
        assert_eq!(case.recheck(&crate::catalog::View::Standalone, &engine, &symbols, 1, 4, 5, Duration::from_secs(5)), AdlCheck::Abort);
    }

    #[test]
    fn unplanned_isolated_adl_keeps_the_position_bankruptcy_price() {
        use lightning_domain::risk::{LiquidationRemainder, PositionSide};
        let engine = RiskEngine::new();
        let symbol = pack_str("BTC_USDT");
        engine.initialize_account(7, 20);
        engine.set_isolated_markets([(7, lightning_transport::wire::instruments::ensure(&symbol))]).unwrap();
        engine.on_fill(7, lightning_transport::wire::instruments::ensure(&symbol), Side::Buy, 100, 1, 10, 1_000_000, 10, 50, 0);
        engine.record_liquidation_remainder(7, lightning_transport::wire::instruments::ensure(&symbol), PositionSide::Long,
            LiquidationRemainder { order_id: 88, qty_lots: 1 });
        engine.set_mark_price(lightning_transport::wire::instruments::ensure(&symbol), 80, 1_000_000);
        let mut case = AdlOwnerCase {
            margin_mode: 2,
            symbol: "BTC_USDT".into(), ioc_order_id: "88".into(), bankrupt_user_id: 7,
            bankrupt_epoch: "3".into(), decision_epoch: "4".into(), user_id: 7,
            owner_epoch: "3".into(), version: engine.accounts.get(&7).unwrap().version.load(Ordering::Relaxed).to_string(),
            side: 0, qty_lots: 1, bankrupt: true, settlement_price_ticks: None, settlement_plan: None,
        };
        let symbols = [(symbol, 1_000_000)];
        let validate = |case: &AdlOwnerCase| case.recheck(&crate::catalog::View::Standalone, &engine, &symbols, 1, 3, 4, Duration::from_secs(5));
        assert_eq!(validate(&case), AdlCheck::SetPrice(90));
        case.settlement_price_ticks = Some(90);
        assert_eq!(validate(&case), AdlCheck::Eligible(None));
    }

    #[test]
    fn missing_zero_margin_position_disables_adl_planning_inputs() {
        let engine = RiskEngine::new();
        let btc = pack_str("BTC_USDT");
        let eth = pack_str("ETH_USDT");
        engine.initialize_account(7, 200);
        engine.on_fill(7, lightning_transport::wire::instruments::ensure(&btc), Side::Buy, 100, 1, 10, 1_000_000, 10, 50, 0);
        engine.on_fill(7, lightning_transport::wire::instruments::ensure(&eth), Side::Buy, 100, 1, 0, 10_000, 10, 50, 0);
        let partial = snapshot(&engine, &[(btc, 1_000_000)], 1, 3, 1, 7,
            Some(Duration::from_secs(5)), true).unwrap();
        assert_eq!(partial.used_margin_atoms, None);
        let full = snapshot(&engine, &[(btc, 1_000_000), (eth, 10_000)], 1, 3, 2, 7,
            Some(Duration::from_secs(5)), true).unwrap();
        assert_eq!(full.used_margin_atoms, Some(10));
        assert_eq!(full.positions.len(), 2);
    }

    #[test]
    fn owner_snapshot_exposes_cash_and_refuses_fill_seeded_mark() {
        let engine = RiskEngine::new();
        engine.initialize_account(7, 200);
        let symbol = pack_str("BTC_USDT");
        engine.on_fill(7, lightning_transport::wire::instruments::ensure(&symbol), Side::Buy, 100, 1, 10, 1_000_000, 10, 50, 0);
        let symbols = [(symbol, 1_000_000)];
        let read = || snapshot(&engine, &symbols, 1, 3, 5, 7, Some(Duration::from_secs(5)), false).unwrap();
        assert_eq!(read().positions[0].mark_ticks, None);
        engine.set_mark_price(lightning_transport::wire::instruments::ensure(&symbol), 120, 1_000_000);
        let state = read();
        assert_eq!(state.cash_atoms, 200);
        assert_eq!(state.positions[0].mark_ticks, Some(120));
        engine.dispute_mark(lightning_transport::wire::instruments::ensure(&symbol));
        assert_eq!(read().positions[0].mark_ticks, None);
    }

    #[test]
    fn duplicate_configured_symbols_do_not_duplicate_open_positions() {
        let symbols = configured_symbols("BTC_USDT, ETH_USDT, BTC_USDT");
        assert_eq!(symbols.len(), 2);
        assert_eq!(symbols.iter().filter(|(s, _)| *s == pack_str("BTC_USDT")).count(), 1);
    }
}
