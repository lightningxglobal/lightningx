# Gateway and OMS Split Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox syntax for tracking.

**Goal:** Run independent gateway and user-sharded OMS processes, then measure the existing client scenarios on the Mac and append paired results to the platform baseline.

**Architecture:** A gateway owns client sessions and proxies authenticated private operations to the selected OMS. The OMS owns user trading state and sends signed-in users' private events back to authorized sessions, while the matching engine keeps per-symbol execution ownership.

**Tech Stack:** Rust, Tokio, Axum, native Aeron IPC, PostgreSQL, the existing binary WebSocket probe.

**Spec:** `docs/superpowers/specs/2026-12-03-gateway-oms-split-design.md`.

## Global Constraints

- Use separate gateway and OMS identities. Every gateway can serve every user.
- Route all commands that can change a user's trading state to the one OMS shard for that user. The engine's return lane is owned by that OMS.
- Verify on the local Mac with the native Media Driver and isolated test databases. Aeron Archive, HA and DR are outside this rollout.
- Preserve old desk-server for direct release-build A/B testing. Keep the work local.

## Review Focus

- The same user submits from two gateways or reconnects before OPEN. Only the current authorized session receives its request reply. Both authorized subscriptions can receive subsequent user events.
- Ingress queue saturation must yield a correlated status and cannot strand a live reservation. An ambiguous timeout allows retry with the original key.
- A new process must never take over a shard with an existing writer. Reject unowned commands and stale replies before state mutation or client delivery.
- A duplicated fill or stale cancel confirmation cannot apply a second debit or release.
- ORDER_SUBMITTED and OMS admission or durable acceptance have distinct capture points. A historical latency comparison uses equivalent semantics.

## Task 1: Separate process identities and prove the order route

**Files:** `Cargo.toml`, `src/bin/gateway.rs`, `src/bin/oms.rs`,
`src/gateway/mod.rs`, `src/oms/mod.rs`, `src/transport/oms_link.rs`,
`src/transport/aeron_channels.rs`, `tests/oms_route.rs`.

- [ ] Add `gateway_id_is_independent_of_shard` and
  `split_order_crosses_process_boundaries`. With two shards, UID 5 goes to shard 1
  when submitted through gateway 7 or 8, while UID 6 goes to shard 0. A response
  to gateway 7 must never reach a connection on gateway 8.
- [ ] Run `cargo test --test oms_route` and verify the independent route is missing.
- [ ] Implement `OmsShardMap::owner(user_id: i64) -> Result<u16, RouteError>`.
  Define independent Aeron namespaces for OMS command, gateway response and
  OMS matching return lanes. Carry `gateway_id`, connection epoch, request ID
  and user ID on the request/reply envelope. Keep the engine's existing commands
  and matching return routing. Build binaries `gateway` and `oms` with separate
  configuration and readiness checks. Start only one OMS writer per shard.
- [ ] Re-run the routing tests and launch two gateways, two OMS instances and one
  engine against isolated PG. Compare the process IDs and route tags from the
  probe for UID 5 and 6. Commit the routing work.

## Task 2: Move private trading handlers and settlement to OMS

**Files:** `src/bin/desk_server.rs`, `src/gateway/mod.rs`,
`src/oms/mod.rs`, `src/desk/api.rs`, `src/desk/ws_handler.rs`,
`src/desk/account_repository.rs`, `src/transport/oms_link.rs`,
`tests/oms_lifecycle.rs`, `scripts/m1_spot_baseline.py`,
`scripts/m1_margin_lifecycle.py`.

- [ ] Add `split_lifecycle_preserves_balances_positions_and_history`,
  `same_user_can_cancel_through_another_gateway`,
  `private_push_respects_auth_and_session_epoch` and
  `overloaded_command_returns_correlated_status`. Exercise place, cancel,
  full fill and partial fill then cancel. Add `same_user_sessions_are_independent`
  (two sessions on one gateway and one on another), `offline_fill_is_settled`,
  `slow_session_resyncs_at_cursor`, and `shared_limits_and_funding_apply_once`
  (a symbol funding boundary, a shared OI limit, and one insurance residual
  across both shards). Check both users' balances, frozen
  amounts, positions, active orders, historical orders and trades, liquidation
  price and unrealized/realized PnL at the same checkpoints as M1.
- [ ] Run `cargo test --test oms_lifecycle -- --nocapture` against the
  isolated stack and confirm the first missing behavior.
- [ ] Extract existing admission, order metadata, return handling, settlement,
  triggers and funding into OMS-owned runtime state. Route private REST and WS
  via the same authenticated envelope. Route deposit credit, withdrawal,
  chain callbacks, test funds, admin mutations, batch orders and triggers
  through the owning OMS. Use least-privilege PG roles for gateway and OMS.
  A single symbol funding source emits the boundary to both owners. Keep shared
  OI allocation and insurance residue under one writer per scope. Use request correlation for
  direct responses and active subscriber registrations for user events. Key
  registrations by user plus gateway/session identity, with bounded queues and
  expiry. Provide resync for a changed connection epoch and detected event gap.
- [ ] Run the tests and both M1 probes, with the same known test funding and
  trading symbols and commands in `docs/plans/m1-regression-suite.md`.
  Run the desk control first and record any existing failure separately before
  attribution or repair. Check one cumulative fill update for each side and
  test both same-shard and cross-shard matching. Commit.

## Task 3: Verify exclusive cutover and recovery

**Files:** `src/oms/mod.rs`, `src/oms/recovery.rs`,
`src/matching/execution_log.rs`, `src/bin/exchange_engine.rs`,
`src/bin/desk_server.rs`, `src/desk/db.rs`,
`tests/oms_restart.rs`, `docs/plans/milestones.md`.

- [ ] Add `restart_after_accept_retries_one_execution`,
  `restart_after_execution_applies_one_settlement`, and
  `duplicate_shard_owner_cannot_write`. Assert one request decision, one
  reservation, one matching execution and one settlement per participant.
  Restart after outbox persistence and after engine execution before forwarding.
  Also replay a stale cancel and a duplicate fill after the final state.
- [ ] Run `cargo test --test oms_restart -- --nocapture`; confirm the legacy
  path fails the new durability or exclusivity assertions.
- [ ] Commit the OMS decision, request hash, reservation and dispatch ID in
  one PG transaction. Verify
  `retry_key_rejects_changed_payload` and
  `cancel_request_identity_differs_from_target_order_id`, including the
  legacy endpoint fallback. On apply, commit the event identity with the balance
  and order mutations. Acquire shard-exclusive advisory lock on the connection
  writing this state and close ingress and publishing on lock loss. Teach the
  legacy writer to acquire the same lock before staged cutover and the matcher
  to reject commands from the previous ownership generation. Implement
  matcher execution logging per symbol with input, command ID, result, stable
  sequence and both private outputs. Publish after log commit, find the original
  result for duplicate command IDs, and replay the committed prefix and pending
  outputs after restart. Test publish failure, terminal-order dedupe, and
  replay to both OMS shards.
- [ ] Add `cutover_keeps_existing_order_return_lane`. Preserve the legacy stream
  for live resting orders, stop every state-writing entry point, drain to a
  recorded watermark, import and verify active orders and reservations, then
  switch exclusive ownership. Test fresh matcher recovery to the correct OMS
  shard and pre-resume rollback after an unsuccessful cutover. Test that a
  delayed frame from the prior owner cannot execute after the generation switch.
- [ ] Re-run restart and lifecycle tests. Mark the M2 checklist only against
  observed recovery outcomes. Commit.

## Task 4: Run Mac A/B and append tables to the existing baseline

**Files:** `examples/ws_ack_latency.rs` (reuse and add options only for missing
sampling), `scripts/run_gateway_oms_baseline.sh` (isolated orchestration),
`docs/perf/baseline.md`.

- [ ] Run one smoke per topology and verify ACK and first OPEN correlate to
  each order. Reproduce old desk and split in the same measurement session with
  separate processes and databases. Keep saved historical table values and
  labels intact. Match release profile, workload, token/account mapping, fill
  ratio, TCP_NODELAY/coalescing, client workers, Media Driver revision and IPC
  term, ring sizes, PG host/storage and durability. Run spin and backoff when
  the referenced baseline has both. Log effective settings and full Git SHAs.
- [ ] Run the matrix below. Compare paired runs at identical configured pacing.
  When actual send rates diverge, run a separate matched-offered-load comparison
  and retain both actual rates in the result. A NewOrder ACK sample and OPEN
  sample each come from their own timestamp on the same order.
- [ ] Reconcile every run's counts against PG and WS. Closed loop must match
  all cancellations and finish with no active orders or residual reservation.
  Open loop must reconcile incoming orders, ACK, OPEN, matching events, owner
  shard and reserved amounts. Record rejects, queue depth, PG catch-up and
  successful Pong count. Diagnose functional failures and rerun after fixes.
- [ ] Append one section to `docs/perf/baseline.md` with matched old/new rows.
  Keep the three W0 interval tables separate. Include topology, connection
  counts, sample sizes, actual sent/s, completed OPEN/s, closed-loop total
  command/s, ACK and OPEN p50/p90/p99/p99.9, differences, PG and loss counts.
  Mark OPEN p50 > 500 µs as a latency flag. Compare the public ACK only where
  semantics match, and show OMS acceptance or durable acceptance separately.
  Record the first saturated stage if the split regresses. Commit the report.

| Scenario | Baseline replay on Mac |
|---|---|
| Closed-loop lower bound and concurrency | 1, 2, 4, 8 trading WS, 10,000 warmup + 10,000 measured each, two passes in reverse order. Wait for ACK and first OPEN, send cancel, then wait for CANCELED before sending the next order. Preserve existing 1-WS spin/backoff comparison as a separate case. |
| Original three W0 tables | 1, 2, 4, 8, 12, 16, 32, 64 trading WS × 100, 75, 50 µs per WS. Each case 10,000 warmup + 20,000 measured. Keep real TCP WS reads concurrent with pacing. |
| Fixed-shard W0 spin/backoff | Match the 12 WS × 75/50 µs comparison, 10,000 + 144,000. |
| Online capacity with trading | Single desk or gateway, 24 WS × 140 µs at 0, 1k, 5k, 10k and 15k idle sessions, 250,000 measured. 32 WS at 20k online and 140/170/185 µs, and at 30k online and 140 µs, 600,000 measured. |
| Two- and four-instance direct equivalents | One active user per desk or OMS shard. Closed loop, W0 at 100/75/50/20/10/5 µs and the 1 µs stress case. Repeat the historical 30k, 60k, 80k idle-session cases. Start with one gateway per shard for A/B, then route each account via a different gateway and grow gateway count at fixed shard count. |
| High-throughput multi-instance comparisons | 4× at 24 WS / 54 µs and 144k/480k samples; 6× at 24 WS / 60 µs and 480k, and 36 WS / 54 µs and 144k; 8× at 48 WS / 54 µs and 144k. Repeat the eight-desk low-latency 8 WS / 35 µs and high-throughput 96 WS / 52 µs short and 480k runs with the original client workers. |

Examples assume `WS_PROBE_PORT` and isolated test tokens are set. Set exposed
`WS_PROBE_PORTS` for multi-gateway cases.
```sh
WS_PROBE_WARMUP=10000 WS_PROBE_SAMPLES=10000 \
  cargo run --release --example ws_ack_latency
WS_PROBE_WARMUP=10000 WS_PROBE_SAMPLES=20000 WS_PROBE_INTERVAL_US=50 \
  cargo run --release --example ws_ack_latency
```

Historical Linux-only diagnostics remain outside this Mac matrix. Preserve
any Mac variant that changes one specific factor, such as personal reply
queue or TCP coalescing, as a sensitivity comparison when the original
variant is used as the baseline for a regression finding.
