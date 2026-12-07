#!/usr/bin/env bash
# Run the full test suite with test executables in parallel.
#
#   DATABASE_URL=postgres://user:pw@host:port/mydb tools/test-parallel.sh [-j N]
#
# Each test executable gets its own database (copied from a migrated
# template), its own scratch dir (TMPDIR and LT_SCRATCH) and its own
# process group, which is SIGKILLed when it finishes. Heavy drills share
# LT_DRILL_SLOTS slots (flock files in $LT_LOCK_DIR, shared with any
# other run by this user). Logs: $LT_RUNS/<run>/logs/<executable>.log.
# Several runs (several agents) can share one PG server and one machine.
set -uo pipefail

J=8
while getopts "j:" o; do case $o in j) J=$OPTARG ;; *) exit 2 ;; esac; done
: "${DATABASE_URL:?set DATABASE_URL to any existing database on the PG server}"
SERVER=${DATABASE_URL%/*}
RUN=lt_$(date +%Y%m%d%H%M%S)_$$
LT_RUNS=${LT_RUNS:-$HOME/lt-runs}
OUT=$LT_RUNS/$RUN
mkdir -p "$OUT/logs" "$OUT/scratch" "$LT_RUNS/locks"
export LT_LOCK_DIR=${LT_LOCK_DIR:-$LT_RUNS/locks} LT_DRILL_SLOTS=${LT_DRILL_SLOTS:-3} LT_PREBUILT=1
psql_admin() { psql "$DATABASE_URL" -qAtX -v ON_ERROR_STOP=1 -c "$1"; }
cd "$(dirname "$0")/.."
echo "run $RUN  jobs $J  drill slots $LT_DRILL_SLOTS  out $OUT"

# 1. Build once: every service binary, then every test executable.
t0=$SECONDS
cargo build --locked --bins >"$OUT/build.log" 2>&1 || { echo "build failed: $OUT/build.log"; exit 1; }
cargo test --locked --tests --no-run --message-format=json 2>>"$OUT/build.log" |
  jq -r 'select(.reason=="compiler-artifact" and .executable!=null and .profile.test)
         | "\(.target.name)-\(.target.kind[0])\t\(.executable)\t\(.manifest_path|sub("/[^/]*$";""))"' |
  sort -u >"$OUT/executables.tsv"
[ "${PIPESTATUS[0]}" = 0 ] || { echo "test build failed: $OUT/build.log"; exit 1; }
echo "built in $((SECONDS - t0)) s: $(wc -l <"$OUT/executables.tsv") executables"

# 2. Template database with every migration.
psql_admin "CREATE DATABASE ${RUN}_tpl" || exit 1
mig=$(awk -F'\t' '$1=="migrations-test"{print $2}' "$OUT/executables.tsv")
DATABASE_URL=$SERVER/${RUN}_tpl "$mig" --ignored --exact migrate_database_url_only >"$OUT/template.log" 2>&1 ||
  { echo "template migration failed: $OUT/template.log"; exit 1; }

# 3. Longest first, by the durations of earlier runs (unknown = first).
touch "$LT_RUNS/durations.txt"
awk -F'\t' 'NR==FNR{d[$1]=$2; next} {print (($1 in d)?d[$1]:99999) "\t" $0}' \
  "$LT_RUNS/durations.txt" "$OUT/executables.tsv" | sort -t$'\t' -k1,1nr | cut -f2- >"$OUT/queue.tsv"

job() {
  local name=$1 exe=$2 dir=$3 db=${RUN}_$(printf %s "$1" | cksum | cut -d" " -f1) start=$SECONDS rc
  local scratch=$OUT/scratch/$name
  mkdir -p "$scratch"
  psql_admin "CREATE DATABASE $db TEMPLATE ${RUN}_tpl" >/dev/null || { echo "$name: create db failed"; return 1; }
  ( cd "$dir" && exec env DATABASE_URL="$SERVER/$db" TMPDIR="$scratch" LT_SCRATCH="$scratch" \
      CARGO_MANIFEST_DIR="$dir" perl -e 'setpgrp(0,0); exec @ARGV' "$exe" ) \
    >"$OUT/logs/$name.log" 2>&1 &
  local pid=$!
  wait $pid; rc=$?
  kill -9 -- "-$pid" 2>/dev/null   # whatever the test left behind
  psql_admin "DROP DATABASE IF EXISTS $db WITH (FORCE)" >/dev/null
  [ $rc = 0 ] && rm -rf "$scratch"
  printf '%s\t%s\t%s\n' "$name" $((SECONDS - start)) $rc >>"$OUT/results.tsv"
  printf '%-45s %4ss  %s\n' "$name" $((SECONDS - start)) "$([ $rc = 0 ] && echo ok || echo "FAILED rc=$rc")"
}
export -f job psql_admin
export RUN OUT SERVER DATABASE_URL

# 4. Run.
t1=$SECONDS
tr '\t\n' '\0\0' <"$OUT/queue.tsv" | xargs -0 -n 3 -P "$J" bash -c 'job "$@"' _
psql_admin "DROP DATABASE IF EXISTS ${RUN}_tpl WITH (FORCE)" >/dev/null

# 5. Summary; remember durations for the next run's ordering.
cut -f1,2 "$OUT/results.tsv" >"$LT_RUNS/durations.txt"
passed=$(grep -ho 'test result: [A-Za-z]*\. [0-9]* passed' "$OUT"/logs/*.log | awk '{s+=$4} END{print s+0}')
failed=$(awk -F'\t' '$3!=0' "$OUT/results.tsv")
echo "tests run in $((SECONDS - t1)) s; total $((SECONDS - t0)) s; $passed tests passed"
if [ -n "$failed" ]; then echo "FAILED executables (logs in $OUT/logs):"; echo "$failed"; exit 1; fi
echo "all $(wc -l <"$OUT/results.tsv") executables passed"
