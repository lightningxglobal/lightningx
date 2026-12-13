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
