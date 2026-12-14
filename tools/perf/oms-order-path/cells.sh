#!/bin/bash
# usage: cells.sh <label> [rounds]   -- engine/full-stack perf baseline with /tmp/perf-regress/cellb.sh
#   cells: c1-i20 (low-load latency), c8-i16 (latency under load), c8-i10 (throughput knee)
#   a cell is repeated once when mean foreign CPU > 50 points (both kept in the log; the repeat is used)
L=$1; N=${2:-3}
# /tmp is tmpfs (lost on reboot): restore the harness from this directory
H=$(dirname $(readlink -f $0)); mkdir -p /tmp/perf-regress/bisect
cp $H/run_v2.py $H/foreign.sh $H/cellb.sh /tmp/perf-regress/; cp $H/threadtop.sh /tmp/threadtop.sh
[ -x /tmp/perf-bins-$L/oms ] || { echo "missing /tmp/perf-bins-$L: run build.sh first"; exit 1; }
 C=/tmp/perf-regress/cellb.sh; LOG=/tmp/perf-regress/bisect/$L-cells.log
fl() { grep -oE "foreign_cpu_pct=[0-9.]+" $1/foreign.txt | cut -d= -f2 | awk "{s+=\$1; n++} END{printf \"%.0f\", (n?s/n:999)}"; }
SPECS=("c1-i20 1 20 300000" "c8-i16 8 16 800000" "c8-i10 8 10 1000000")
for r in $(seq 1 $N); do for spec in "${SPECS[@]}"; do
  tag=r$r-${spec%% *}
  $C $L $tag "$spec" >> $LOG 2>&1
  f=$(fl /tmp/perf-regress/bisect/$L/$tag)
  if [ $f -gt 50 ]; then
    echo "$(date +%T) $tag foreign=$f -> repeat" >> $LOG
    mv /tmp/perf-regress/bisect/$L/$tag /tmp/perf-regress/bisect/$L/$tag.noisy
    $C $L $tag "$spec" >> $LOG 2>&1; f=$(fl /tmp/perf-regress/bisect/$L/$tag)
  fi
  echo "$(date +%T) CELL $tag foreign=$f" >> $LOG
done; done
echo "$(date +%T) CELLS $L DONE" >> $LOG
