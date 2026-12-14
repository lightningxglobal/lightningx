# Liquidator state: database baseline + OMS change events

Status: draft for approval (2026-12-14). Branch: fix/liquidator-blockers.

## Why
The OMS `liq-state` thread sweeps every holder (every account and position, snapshot under the user lock, publish over
Aeron) and then sleeps 100 ms. At 1M holders a sweep takes seconds, so the liquidator's view is old, the sweep competes with the
order threads for tables and cache, and its cost grows with the number of holders (P-021). The user's decision: the liquidator
reads the database when it starts, then listens to the funds and position changes the OMS publishes.

## Goals
- Remove the `liq-state` sweep and the Aeron full-snapshot path (STATE_STREAM sweeps, sweep markers, owner sweep TTL, freshness checks).
- The liquidator's account state is current within the latency of one change event, not one sweep.
- Start-up state comes from the database; everything the liquidator needs to decide is in the database.
- Work per OMS change is proportional to the number of changed accounts, not to the number of holders.

## Non-goals
- No handling of persist-queue overflow or dropped events, and no detection of gaps or stale state (user rulings: the liquidator
  uses what it receives).
- No new retention (no Aeron Archive); no change to how marks reach the liquidator (risk-feed stays).
- No change to ADL planning logic, only to where its inputs come from.

## Decisions by the user
1. Fields the database lacks (maintenance margin, bankruptcy price, liquidation remainder, margin mode) are sent by the OMS in the
   persist events and written by pg-writer.
2. The liquidator starts from the database, then follows the OMS's published funds/position changes.
3. Queue-full / drop behaviour of those events is ignored.
4. The liquidator applies whatever it receives, as received: no gap restart, no heartbeat/TTL freshness.

## Design
1. **Events.** `PositionUpsert` and `RiskAccountSet` (and `TransferApplied`'s embedded account) carry the missing fields; the payload
   stays within the fixed frame size. pg-writer persists them (new migration, new columns). Compatibility: this changes the wire
   format, so OMS and pg-writer upgrade together and the README says so; rollback needs both to roll back.
2. **Source of increments.** The liquidator subscribes to the persist stream (stream 30) as an additional IPC subscriber, per OMS
   shard (publisher id). Every event has the publisher's sequence.
3. **Start-up without losing changes.** Subscribe first and buffer; note the first sequence S seen per publisher. Poll
   `persist_checkpoints` until pg-writer has written up to S-1 for that publisher; read the positions and risk-account rows; apply the
   buffered events with sequence > the checkpoint read in the same transaction (REPEATABLE READ); then go live.
4. **No gap, freshness or heartbeat logic (user ruling 2026-12-14: "the liquidator uses whatever it receives").** The liquidator
   applies each event as it arrives. No sequence-gap restart, no heartbeat, no owner TTL, no staleness cut-off. Events carry absolute
   values, so applying one twice is harmless.
5. **Removed with it.** The owner sweep TTL (`LIQUIDATOR_OWNER_SWEEP_TTL_MS`), `Roster::fresh`/`ready` freshness checks, and the
   "complete sweep" requirement for ADL (ADL plans use the account state as currently held).
6. **Liquidator internals.** `Roster` stops being rebuilt from sweeps: it applies per-account updates to its indices (cross, isolated,
   ADL) incrementally. ADL uses the account state as currently held.
7. **Removed.** `start_shadow` in `services/oms/src/runtime/liquidator_link.rs`, `LIQUIDATOR_STATE_CHANNEL` and its startup check,
   `snapshot_claims`, `Sweep`, the sweep-related roster code.

## Approaches considered
- A. This design (persist stream + database baseline). Reuses the existing stream and checkpoint table; no new OMS state publisher.
- B. A new dedicated OMS change stream with an on-demand OMS snapshot. Fields already in memory, no migration, but a second
  state path next to PG that has to be kept consistent and keeps the full-snapshot code in the OMS.
- C. Keep the sweep but slower. Does not fix staleness. Rejected by the user.
Chosen by the user's direction: A.

## Left to the builder
Exact payload layout for the new fields; migration number and column types; heartbeat frame kind; how the roster indices apply an
account update; the liquidator's PG access (read-only role, connection config); tests: baseline + replay without loss or double
apply across a pg-writer lag, gap restart, stale publisher, and the existing roster/ADL suites.

## My calls (please check)
REPEATABLE READ for the baseline read; the start-up wait for pg-writer's checkpoint (step 3) is kept because without it the
baseline can miss changes made before the subscription began; the wire change requires OMS and pg-writer to upgrade together.
Consequence of ruling 4 to be aware of: if the OMS stops publishing, the liquidator keeps deciding on the last state it holds.
