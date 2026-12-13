#!/bin/bash
# usage: build.sh <commit> <label>  -> /tmp/perf-bins-<label> + runner scripts copy, same as perf-bisect-tools/build.sh
# (release profile from Cargo.toml: opt 3, lto fat, cgu 1). Never sets TMPDIR (sccache rule).
set -e
C=$1; L=$2
source ~/.cargo/env; unset TMPDIR
W=/home/alpha/work/rs/perf-bisect
[ -d $W ] || git -C /home/alpha/work/rs/matching worktree add -q --detach $W $C
cd $W; git checkout -q --detach $C; git rev-parse HEAD
export CARGO_TARGET_DIR=/home/alpha/perf-target-bisect
t0=$(date +%s)
cargo build -q --release --bin exchange-engine --bin oms --bin desk-server --bin gateway --bin pg-writer
cargo build -q --release -p lightning-test-suite --example ws_ack_latency
mkdir -p /tmp/perf-bins-$L/examples
cp $CARGO_TARGET_DIR/release/{exchange-engine,oms,desk-server,gateway,pg-writer} /tmp/perf-bins-$L/
cp $CARGO_TARGET_DIR/release/examples/ws_ack_latency /tmp/perf-bins-$L/examples/
# mark-feed and liquidator cells (OMS_BENCH_MARKS): only trees that have these binaries
for b in risk-feed liquidator lightning-data; do
  if cargo build -q --release --bin $b 2>/dev/null; then cp $CARGO_TARGET_DIR/release/$b /tmp/perf-bins-$L/; fi
done
rm -rf /home/alpha/perf-bisect-tools/scripts/$L; cp -r $W/scripts /home/alpha/perf-bisect-tools/scripts/$L
git rev-parse HEAD > /tmp/perf-bins-$L/COMMIT
sha256sum /tmp/perf-bins-$L/exchange-engine /tmp/perf-bins-$L/oms | cut -c1-12
echo "built $L in $(( $(date +%s)-t0 ))s"
