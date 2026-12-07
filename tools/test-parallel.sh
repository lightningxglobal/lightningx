#!/usr/bin/env bash
# Run the full test suite with test executables in parallel.
#
#   tools/test-parallel.sh [-j N]
#
# The run starts its own PostgreSQL and Redis containers (unique names,
# free localhost ports, removed on exit), so several runs (several
# agents) on one machine share nothing but the drill slots. Each test
# executable gets:
#   - its own database, copied from a migrated template;
#   - its own Redis DB index (one of 16, handed out by flock and flushed
#     before use);
#   - its own scratch dir (TMPDIR and LT_SCRATCH) under $LT_RUNS/<run>;
#   - its own process group, SIGKILLed when it finishes.
# Heavy drills share LT_DRILL_SLOTS slots (default 2: with 3, idle-spinning
# drill services pushed 88's load past its 32 cores) (flock files in $LT_LOCK_DIR,
# shared with every run by this user).
#
# LT_ONLY=<regex> runs only the executables whose name (e.g. chaos_gate2-test)
# matches. Durations are remembered only for full runs.
#
# Tests print "skip: ..." when infrastructure is missing and still pass.
# The run counts those lines; with LT_REQUIRE_INFRA=1 any skip fails it.
set -uo pipefail

J=8
while getopts "j:" o; do case $o in j) J=$OPTARG ;; *) exit 2 ;; esac; done
[ "$J" -le 16 ] || { echo "-j is at most 16 (Redis DB indexes)"; exit 2; }
RUN=lt_$(date +%Y%m%d%H%M%S)_$$
LT_RUNS=${LT_RUNS:-$HOME/lt-runs}
OUT=$LT_RUNS/$RUN
mkdir -p "$OUT/logs" "$OUT/scratch" "$OUT/redis-slots" "$LT_RUNS/locks"
export LT_LOCK_DIR=${LT_LOCK_DIR:-$LT_RUNS/locks} LT_DRILL_SLOTS=${LT_DRILL_SLOTS:-2} LT_PREBUILT=1
cd "$(dirname "$0")/.."
# An sccache server inherits the TMPDIR of the cargo that spawned it and
# keeps it: if that dir is later removed, every compile fails. Builds here
# never pass TMPDIR (env -u), and an existing server must use no TMPDIR or
# the dedicated one.
for pid in $(pgrep -u "$(id -u)" -x sccache); do
  [ -r "/proc/$pid/environ" ] || continue
  tmp=$(tr '\0' '\n' <"/proc/$pid/environ" | sed -n 's/^TMPDIR=//p')
  if [ -n "$tmp" ] && { [ "$tmp" != "$HOME/.cache/sccache-tmp" ] || [ ! -d "$tmp" ]; }; then
    echo "sccache server $pid has TMPDIR=$tmp (want unset or $HOME/.cache/sccache-tmp, existing)."
    echo "With no cargo running: sccache --stop-server; mkdir -p ~/.cache/sccache-tmp;"
    echo "  env TMPDIR=\$HOME/.cache/sccache-tmp sccache --start-server"
    exit 1
  fi
done
free_port() { python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])'; }

# 1. Our own PostgreSQL (tmpfs, no fsync) and Redis, removed on exit.
PG_PORT=$(free_port) REDIS_PORT=$(free_port)
cleanup() { docker rm -f "${RUN}_pg" "${RUN}_redis" >/dev/null 2>&1; }
trap cleanup EXIT
docker run -d --rm --name "${RUN}_pg" -p "127.0.0.1:$PG_PORT:5432" --tmpfs /var/lib/postgresql/data \
  -e POSTGRES_USER=user -e POSTGRES_PASSWORD=password -e POSTGRES_DB=mydb "${LT_PG_IMAGE:-postgres:16}" \
  -c fsync=off -c synchronous_commit=off -c full_page_writes=off -c max_connections=1000 >/dev/null || exit 1
docker run -d --rm --name "${RUN}_redis" -p "127.0.0.1:$REDIS_PORT:6379" "${LT_REDIS_IMAGE:-redis:7-alpine}" \
  --save '' --appendonly no >/dev/null || exit 1
SERVER=postgres://user:password@127.0.0.1:$PG_PORT
psql_admin() { psql "$SERVER/mydb" -qAtX -v ON_ERROR_STOP=1 -c "$1"; }
redis_cmd() { # redis_cmd <db> <command...>: inline command over bash's /dev/tcp
  exec 9<>"/dev/tcp/127.0.0.1/$REDIS_PORT" || return 1
  printf 'SELECT %s\r\n%s\r\nQUIT\r\n' "$1" "${*:2}" >&9; tr -d '\r\n' <&9; exec 9<&-
}
for _ in $(seq 60); do psql_admin "SELECT 1" >/dev/null 2>&1 && redis_cmd 0 PING 2>/dev/null | grep -q PONG && break; sleep 1; done
psql_admin "SELECT 1" >/dev/null || { echo "PostgreSQL container did not come up"; exit 1; }
echo "run $RUN  jobs $J  drill slots $LT_DRILL_SLOTS  pg :$PG_PORT  redis :$REDIS_PORT  out $OUT"

# 2. Build once: every service binary, then every test executable.
t0=$SECONDS
env -u TMPDIR cargo build --locked --bins >"$OUT/build.log" 2>&1 || { echo "build failed: $OUT/build.log"; exit 1; }
env -u TMPDIR cargo test --locked --tests --no-run --message-format=json 2>>"$OUT/build.log" |
  jq -r 'select(.reason=="compiler-artifact" and .executable!=null and .profile.test)
         | "\(.target.name)-\(.target.kind[0])\t\(.executable)\t\(.manifest_path|sub("/[^/]*$";""))"' |
  sort -u >"$OUT/all-executables.tsv"
[ "${PIPESTATUS[0]}" = 0 ] || { echo "test build failed: $OUT/build.log"; exit 1; }
grep -E "^(${LT_ONLY:-.*})"$'\t' "$OUT/all-executables.tsv" >"$OUT/executables.tsv"
echo "built in $((SECONDS - t0)) s: $(wc -l <"$OUT/executables.tsv") executables"

# 3. Template database with every migration.
psql_admin "CREATE DATABASE tpl" || exit 1
mig=$(awk -F'\t' '$1=="migrations-test"{print $2}' "$OUT/all-executables.tsv")
DATABASE_URL=$SERVER/tpl "$mig" --ignored --exact migrate_database_url_only >"$OUT/template.log" 2>&1 ||
  { echo "template migration failed: $OUT/template.log"; exit 1; }

# 4. Longest first, by the durations of earlier runs (unknown = first).
touch "$LT_RUNS/durations.txt"
awk -F'\t' 'FILENAME==ARGV[1]{d[$1]=$2; next} {print (($1 in d)?d[$1]:99999) "\t" $0}' \
  "$LT_RUNS/durations.txt" "$OUT/executables.tsv" | sort -t$'\t' -k1,1nr | cut -f2- >"$OUT/queue.tsv"
[ -s "$OUT/queue.tsv" ] || { echo "empty queue"; exit 1; }

job() {
  local name=$1 exe=$2 dir=$3 db=t$(printf %s "$1" | cksum | cut -d" " -f1) start=$SECONDS rc rdb
  local scratch=$OUT/scratch/$name
  mkdir -p "$scratch"
  # A free Redis DB index; the lock is held (fd 8) until this job ends.
  while :; do
    for rdb in $(seq 0 15); do
      exec 8>"$OUT/redis-slots/$rdb" && flock -n 8 && break 2
    done
    sleep 0.2
  done
  redis_cmd "$rdb" FLUSHDB >/dev/null
  local try
  for try in 1 2 3 4 5; do psql_admin "CREATE DATABASE $db TEMPLATE tpl" >/dev/null 2>&1 && break; sleep 1; done
  [ $try -lt 5 ] || psql_admin "SELECT 1 FROM pg_database WHERE datname = '$db'" | grep -q 1 ||
    { echo "$name: create db failed"; return 1; }
  local redis=redis://127.0.0.1:$REDIS_PORT/$rdb
  ( cd "$dir" && exec 8>&- && exec env DATABASE_URL="$SERVER/$db" REDIS_URL="$redis" CHAOS_REDIS_URL="$redis" \
      QUERY_TEST_REDIS_URL="$redis" TMPDIR="$scratch" LT_SCRATCH="$scratch" CARGO_MANIFEST_DIR="$dir" \
      perl -e 'setpgrp(0,0); exec @ARGV' "$exe" --show-output ) >"$OUT/logs/$name.log" 2>&1 &
  local pid=$!
  wait $pid; rc=$?
  kill -9 -- "-$pid" 2>/dev/null   # whatever the test left behind
  exec 8>&-
  psql_admin "DROP DATABASE IF EXISTS $db WITH (FORCE)" >/dev/null
  [ $rc = 0 ] && rm -rf "$scratch"
  printf '%s\t%s\t%s\n' "$name" $((SECONDS - start)) $rc >>"$OUT/results.tsv"
  printf '%-45s %4ss  %s\n' "$name" $((SECONDS - start)) "$([ $rc = 0 ] && echo ok || echo "FAILED rc=$rc")"
}
export -f job psql_admin redis_cmd
export OUT SERVER REDIS_PORT

# 5. Run.
t1=$SECONDS
tr '\t\n' '\0\0' <"$OUT/queue.tsv" | xargs -0 -n 3 -P "$J" bash -c 'job "$@"' _

# 6. Summary; remember durations for the next run's ordering.
[ -z "${LT_ONLY:-}" ] && cut -f1,2 "$OUT/results.tsv" >"$LT_RUNS/durations.txt"
sum() { grep -ho "test result: [A-Za-z]*\. .*" "$OUT"/logs/*.log | grep -o "[0-9]* $1" | awk '{s+=$1} END{print s+0}'; }
grep -iE '^\s*skip(:| )' "$OUT"/logs/*.log | sed "s|$OUT/logs/||" | sort | uniq -c | sort -rn >"$OUT/skipped.txt"
skipped=$(awk '{s+=$1} END{print s+0}' "$OUT/skipped.txt")
failed=$(awk -F'\t' '$3!=0' "$OUT/results.tsv")
echo "tests run in $((SECONDS - t1)) s; total $((SECONDS - t0)) s"
echo "passed $(sum passed)  failed $(sum failed)  ignored $(sum ignored)  SKIPPED $skipped (list: $OUT/skipped.txt)"
if [ -n "$failed" ]; then echo "FAILED executables (logs in $OUT/logs):"; echo "$failed"; exit 1; fi
if [ "${LT_REQUIRE_INFRA:-0}" = 1 ] && [ "$skipped" != 0 ]; then echo "LT_REQUIRE_INFRA=1 and $skipped skips"; exit 1; fi
echo "all $(wc -l <"$OUT/results.tsv") executables passed"
