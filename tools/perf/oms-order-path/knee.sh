#!/bin/bash
# usage: knee.sh LABEL_A LABEL_B [rounds]   (labels built by build.sh; see README "Knee and engine batch time")
# Sweeps the 8-connection cells from light load to saturation for two builds, interleaved, and keeps
# the engine's own "burst stats" lines, so one run gives both the throughput knee and the matching batch time.
H=$(dirname $(readlink -f $0)); mkdir -p /tmp/perf-regress/bisect
cp $H/run_v2.py $H/foreign.sh $H/cellb.sh /tmp/perf-regress/; cp $H/threadtop.sh /tmp/threadtop.sh
C=/tmp/perf-regress/cellb.sh; A=$1; B=$2; R=${3:-3}; LOG=/tmp/perf-regress/bisect/knee-$A-$B.log; : > $LOG
fl() { grep -oE "foreign_cpu_pct=[0-9.]+" $1/foreign.txt | cut -d= -f2 | awk "{s+=\$1; n++} END{printf \"%.0f\", (n?s/n:999)}"; }
ALL=("c8-i30 8 30 800000" "c8-i20 8 20 800000" "c8-i16 8 16 800000" "c8-i14 8 14 900000" "c8-i12 8 12 1000000" "c8-i10 8 10 1000000" "c8-i8 8 8 1000000")
# KNEE_CELLS="c8-i20 c8-i12" runs only those cells; KNEE_TAG changes the result prefix (default k)
SPECS=(); for sp in "${ALL[@]}"; do [ -z "$KNEE_CELLS" ] || [[ " $KNEE_CELLS " == *" ${sp%% *} "* ]] && SPECS+=("$sp"); done
TAG=${KNEE_TAG:-k}
for r in $(seq 1 $R); do
  if [ $((r%2)) = 1 ]; then ORD="$A $B"; else ORD="$B $A"; fi
  for spec in "${SPECS[@]}"; do for L in $ORD; do
    tag=$TAG$r-${spec%% *}
    $C $L $tag "$spec" >> $LOG 2>&1
    f=$(fl /tmp/perf-regress/bisect/$L/$tag)
    if [ $f -gt 50 ]; then
      echo "$(date +%T) $L $tag foreign=$f -> repeat" >> $LOG
      mv /tmp/perf-regress/bisect/$L/$tag /tmp/perf-regress/bisect/$L/$tag.noisy
      $C $L $tag "$spec" >> $LOG 2>&1; f=$(fl /tmp/perf-regress/bisect/$L/$tag)
    fi
    echo "$(date +%T) CELL $L $tag foreign=$f" >> $LOG
  done; done
done
echo "$(date +%T) ALL DONE" >> $LOG
