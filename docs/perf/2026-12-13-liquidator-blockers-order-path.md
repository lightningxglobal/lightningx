# Order-path regression: main vs fix/liquidator-blockers (2026-12-13)

Host 88 (quiet: load 0.7 before the run), 22:12-22:25. Harness: `tools/perf/oms-order-path/` (the method of `2026-12-06-data-model-phase1-regression.md` and `2026-12-07-oms-presize-remeasure.md`). Split layout, 1 gateway + 1 OMS shard + matcher + pg-writer, Aeron IPC, spinners pinned on CPUs 0-14, client on 16-29, fresh tmpfs PostgreSQL and Aeron dir per cell.

## Builds (all three through the same `build.sh`, one worktree, one target dir, release lto fat)
```
lmain aee85bc 5dfc770c8fd1
lmb 75115e8 5dfc770c8fd1
lbr ca32e94 fcc8b4031685
```
`lmain` and `lmb` have the same `oms` binary (same sha256): main's 27 newer commits do not change the OMS, so any lmain/lmb gap is pure run-to-run noise, which gives the noise floor of this comparison.

`lmain` = main `aee85bc`; `lmb` = merge base `75115e8` (the feat/liquidator fork point, so `lbr` vs `lmb` isolates the branch alone); `lbr` = `fix/liquidator-blockers` `ca32e94`.

## Method and environment equality
Same `cellb.sh` and `run_v2.py` for every build; pinning, `EXTRA_ENV` (`TOKIO_WORKER_THREADS=8`, `OMS_WORKER_COUNT=4`), runner scripts copied from each commit's own tree. Order rotated per round (lmain lbr lmb / lbr lmb lmain / lmb lmain lbr / lmb lbr lmain), 4 rounds, 4 cells, 48 runs, all passed with 0 rejected; other-tenant CPU 4-31 points, no run needed a repeat (limit 50).

## Result (mean of 4 rounds; us; per-round p99 in brackets)
| cell | build | n | completed/s | ACK p50 | ACK p99 | OPEN p50 | OPEN p99 | OPEN p99.9 | rejected |
|---|---|---|---|---|---|---|---|---|---|
| c1-i20 | lmain | 4 | 38,963 | 38 | 70 (72/68/70/69) | 38 | 80 (82/74/83/80) | 4398 | 0 |
| c1-i20 | lbr | 4 | 38,907 | 38 | 70 (69/74/67/68) | 39 | 85 (76/109/75/80) | 4588 | 0 |
| | Δ vs lmain | | -0.1% | +0.3% | -0.3% | +0.3% | +6.9% | +4.3% | |
| c1-i20 | lmb | 4 | 38,901 | 38 | 69 (71/68/67/68) | 39 | 77 (83/74/74/75) | 4475 | 0 |
| | Δ vs lmain | | -0.2% | +0.4% | -1.9% | +0.4% | -3.7% | +1.7% | |
| c8-i30 | lmain | 4 | 212,823 | 95 | 1579 (2042/1484/1519/1271) | 101 | 7675 (9603/8131/6605/6361) | 23897 | 0 |
| c8-i30 | lbr | 4 | 212,362 | 95 | 1621 (1960/1368/1845/1310) | 102 | 7519 (8457/7678/7417/6523) | 22904 | 0 |
| | Δ vs lmain | | -0.2% | +0.8% | +2.6% | +1.0% | -2.0% | -4.2% | |
| c8-i30 | lmb | 4 | 212,391 | 97 | 1576 (2194/1149/1604/1357) | 103 | 7726 (9218/7615/7184/6889) | 22949 | 0 |
| | Δ vs lmain | | -0.2% | +2.0% | -0.2% | +2.1% | +0.7% | -4.0% | |
| c8-i16 | lmain | 4 | 367,579 | 197 | 6683 (7546/7294/6014/5876) | 220 | 19896 (19552/20976/19654/19400) | 25899 | 0 |
| c8-i16 | lbr | 4 | 366,852 | 196 | 7784 (10613/5989/5883/8651) | 217 | 21488 (24576/20095/18997/22284) | 27273 | 0 |
| | Δ vs lmain | | -0.2% | -0.4% | +16.5% | -1.1% | +8.0% | +5.3% | |
| c8-i16 | lmb | 4 | 364,621 | 207 | 8585 (11313/9174/7673/6179) | 232 | 21611 (23905/22602/19965/19974) | 26847 | 0 |
| | Δ vs lmain | | -0.8% | +5.5% | +28.5% | +5.5% | +8.6% | +3.7% | |
| c8-i12 | lmain | 4 | 432,993 | 348 | 32867 (27167/38772/31882/33647) | 444 | 51501 (52362/54534/50094/49014) | 54739 | 0 |
| c8-i12 | lbr | 4 | 433,536 | 337 | 29821 (32765/31874/27977/26667) | 434 | 50184 (51080/52151/49191/48314) | 55010 | 0 |
| | Δ vs lmain | | +0.1% | -3.1% | -9.3% | -2.2% | -2.6% | +0.5% | |
| c8-i12 | lmb | 4 | 432,130 | 337 | 31495 (39278/29376/30351/26975) | 432 | 53304 (59126/55193/49510/49385) | 56830 | 0 |
| | Δ vs lmain | | -0.2% | -3.2% | -4.2% | -2.6% | +3.5% | +3.8% | |


## Reading it
- Throughput (completed/s): within -0.8% to +0.1% in every cell.
- p50: within +-3% except c8-i16 (+5.5% for the merge base, -1% for the branch): noise.
- p99 and p99.9: the round-to-round spread of one build is larger than any difference between builds (for example c8-i16 OPEN p99, lmain 19.4-21.0 ms, lbr 19.0-24.6 ms, lmb 20.0-23.9 ms; c8-i12 ACK p99, lmain 27-39 ms). The only gaps over 10% (c8-i16 ACK p99 +16.5% for the branch, +28.5% for the merge base) fall inside that spread, and the merge base, which has none of this branch's changes, is the larger one. So no regression is measurable here; no change is attributed to the branch.
- Cause analysis: the branch's order-path changes in this configuration are one atomic-flag read in `check_and_reserve_margin` (lazy valuation off) and code behind the external-liquidator switch, which this runner does not enable. lmain and lmb run the identical `oms` binary, so their differences are noise.

## Not covered
The runner starts neither risk-feed nor liquidator, so the lazy-valuation path (external liquidator mode) is not exercised end to end. Its cost is measured only by the engine-level microbenchmark (`libs/domain/tests/mark_projection_contention.rs`, merge note numbers). An end-to-end cell with risk-feed and the liquidator process, with crossing orders so accounts hold positions, is still to be built.
