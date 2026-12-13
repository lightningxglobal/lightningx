#!/bin/bash
# usage: rounds.sh LABEL_A LABEL_B [LABEL_C]  (labels built by build.sh)
# Interleaved rounds of the perf-regress cells; the label order rotates each round so no build is always first.
H=$(dirname $(readlink -f $0)); mkdir -p /tmp/perf-regress/bisect
cp $H/run_v2.py $H/foreign.sh $H/cellb.sh /tmp/perf-regress/; cp $H/threadtop.sh /tmp/threadtop.sh
C=/tmp/perf-regress/cellb.sh; LOG=/tmp/perf-regress/bisect/rounds-$1-$2.log; : > $LOG
fl() { grep -oE "foreign_cpu_pct=[0-9.]+" $1/foreign.txt | cut -d= -f2 | awk "{s+=\$1; n++} END{printf \"%.0f\", (n?s/n:999)}"; }
SPECS=("c1-i20 1 20 300000" "c8-i30 8 30 800000" "c8-i16 8 16 800000" "c8-i12 8 12 1000000")
A=$1; B=$2; Cc=${3:-}
ORDERS=("$A $B $Cc" "$Cc $B $A" "$B $A $Cc" "$B $Cc $A")
for r in 1 2 3 4; do for spec in "${SPECS[@]}"; do
  for L in ${ORDERS[$((r-1))]}; do
    tag=r$r-${spec%% *}
    $C $L $tag "$spec" >> $LOG 2>&1
    f=$(fl /tmp/perf-regress/bisect/$L/$tag)
    if [ $f -gt 50 ]; then
      echo "$(date +%T) $L $tag foreign=$f -> repeat" >> $LOG
      mv /tmp/perf-regress/bisect/$L/$tag /tmp/perf-regress/bisect/$L/$tag.noisy
      $C $L $tag "$spec" >> $LOG 2>&1; f=$(fl /tmp/perf-regress/bisect/$L/$tag)
    fi
    echo "$(date +%T) CELL $L $tag foreign=$f" >> $LOG
  done
done; done
echo "$(date +%T) ALL DONE" >> $LOG
