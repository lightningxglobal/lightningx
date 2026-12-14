# OMS order-path regression (88)

Full-stack latency and throughput of the split OMS (1 gateway + 1 OMS shard + matcher + pg-writer, Aeron IPC) on the Linux perf host. Used to compare a branch against main. Kept in the repo because it is the standing regression test.

Method (owner rule): both builds go through the same cell script with the same pinning, the same env, the same release profile; every cell is run for each build in interleaved order; a run is repeated when the CPU used by other tenants is above 50 points; every difference in the report needs a cause (proved, or marked as a guess).

## Files
- `build.sh COMMIT LABEL` builds the binaries and the runner scripts of that commit into `/tmp/perf-bins-LABEL` (needs the commit in the host's repo; never builds with `TMPDIR` set, sccache rule).
- `cellb.sh LABEL TAG "name sockets interval_us samples"` runs one cell: pinned spinners on isolated CPUs 0-14, client on 16-29, fresh tmpfs PostgreSQL and Aeron dir per cell. `CROSS=1 WRITERS=8 BATCH=5000` makes the orders cross.
- `run_v2.py` is the runner wrapper (pinning map, extra env), `foreign.sh` samples other tenants' CPU, `threadtop.sh` per-thread CPU.
- `cells.sh LABEL [rounds]` runs the three standard cells of one build; `waitidle.sh` waits for a quiet host first.
- `rounds.sh A B [C]` runs the cells for two or three builds, interleaved (A B C / C B A / B A C / B C A).

`runenv/LABEL` (in `/home/alpha/perf-bisect-tools`) is sourced by `cellb.sh` for that build only; use it to start beacon (`export OMS_BENCH_BEACON=.../beacon`) for a tracing build and compare it with the same commit without it.

`/tmp` on the host is tmpfs and is lost on reboot; the scripts copy themselves back into `/tmp/perf-regress`. Results land in `/tmp/perf-regress/bisect/LABEL/TAG/` and the log in `/tmp/perf-regress/bisect/rounds-*.log`.

## Cells
`c1-i20` low load, `c8-i30`/`c8-i16` under load, `c8-i12` near the knee (`cN-iI`: N connections, I microseconds between sends). Earlier reports: `docs/perf/2026-12-06-data-model-phase1-regression.md`, `docs/perf/2026-12-07-oms-presize-remeasure.md`.

## Host
Ryzen 9 7945HX, kernel with `isolcpus=0-11`, `performance` governor, Docker `postgres:16`, C `aeronmd`. The host is shared with other tenants: check `foreign.txt` of each run.

## Not covered
The runner starts no risk-feed and no liquidator, so the OMS runs with eager valuation. The engine-level microbenchmark `libs/domain/tests/mark_projection_contention.rs` covers the mark projection (see its header).
