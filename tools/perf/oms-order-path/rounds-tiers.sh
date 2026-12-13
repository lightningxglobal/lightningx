#!/bin/bash
# usage: rounds-tiers.sh LABEL HOLDERS [rounds]
# Splits the p50 growth with holders into tiers, i30 cell, same build:
#   seed   = holder rows only                          (OMS_BENCH_MARKS=seed)
#   still  = + risk-feed + liquidator, marks not moving (OMS_BENCH_MARKS=liquidator OMS_BENCH_MARK_MOVE=0)
#   nostate = still, but the OMS's liq-state publisher (sweeps all holders to the liquidator) is off (OMS_BENCH_NO_STATE=1)
# Interleaved, order rotated per round. Cell tag: rN-c8-i30@TIER.
H=$(dirname $(readlink -f $0)); mkdir -p /tmp/perf-regress/bisect /dev/shm/oms-split-aeron
cp $H/run_v2.py $H/foreign.sh $H/cellb.sh /tmp/perf-regress/; cp $H/threadtop.sh /tmp/threadtop.sh
C=/tmp/perf-regress/cellb.sh; L=$1; N=${3:-3}; LOG=/tmp/perf-regress/bisect/rounds-tiers-$L.log; : > $LOG
TIERS=(seed still nostate)
for r in $(seq 1 $N); do
  for k in 0 1 2; do
    t=${TIERS[$(( (k + r - 1) % 3 ))]}
    case $t in
      seed)   M=seed;      V=1 ;;
      still)  M=liquidator; V=0 ;;
      nostate) M=liquidator; V=0; export OMS_BENCH_NO_STATE=1 ;;
    esac
    [ $t = nostate ] || unset OMS_BENCH_NO_STATE
    OMS_BENCH_MARKS=$M OMS_BENCH_MARK_MOVE=$V OMS_BENCH_HOLDERS=$2 $C $L r$r-c8-i30@$t "c8-i30 8 30 800000" >> $LOG 2>&1
    echo "$(date +%T) CELL $L r$r-c8-i30@$t" >> $LOG
  done
done
echo "$(date +%T) ALL DONE" >> $LOG
