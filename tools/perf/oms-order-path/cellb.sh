#!/bin/bash
# bisect copy of cell.sh: identical except RUNNER_DIR map (any build label) and output under /tmp/perf-regress/bisect
# usage: cellb.sh BUILD TAG "name sockets interval samples"
#   env: CROSS=1 WRITERS=8 BATCH=n  (crossing run), MORE_ENV=',"K":"V"', CT=client timeout s
# Same placement as /tmp/table88.sh (split, OMS_WORKER_COUNT=4, TOKIO_WORKER_THREADS=8).
B=$1; TAG=$2; set -- $3
case $B in
  base) export RUNNER_DIR=/home/alpha/work/rs/perf-base/scripts ;;
  *) export RUNNER_DIR=/home/alpha/perf-bisect-tools/scripts/$B ;;
esac
# Per-build runner env (e.g. OMS_BENCH_BEACON for a tracing build): /home/alpha/perf-bisect-tools/runenv/$B, sourced here.
unset OMS_BENCH_BEACON OMS_BENCH_BEACON_FLUSH_SECS
[ -f /home/alpha/perf-bisect-tools/runenv/$B ] && . /home/alpha/perf-bisect-tools/runenv/$B
export BUILD=$B IO_MASK=16-29 IO_PINS="[]" CLIENT_CPUS=16-29 SHARED=16-29 TOP_DELAY=${TOP_DELAY:-2} PACER_CPU=30
EXTRA='"TOKIO_WORKER_THREADS":"8","OMS_WORKER_COUNT":"4"'
if [ -n "$CROSS" ]; then
  EXTRA="$EXTRA,\"WS_PROBE_CROSS\":\"1\",\"PG_WRITER_PARALLEL\":\"$WRITERS\",\"PG_WRITER_BATCH\":\"$BATCH\""
  export FINAL_SQL=${FINAL_SQL:-20}
fi
[ -f /home/alpha/perf-bisect-tools/env/$B ] && MORE_ENV="$MORE_ENV$(cat /home/alpha/perf-bisect-tools/env/$B)"  # per-build env (ablation)
export EXTRA_ENV="{$EXTRA$MORE_ENV}"
mkdir -p /dev/shm/oms-split-aeron  # tmpfs: gone after a reboot
OUT=/tmp/perf-regress/bisect/$B/$TAG; rm -rf $OUT; mkdir -p $OUT
echo "$(date -Is) $B $TAG $* EXTRA_ENV=$EXTRA_ENV" > $OUT/cmd.txt
uptime >> $OUT/cmd.txt
env | grep -E "^(BUILD|RUNNER_DIR|IO_MASK|IO_PINS|CLIENT_CPUS|SHARED|PACER_CPU|TOP_DELAY|EXTRA_ENV|FINAL_SQL|EXTRA_FINAL_SQL|CROSS_DRAIN|OMS_BENCH_RUST_LOG|CLIENT_WORKERS|CT)=" | sort >> $OUT/cmd.txt
echo "runner: run_v2.py $1 $2 $3 $4 split ${CLIENT_WORKERS:-6} -- --bin-dir /tmp/perf-bins-$B --aeronmd /usr/local/bin/aeronmd --ipc-term-length 4m --client-timeout ${CT:-150}" >> $OUT/cmd.txt
/tmp/perf-regress/foreign.sh $OUT/foreign.txt &
FPID=$!
python3 /tmp/perf-regress/run_v2.py $1 $2 $3 $4 split ${CLIENT_WORKERS:-6} -- \
  --bin-dir /tmp/perf-bins-$B --aeronmd /usr/local/bin/aeronmd --output $OUT --ipc-term-length 4m \
  --aeron-runtime-dir /dev/shm/oms-split-aeron --binary-sha $B --client-timeout ${CT:-150} > $OUT/runner.out 2>&1
rm -rf /dev/shm/oms-split-aeron/* 2>/dev/null
wait $FPID 2>/dev/null
find $OUT -name pairs.tsv -delete  # /tmp has a per-user quota; the runner already audited the pairs
grep -l -i "quota exceeded" $OUT/runner.out $OUT/*/*.log 2>/dev/null | sed "s/^/QUOTA-ERROR /"
docker ps -a --filter name=oms-bench- --filter status=exited -q | xargs -r docker rm >/dev/null
echo "$B $TAG done: $(grep -E ' (True|False) ' $OUT/runner.out | cut -c1-120)"
