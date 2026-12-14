# fix/liquidator-blockers: merge note (2026-12-13)

Branch `fix/liquidator-blockers`, from feat/liquidator ca6625e. Fixes the two blockers of review 3. Not pushed, not merged.

## What changed
- **N-B2, ADL guard** (e0ef038): the OMS (`LIQUIDATOR_VALIDATE_ADL`, `LIQUIDATOR_PREPARE_ADL`) and the liquidator (`LIQUIDATOR_RECORD_ADL`, `LIQUIDATOR_PLAN_ADL`) refuse to start with an ADL switch on, because no production code commits a prepared case. `LIQUIDATOR_ADL_INCOMPLETE_OK=1` lifts it; only the smoke script sets it.
- **N-B1, valuation when read** (perf commits after 4a735fe): with an external liquidator the OMS enables lazy valuation. A mark change only records the mark (O(1)). Order entry, transfers and account views refresh the one account they touch; admission reads prices from the feed's atomic slots (no map lock), cached per account until a mark changes or 16 ms pass. The 10 ms all-positions admission sweep is gone in that mode. Eager mode (no external liquidator) is unchanged. A quote published a few ms after the reader read its clock is now fresh (was: missing, which refused orders).
- Tests: ADL money conservation (`libs/domain/tests/adl_conservation.rs`), lazy-vs-eager admission equivalence over a price walk, feed-slot admission, benchmark `libs/domain/tests/mark_projection_contention.rs`.

## Measured on 88 (4 workers, one order per 10 us each, projection every 1 ms, 10 cores)
| holders | eager: one projection pass | eager: order p99.9 | lazy: one projection pass | lazy: order p50 / p99 / p99.9 |
|---|---|---|---|---|
| 10 k | 33 ms | 118 ns | 112 ns | 230 / 337 / 494 ns |
| 100 k | 380-430 ms | 449 ns (p99.99 5 ms) | 117 ns | 279 / 658 / 796 ns |
| 1 M | 6.0 s | 494-544 ns (p99.99 8 ms) | 117 ns | 494 / 796 / 963 ns |
The pass time no longer depends on the number of holders. The price is per-order work for an account that holds positions: p50 +0.2-0.3 us. Runs where the machine stalled (about a third early on, ops far below 600 k) were discarded and rerun.

## Verified
- Full suite on 88, final head: 91 executables, 1185 passed, 0 failed, 34 ignored.
- Ignored tests run on 88 with an own docker PostgreSQL and an own aeronmd: liquidator `cases` (3), OMS `boot_reserves_an_unposted_adl_leg_before_pending_transfers`, `funding_resumes_the_held_account_without_replaying_an_earlier_delta`, storage `adl_decision` (4), `pg_store_flush` (2), engine `overloaded_forced_ioc_keeps_its_place_across_handoff`: all pass.

## Not done
- **Main vs branch order path (end to end):** done with the standing harness (`tools/perf/oms-order-path`, report `docs/perf/2026-12-13-liquidator-blockers-order-path.md`): 48 interleaved runs, 4 cells, no measurable difference (throughput within 0.8%, p99 gaps inside the run-to-run spread; main and the merge base run the identical OMS binary, which shows the noise floor). That runner does not enable risk-feed or the liquidator, so lazy mode is not in it.
- Still open from the fix brief: M3 (ADL not wired into production, hence the guard), M4, I1, I2, I7, I8.
- **risk-feed is a fixture, not a production service:** it reads a file on each RPC, its sequence is the file length, it has no instance epoch and no weighting. Do not deploy it as the mark source.
- Not run: the ignored tests that need the liquidator IPC harness (`liquidator_link.rs:1311`, `liquidator main.rs:482`, `indexed_trigger`).
- `docs/ops/matcher-redpanda-replication.md` lives on main: when merging, add the forced-IOC exception next to its `system_busy` text (same wording as in `matcher-queues-and-overload.md`).
- Lazy mode changes what is stored: stored per-account uPnL/equity are stale-but-consistent (cash is exact); persisted `equity_atoms` is therefore not current in that mode, `cash` is.
