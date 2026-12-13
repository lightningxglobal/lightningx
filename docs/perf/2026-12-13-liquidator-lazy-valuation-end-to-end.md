# Order path with risk-feed + liquidator, by holder count (88)

Method: the standing order-path harness (`tools/perf/oms-order-path/rounds-marks.sh lbef lbr2 "10000 100000 1000000" 3`),
split OMS layout, 8 clients, 800k orders per cell, fresh tmpfs PG + Aeron dir per cell, builds interleaved and alternated per
round, cell repeated when foreign CPU > 50 %. Mark mover thread: new mark every 50 ms through the risk-feed.
`@hN` = N seeded accounts holding a position; `@plain` = no feed (the ordinary order path, reference).

- `lbef` = feat/liquidator before the fixes (eager projection of every holder + 10 ms admission sweep).
- `lbr2` = fix/liquidator-blockers (lazy valuation: a mark change is O(1), positions valued where read).
- Both ran the same runner script. Numbers: median of the cells, µs; p99 in brackets = per-round values.

| cell | build | n | orders/s | ACK p50 | ACK p99 | OPEN p50 | OPEN p99 | OPEN p99.9 | rejected |
|---|---|---|---|---|---|---|---|---|---|
| i30 plain | lbr2 | 3 | 210,541 | 100 | 1954 | 108 | 8269 | 23562 | 0 |
| i30 @10k | lbef | 3 | 208,517 | 105 | 1816 | 111 | 6809 | 22323 | 0 |
| i30 @10k | lbr2 | 3 | 208,638 | 107 | 1757 | 114 | 7777 | 22882 | 0 |
| i30 @100k | lbr2 | 3 | 201,312 | 139 | 2604 | 147 | 9414 | 25737 | 0 |
| i30 @1M | lbef | 1 valid | 193,384 | 184 | 3027 | 194 | 9983 | 26949 | 0 |
| i30 @1M | lbr2 | 3 | 195,989 | 170 | 3056 | 180 | 10386 | 27075 | 0 |
| i16 plain | lbr2 | 3 | 364,412 | 221 | 8138 | 248 | 20799 | 26324 | 0 |
| i16 @10k | lbef | 3 | 352,756 | 258 | 8203 | 292 | 22101 | 27272 | 0 |
| i16 @10k | lbr2 | 3 | 356,209 | 239 | 8699 | 268 | 21152 | 27010 | 0 |
| i16 @100k | lbr2 | 3 | 337,158 | 332 | 9698 | 379 | 25102 | 30199 | 0 |
| i16 @1M | lbef | 1 valid | 313,425 | 454 | 8594 | 502 | 21559 | 30381 | 0 |
| i16 @1M | lbr2 | 3 | 327,957 | 365 | 9167 | 413 | 24386 | 29856 | 0 |

## Findings

1. **lbr2 completes every cell with 0 rejections** at 10k / 100k / 1M holders.
2. **lbef fails most cells at 100k and 1M holders** (10 of 12 cells did not pass; 2 of the 1M cells passed): it rejected
   200k–600k of 800k orders with `account_restricted`. Its OPEN percentiles in those cells are computed over the accepted
   orders only (e.g. 194k of 800k) and are not comparable; they are left out of the table. Cause not isolated here: the
   restriction comes from the eager pass and sweep not keeping up with the 50 ms mark moves at that holder count (consistent with
   the microbenchmark: pass cost grows linearly with holders), but this run did not instrument the sweep to confirm.
3. Where both builds are valid (10k; the 2 passing 1M cells) lbr2 is within run-to-run noise of lbef (p99 spread between
   rounds of the same build is larger than the build difference). No regression found at p50/p99/p99.9 against lbef.
4. Cost of holders on lbr2 itself: p50 rises from 100 µs (plain) to 139 µs (100k) and 170 µs (1M) at i30, and 221 → 332 → 365 µs
   at i16. Order-entry reads now value the account's own position per order (cache keyed by mark generation); the growth with
   holder count is likely cache/memory pressure of the larger account map, not the mark path. Not separated further.
5. p99.9 differences between plain and @1M on lbr2 are +15 % (i30) and +13 % (i16); no multi-ms projection stalls appear.

## Not covered

- Liquidation actually firing and ADL (the mark mover is flat-ish; no account crosses maintenance margin).
- Only 3 rounds (1 valid lbef sample at 1M); the 1M lbef deltas are single-sample.
- risk-feed is a fixture (see the merge note).

## Control: holder rows only (no feed, no liquidator, no mark moves)

`tools/perf/oms-order-path/rounds-seed.sh lbr3 "100000 1000000" 3` (`OMS_BENCH_MARKS=seed`), same method, i30, 3 rounds,
build lbr3 = this branch head. Isolates what the size of the account data does to order latency.

| cell | n | orders/s | ACK p50 | ACK p99 | OPEN p50 | OPEN p99 | OPEN p99.9 | rejected |
|---|---|---|---|---|---|---|---|---|
| @s0 | 3 | 213,371 | 88 | 1275 | 94 | 6715 | 22165 | 0 |
| @s100000 | 3 | 208,296 | 103 | 1616 | 110 | 6700 | 22815 | 0 |
| @s1000000 | 3 | 208,225 | 102 | 1435 | 109 | 6726 | 22806 | 0 |

Reading: seeding rows alone costs about +14 µs p50 (88 → 103) and the cost does **not** grow from 100k to 1M rows. So the
rise to 139 µs (100k) and 170 µs (1M) in the table above is not the data size. It appears only with the feed, the liquidator and
the 50 ms mark moves running. The control does not say which of the three it is, and the lazy order path
(a per-order feed-slot read and admission) is also in that set; not separated yet. (The `@s0` p50 of 88 vs 100 for the `@plain`
cell above is day-to-day / build difference, so only compare within one table.)

## Tiers at 1M holders

`tools/perf/oms-order-path/rounds-tiers.sh lbr4 1000000 3`, i30, 3 rounds, tiers interleaved and rotated per round, 0 rejections.
`seed` = holder rows only; `still` = + risk-feed + liquidator, marks not moving (`OMS_BENCH_MARK_MOVE=0`); `moving` = + a new mark every 50 ms.

| tier | orders/s | ACK p50 | ACK p99 | OPEN p50 | OPEN p99 | OPEN p99.9 |
|---|---|---|---|---|---|---|
| seed | 205,695 | 104 | 2068 | 110 | 6674 | 22622 |
| still | 199,841 | 127 | 2153 | 134 | 6301 | 22503 |
| moving | 193,542 | 163 | 2826 | 172 | 9608 | 24657 |

Reading (p50 adds): holder rows +14 (control above), feed + liquidator running with a fixed mark about +23, mark moves every
50 ms about +36 more. p99.9 stays within 1–2 ms of the seed tier. The p99 of `moving` has one bad round (4357 / 1888 / 2233), so
its p99 is not stable with n=3.

Not explained: why a mark change every 50 ms raises the median by ~36 µs. By design a move only records the mark (O(1)) and each
account re-values at most once per 50 ms bucket, which cannot cost this much per order; so some other effect is involved
(cache line traffic on the shared mark slots, the OMS mgmt thread applying the mark, or CPU taken by the feed/liquidator
processes when marks flow). Needs a thread-level profile (`threadtop.sh`) of the `still` vs `moving` tiers. Recorded as P-020.

## Correction: the "+36 µs from mark moves" did not reproduce

Re-run of the tiers (`rounds-tiers.sh lbr5 1000000 3`, now also `movingpin` = moving with risk-feed and liquidator pinned to CPU 15),
same method, i30, 1M holders, 0 rejections:

| tier | n | orders/s | ACK p50 | ACK p99 | OPEN p50 | OPEN p99 | OPEN p99.9 |
|---|---|---|---|---|---|---|---|
| seed | 3 | 208,137 | 101 | 1598 | 108 | 6299 | 22689 |
| still | 3 | 199,335 | 127 | 2158 | 133 | 6599 | 22215 |
| moving | 3 | 198,295 | 130 | 2282 | 136 | 6247 | 22466 |
| movingpin | 2 | 198,880 | 127 | 2391 | 133 | 5928 | 22488 |

- `moving` is 130 µs here against 163 µs in the lbr4 run, and only 3 µs above `still`. The earlier +36 µs was run-to-run noise
  (or an unlucky machine state), not a cost of mark changes. Mark moves cost nothing measurable.
- What does reproduce: running risk-feed + liquidator adds about 25 µs p50 over the seed-only tier (104 → 127 in lbr4, 101 → 127 here).
- The fixture is not the cause: CPU time of risk-feed over the 30 s run is 0.19 s (still) / 0.27 s (moving), liquidator 0.9 s;
  pinning them to their own CPU changes nothing.
- Cause of the +25 µs is not isolated. Candidate (not checked): with a liquidator attached the OMS publishes its order/position
  state to it over Aeron IPC on the order path. A run with the liquidator but without its state channel, or a look at what the OMS
  order threads publish per order, would show it.
- `movingpin` has n=2 (one cell is missing from the run).

## What the liq-state sweep costs (1M holders, marks not moving, i30)

The OMS refuses to start with a liquidator command channel but no state channel ("external liquidation needs a state channel"),
so the sweep cannot be switched off by configuration. A measurement-only build (the `liq-state` thread sleeps instead of sweeping;
branch `exp/no-liq-state`, not kept, not for merge) was run interleaved with the branch head, 3 rounds, 0 rejections:

| build | ACK p50 | ACK p99 | OPEN p50 | OPEN p99 | OPEN p99.9 | orders/s |
|---|---|---|---|---|---|---|
| branch head (sweep on) | 122 | 1871 | 128 | 6193 | 22537 | 200,624 |
| sweep off | 113 | 1837 | 121 | 7646 | 23815 | 206,054 |
| (reference: seed only, no feed/liquidator) | 96–104 | | | | | |

Reading: the sweep accounts for about 9 µs of the ~25 µs p50 that comes with attaching the liquidator; the other ~12–16 µs
(sweep off 113 vs seed-only ~100) is still unexplained (liquidator process, command channel, per-order lazy admission read).
p99 and p99.9 do not move with the sweep in this run (OPEN p99 has one high round, 10 ms, in the sweep-off build).
Separately, the sweep's design is wrong regardless of its cost: P-021.

## After removing the liq-state sweep (2026-12-14)

The liquidator now reads its start-up state from PostgreSQL and follows the OMS persist stream (head 090289a, label `lsd4`).
Same cell as above (c8-i30, 800k orders, 1,000,000 holders), tiers `seed` (holder rows only) and `still`
(risk-feed + liquidator, marks not moving), interleaved, 3 rounds each, run back to back with the old build
(`lbr7`, with the sweep) on the same shared host.

send_to_ack p50 (µs), rounds 1/2/3:

| build | seed | still | median still − seed |
|---|---|---|---|
| old (with sweep) | 94 / 119 / 133 | 103 / 105 / 135 | −14 |
| new (DB + persist events) | 117 / 140 / 139 | 139 / 140 / 145 | +1 |

What this does and does not show:

- The host was noisy: the same tier drifts 94 → 133 µs across three rounds of the same build, which is larger than any gap between tiers. Neither pairing is conclusive at this sample size; the earlier 101 → 127 µs gap (+26 µs) is not reproduced by either build now.
- p99 follows p50 (old still 1.5/1.5/2.6 ms, new still 2.6/2.6/2.9 ms), and the new build ran later in a busier period, so no regression is claimed and no gain is claimed.
- A decisive comparison needs a quiet host and more rounds (P-020 stays open for that).

### Bug found by the 1M-holder run

The first new-build run (`lsd3`) failed in the `still` tier: the OMS logged `persist queue near full: new orders refused`.
Cause: at start-up the liquidator read the baseline with `block_on` (seconds at 1M holders) without polling its persist
subscription, and an Aeron IPC subscriber that stops polling back-pressures the OMS persist publisher. Fixed in 090289a
by reading on a background task while the main thread keeps draining and buffering frames; `lsd4` ran clean.
