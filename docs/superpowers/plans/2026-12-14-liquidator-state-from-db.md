# Liquidator state from database + OMS persist events: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The liquidator starts from database rows and then applies the OMS's persist events as they arrive; the `liq-state` sweep and the Aeron full-snapshot path are removed.

**Architecture:** OMS persist events for positions carry the extra fields the liquidator needs; pg-writer stores them; the liquidator subscribes to the persist stream (30), buffers, waits for pg-writer's checkpoint, reads the DB baseline, replays the buffer, then applies each event as received into the existing `Roster` indices.

**Tech Stack:** Rust workspace, Aeron IPC, sqlx/PG, existing `libs/transport` persist wire, `services/liquidator` roster.

**Spec:** `docs/superpowers/specs/2026-12-14-liquidator-state-from-db-and-persist-stream-design.md`

## Global Constraints
- Rulings: the liquidator applies what it receives; no gap restart, no heartbeat, no TTL/freshness; queue-full/drop of persist events ignored.
- Margin mode (cross/isolated) is NOT sent: it comes from table `isolated_margin_markets` (absent row = cross, collateral = position `used_margin_atoms`).
- Persist frame is fixed 152 bytes (16 header + 136 payload): new fields are appended to `PositionUpsertPayload` (now 64 bytes), old frames read them as 0.
- Wire change: OMS and pg-writer upgrade together; README states it and that rollback goes together (rollback-safe rule).
- No `Vec` in hot paths of OMS (`risk_persist` stays O(1), no allocation beyond what it does today); the liquidator is not a hot path.
- Commits: small, `type(scope): message`, with the Co-Authored-By and Claude-Session trailers. Tests of PG use own docker PG (Mac, not 19092/29092/39092); full suite on 88 at the end.
- Do not push or merge.

## Review Focus
- A change arriving between subscribe and the DB read must neither be lost nor regress a newer DB row (absolute events, replay after the read).
- A position delete for a user the baseline never loaded must be a no-op.
- Old-format frames (new fields zero) must not crash the liquidator and must not make an account look healthy by accident; document the behaviour.
- ADL planning still gets `bankruptcy_ticks` and `liquidation_remainder` for positions loaded from the DB.
- With the sweep gone, nothing in OMS startup still requires `LIQUIDATOR_STATE_CHANNEL` (ADL guard text included).

---

### Task 1: Persist wire carries the liquidator's fields

**Files:**
- Modify: `libs/transport/src/wire/persist_event.rs` (`PositionUpsertPayload`)
- Modify: `services/oms/src/risk/risk_persist.rs` (`margin_state_frames`)
- Test: `libs/transport/src/wire/persist_event.rs` (module tests) and an OMS unit test next to `margin_state_frames`

**Interfaces:**
- Produces: `PositionUpsertPayload` gains, appended after `cost_atoms`: `maintenance_atoms: i64`, `bankruptcy_price_ticks: i64`, `remainder_order_id: u64`, `remainder_qty_lots: i64` (all 0 = absent). 96 bytes total.

- [ ] Write test `position_upsert_roundtrips_new_fields_and_old_frames_read_zero` (encode a frame, decode, assert the four fields; decode a frame built from the 64-byte layout, assert all four are 0).
- [ ] Add the fields; fill them in `margin_state_frames` from `pos.maintenance_margin`, `pos.bankruptcy_price_ticks`, `pos.liquidation_remainder` (`None` → zeros).
- [ ] Test `margin_state_frames_carries_maintenance_bankruptcy_and_remainder` in OMS.
- [ ] Run: `cargo test -p lightning-transport persist_event && cargo test -p lightning-oms margin_state_frames`. Expected: pass. Commit.

### Task 2: pg-writer stores them (migration 055)

**Files:**
- Create: `migrations/055_position_liquidation_inputs.sql`; register it by name in `libs/infra/src/db.rs` (migrations are registered by name)
- Modify: the position upsert in `libs/storage/src/pg/pg_store/write/batch/push.rs` (+ the flush SQL it feeds)
- Test: `test-suite/tests/swap_positions/swap_position_flush.rs`

**Interfaces:**
- Produces: `positions` columns `maintenance_atoms BIGINT NOT NULL DEFAULT 0`, `bankruptcy_price_ticks BIGINT NOT NULL DEFAULT 0`, `remainder_order_id BIGINT NOT NULL DEFAULT 0`, `remainder_qty_lots BIGINT NOT NULL DEFAULT 0` (CHECK maintenance_atoms >= 0, remainder_qty_lots >= 0).

- [ ] Write test `position_upsert_flush_persists_liquidation_inputs` (flush a frame with non-zero values, SELECT them back; a second frame overwrites).
- [ ] Add migration + registry entry; extend the upsert SQL and bind the new fields.
- [ ] Run the targeted test on Mac against own docker PG. Expected: pass. Commit.

### Task 3: Liquidator baseline reader

**Files:**
- Create: `services/liquidator/src/baseline.rs` (declare in `lib.rs`)
- Test: `services/liquidator/tests/baseline_pg.rs` (own docker PG; skip rule per repo convention)

**Interfaces:**
- Produces: `pub async fn read_baseline(pool: &PgPool, owner: u16, count: u16, symbols: &[([u8;16], i64)]) -> anyhow::Result<Baseline>` where `Baseline { checkpoints: BTreeMap<i64 /*publisher_id*/, i64 /*last_seq*/>, accounts: BTreeMap<i64, AccountFrame> }`. Reads inside one REPEATABLE READ transaction: `persist_checkpoints`, `risk_accounts` (cash_atoms, version), `positions`, `isolated_margin_markets`; only users with `uid % count == owner`. Position mode: Isolated{collateral = used_margin_atoms} if an isolated row exists, else Cross. `mark_ticks: None` (marks come from risk-feed).

- [ ] Write test `baseline_reads_cash_positions_mode_and_checkpoints` (seed 2 users, one isolated, one with a remainder; assert the frame fields and that another shard's user is skipped).
- [ ] Implement. Run the test. Expected: pass. Commit.

### Task 4: Persist-stream intake and start-up sequence

**Files:**
- Create: `services/liquidator/src/persist_intake.rs`
- Modify: `services/liquidator/src/main.rs` (replace the STATE_STREAM subscription), `services/liquidator/src/lib.rs`
- Test: unit tests in `persist_intake.rs`

**Interfaces:**
- Consumes: `read_baseline` (Task 3); persist frames decode via `lightning_transport::wire::persist_event`.
- Produces: `pub struct AccountBook` with `apply(&mut self, frame: &PersistFrame) -> Option<i64 /*user changed*/>` handling `PositionUpsert`, `PositionDelete`, `RiskAccountSet`, `TransferApplied` (its embedded account); other kinds ignored. `pub fn startup(...)`: subscribe + buffer, record first sequence per publisher, poll checkpoints until `last_seq >= first_seen - 1`, read baseline, apply buffered frames in order, hand over to live.

- [ ] Tests: `apply_position_upsert_then_delete`, `delete_for_unknown_user_is_noop`, `risk_account_set_updates_cash_and_version`, `buffered_events_replay_over_a_newer_baseline_end_in_the_latest_state`.
- [ ] Implement `AccountBook` (maps keyed by user → `AccountFrame`) and the startup sequence; wire into `main.rs` with the existing DB URL env of other services (name it `LIQUIDATOR_DB_URL`, read-only use).
- [ ] Run `cargo test -p liquidator persist_intake`. Expected: pass. Commit.

### Task 5: Roster applies account changes incrementally; freshness removed

**Files:**
- Modify: `services/liquidator/src/roster.rs`, `services/liquidator/src/main.rs`, `services/liquidator/src/adl.rs` (only where it relied on `complete`/`fresh`)
- Test: existing tests in `roster.rs` adapted; new `account_change_updates_indices_without_a_sweep`

**Interfaces:**
- Produces: `Roster::apply(&mut self, frame: AccountFrame) -> ...` (same return shape as the current `account` + evaluation) updating `isolated`, `cross` and the ADL index for that user only. Removed: `Roster::complete*`, `fresh`, `ready`, `with_owner_ttl`, `LIQUIDATOR_OWNER_SWEEP_TTL_MS`, `Sweep`.

- [ ] Adapt/replace the sweep-based roster tests so they drive `apply`; add the new test; keep the liquidation/ADL decision assertions unchanged.
- [ ] Update `main.rs`: events from the intake call `apply`; mark events call the existing `evaluate_mark`/`liquidate_on_mark`.
- [ ] Run `cargo test -p liquidator`. Expected: pass. Commit.

### Task 6: Remove the sweep and its configuration

**Files:**
- Modify: `services/oms/src/runtime/liquidator_link.rs` (delete `start_shadow`, `snapshot`, `publish_state`, `order_users`), `services/oms/src/runtime/mod.rs` (call site, `LIQUIDATOR_STATE_CHANNEL` checks incl. the ADL guard message), `services/liquidator/src/wire.rs` / `snapshot_claims.rs` (remove `STATE_STREAM`, `AccountFrame` encode/decode if now unused — keep the struct), `scripts/run_gateway_oms_smoke.py`, `scripts/run_gateway_oms_baseline.py`, `tools/perf/oms-order-path/*` (drop `OMS_BENCH_NO_STATE`/state channel env), docs (`docs/ops/*`, README: wire change, upgrade together, new `LIQUIDATOR_DB_URL`)
- Test: workspace build, smoke script

- [ ] Delete code and config; `cargo build --workspace` and `cargo test -p lightning-oms -p liquidator`; fix compile fallout only.
- [ ] Run `scripts/run_gateway_oms_smoke.py` on Mac with own docker PG. Expected: pass with the liquidator reading the DB.
- [ ] Commit (one commit per area: OMS, liquidator, scripts/docs).

### Task 7: Verify and return to the performance test

**Files:** `docs/perf/2026-12-13-liquidator-lazy-valuation-end-to-end.md` (new section), `docs/pending.md` (P-020/P-021 status)

- [ ] On 88: full test suite on the final head (about 30–40 minutes), ignored tests that need the liquidator IPC harness where feasible.
- [ ] On 88: `rounds-tiers.sh` (seed / still) with the new build at 1M holders, 3 rounds, same method; report p50/p99/p99.9 against the earlier 101/127 µs numbers.
- [ ] Update the report and mark P-021 resolved (date, conclusion). Commit.
