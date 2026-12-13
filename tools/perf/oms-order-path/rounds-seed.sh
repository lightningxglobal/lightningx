#!/bin/bash
# usage: rounds-seed.sh LABEL "H1 H2 ..." [rounds]
# Same order path, N seeded holder rows but NO feed/liquidator/mark moves (OMS_BENCH_MARKS=seed), against H=0 (plain).
# Isolates what the size of the account data alone does to order latency. Cell tag: rN-CELL@sH.
H=$(dirname $(readlink -f $0)); mkdir -p /tmp/perf-regress/bisect /dev/shm/oms-split-aeron
cp $H/run_v2.py $H/foreign.sh $H/cellb.sh /tmp/perf-regress/; cp $H/threadtop.sh /tmp/threadtop.sh
C=/tmp/perf-regress/cellb.sh; LOG=/tmp/perf-regress/bisect/rounds-seed-$1.log; : > $LOG
SPECS=("c8-i30 8 30 800000")
for r in $(seq 1 ${3:-3}); do
  for spec in "${SPECS[@]}"; do
    cell=${spec%% *}
    set -- "$1" "$2" "${3:-3}"
    ALL="0 $2"; [ $((r % 2)) = 0 ] && ALL=$(echo $ALL | tr ' ' '\n' | tac | tr '\n' ' ')
    for h in $ALL; do
      OMS_BENCH_MARKS=seed OMS_BENCH_HOLDERS=$h $C $1 r$r-$cell@s$h "$spec" >> $LOG 2>&1
      echo "$(date +%T) CELL $1 r$r-$cell@s$h" >> $LOG
    done
  done
done
echo "$(date +%T) ALL DONE" >> $LOG
