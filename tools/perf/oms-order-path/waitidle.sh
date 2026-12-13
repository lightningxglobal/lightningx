#!/bin/bash
# Poll every 5 min (load + foreign CPU from top); start cells.sh after 3 consecutive clean samples (~10 min).
mkdir -p /tmp/perf-regress/bisect; L=${1:-ebase}; LOG=/tmp/perf-regress/bisect/$L-wait.log; c=0
while true; do
  f=$(top -b -n 2 -d 2 -w 250 | awk "/^top -/{n++} n==2 && /^ *[0-9]+ /" | awk "\$12 !~ /^(top|awk)\$/ {s+=\$9} END{printf \"%.0f\", s}")
  l=$(cut -d" " -f1 /proc/loadavg)
  if [ $f -lt 50 ]; then c=$((c+1)); else c=0; fi
  echo "$(date +%T) load=$l foreign=$f clean_streak=$c" >> $LOG
  if [ $c -ge 3 ]; then echo "$(date +%T) START cells" >> $LOG; $(dirname $(readlink -f $0))/cells.sh $L 3; echo "$(date +%T) FINISHED" >> $LOG; exit 0; fi
  sleep 300
done
