# Liquidator state: database baseline + OMS change events

Status: draft for approval (2026-12-14). Branch: fix/liquidator-blockers.

## Why
The OMS `liq-state` thread sweeps every holder (every account and position, snapshot under the user lock, publish over
Aeron) and then sleeps 100 ms. At 1M holders a sweep takes seconds, so the liquidator's view is old, the sweep competes with the
order threads for tables and cache, and its cost grows with the number of holders (P-021). The user's decision: the liquidator
reads the database when it starts, then listens to the funds and position changes the OMS publishes.

## Goals
- Remove the `liq-state` sweep and the Aeron full-snapshot path (STATE_STREAM sweeps, sweep markers, owner sweep TTL).
- The liquidator's account state is current within the latency of one change event, not one sweep.
- Start-up state comes from the database; everything the liquidator needs to decide is in the database.
- Work per OMS change is proportional to the number of changed accounts, not to the number of holders.

## Non-goals
- No handling of persist-queue overflow or dropped events (user ruling: not our concern here).
- No new retention (no Aeron Archive); no change to how marks reach the liquidator (risk-feed stays).
- No change to ADL planning logic, only to where its inputs come from.

## Decisions by the user
1. Fields the database lacks (maintenance margin, bankruptcy price, liquidation remainder, margin mode) are sent by the OMS in the
   persist events and written by pg-writer.
2. The liquidator starts from the database, then follows the OMS's published funds/position changes.
3. Queue-full / drop behaviour of those events is ignored.

## Design
1. **Events.** `PositionUpsert` and `RiskAccountSet` (and `TransferApplied`'s embedded account) carry the missing fields; the payload
   stays within the fixed frame size. pg-writer persists them (new migration, new columns). Compatibility: this changes the wire
   format, so OMS and pg-writer upgrade together and the README says so; rollback needs both to roll back.
2. **Source of increments.** The liquidator subscribes to the persist stream (stream 30) as an additional IPC subscriber, per OMS
   shard (publisher id). Every event has the publisher's sequence.
3. **Start-up without losing changes.** Subscribe first and buffer; note the first sequence S seen per publisher. Poll
   `persist_checkpoints` until pg-writer has written up to S-1 for that publisher; read the positions and risk-account rows; apply the
   buffered events with sequence > the checkpoint read in the same transaction (REPEATABLE READ); then go live.
4. **Gap.** A sequence that is not previous+1 (or an epoch change) drops that publisher's state and repeats step 3. This is a
   correctness check, kept even though overflow is out of scope.
5. **Freshness.** Replaces "a complete sweep arrived within the TTL". A publisher is fresh when its stream is contiguous and a
   message (event or heartbeat) was seen within the heartbeat TTL. The OMS publishes a heartbeat on the persist stream when idle
   (my call: every 100 ms, TTL 500 ms as now). Stale => the same behaviour as an expired sweep today.
6. **Liquidator internals.** `Roster` stops being rebuilt from sweeps: it applies per-account updates to its indices (cross, isolated,
   ADL) incrementally. The ADL "complete sweep" notion becomes "publisher fresh and baseline loaded".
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
Heartbeat 100 ms / TTL 500 ms; REPEATABLE READ for the baseline read; gap => per-publisher restart; the wire change requires
OMS and pg-writer to upgrade together.
