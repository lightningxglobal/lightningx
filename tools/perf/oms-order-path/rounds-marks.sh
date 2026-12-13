#!/bin/bash
# usage: rounds-marks.sh BEFORE_LABEL AFTER_LABEL "H1 H2 ..." [rounds]
# Order path with a risk-feed and the liquidator process (OMS_BENCH_MARKS=liquidator) and H seeded accounts that hold a
# position, for the build before and the build after a change of the mark handling, interleaved. Cell tag: rN-CELL@hH.
# H=0 is also run once per round for AFTER with no feed at all (the plain order path, the reference). Both builds must use
# the same runner script (copy the AFTER build's scripts/run_gateway_oms_baseline.py into the BEFORE build's script dir).
H=$(dirname $(readlink -f $0)); mkdir -p /tmp/perf-regress/bisect /dev/shm/oms-split-aeron
cp $H/run_v2.py $H/foreign.sh $H/cellb.sh /tmp/perf-regress/; cp $H/threadtop.sh /tmp/threadtop.sh
C=/tmp/perf-regress/cellb.sh; LOG=/tmp/perf-regress/bisect/rounds-marks-$1-$2.log; : > $LOG
fl() { grep -oE "foreign_cpu_pct=[0-9.]+" $1/foreign.txt | cut -d= -f2 | awk "{s+=\$1; n++} END{printf \"%.0f\", (n?s/n:999)}"; }
SPECS=("c8-i30 8 30 800000" "c8-i16 8 16 800000")
N=${4:-3}
run() { # label tag spec marks holders
  local L=$1 tag=$2 spec=$3
  OMS_BENCH_MARKS=$4 OMS_BENCH_HOLDERS=$5 $C $L $tag "$spec" >> $LOG 2>&1
  local f=$(fl /tmp/perf-regress/bisect/$L/$tag)
  if [ $f -gt 50 ]; then
    echo "$(date +%T) $L $tag foreign=$f -> repeat" >> $LOG
    mv /tmp/perf-regress/bisect/$L/$tag /tmp/perf-regress/bisect/$L/$tag.noisy
    OMS_BENCH_MARKS=$4 OMS_BENCH_HOLDERS=$5 $C $L $tag "$spec" >> $LOG 2>&1; f=$(fl /tmp/perf-regress/bisect/$L/$tag)
  fi
  echo "$(date +%T) CELL $L $tag foreign=$f" >> $LOG
}
for r in $(seq 1 $N); do
  for spec in "${SPECS[@]}"; do
    cell=${spec%% *}
    for h in $3; do
      if [ $((r % 2)) = 1 ]; then ORDER="$1 $2"; else ORDER="$2 $1"; fi
      for L in $ORDER; do run $L r$r-$cell@h$h "$spec" liquidator $h; done
    done
    run $2 r$r-$cell@plain "$spec" "" 0
  done
done
echo "$(date +%T) ALL DONE" >> $LOG
