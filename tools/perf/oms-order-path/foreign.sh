#!/bin/bash
# usage: foreign.sh OUTFILE — while the bench client runs: 3 x 2 s top samples of the CPU used by processes that
# are not part of this bench (sum of %CPU; 100 = one CPU), plus the foreign processes above 0.5%.
OUT=$1
for i in $(seq 1 600); do pgrep -x ws_ack_latency >/dev/null && break; sleep 0.1; done
sleep 1
c=$(docker ps --format '{{.Names}}' | grep oms-bench- | head -1)
bench=" $(pgrep -x 'oms|gateway|exchange-engine|pg-writer|aeronmd|ws_ack_latency' | tr '\n' ' ') $(docker top $c -eo pid 2>/dev/null | tail -n +2 | tr '\n' ' ') $$ "
for k in 1 2 3; do
  pgrep -x ws_ack_latency >/dev/null || break
  top -b -n 2 -d 2 -w 250 | awk '/^top -/{n++} n==2 && /^ *[0-9]+ /' | awk -v bench="$bench" '
    index(bench, " " $1 " ") == 0 && $12 !~ /^(top|docker-proxy|python3|perf|sleep|bash|awk|pgrep)$/ {s+=$9; if ($9>0.5) l=l" "$12"("$1")="$9}
    END{printf "foreign_cpu_pct=%.1f top:%s\n", s, l}'
done > $OUT
