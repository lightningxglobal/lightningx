#!/usr/bin/env bash
# Compare klines served by the public gateway (memory) with the data service
# (PostgreSQL). Bars are joined on time; the newest two on each side are left
# out because they are still forming or the two services bucket a boundary
# trade by their own receive time.
#
#   NEW=http://localhost:4010 TRUTH=http://localhost:4002 SYMBOLS="BTC_USDT ETH_USDT" scripts/compare_market_rest.sh
set -euo pipefail
NEW="${NEW:-http://localhost:4010}"
TRUTH="${TRUTH:-http://localhost:4002}"
SYMBOLS="${SYMBOLS:-BTC_USDT ETH_USDT SOL_USDT}"
MIN_BARS="${MIN_BARS:-10}"
INTERVALS="${INTERVALS:-1m 5m 15m 1h}"

python3 - "$NEW" "$TRUTH" "$MIN_BARS" "$INTERVALS" $SYMBOLS <<'PY'
import json, sys, urllib.request

new, truth, min_bars = sys.argv[1], sys.argv[2], int(sys.argv[3])
intervals, symbols = sys.argv[4].split(), sys.argv[5:]

def get(base, path):
    with urllib.request.urlopen(base + path, timeout=10) as r:
        return json.load(r)

def fail(msg):
    print("MARKET-REST-DIFF", msg)
    sys.exit(1)

for symbol in symbols:
    for interval in intervals:
        q = f"/api/klines?symbol={symbol}&interval={interval}&limit=200"
        a = {b["time"]: b for b in get(new, q)[:-2]}
        b = {b["time"]: b for b in get(truth, q)[:-2]}
        common = sorted(set(a) & set(b))
        if len(common) < min_bars:
            fail(f"{symbol} {interval}: not enough data, {len(common)} common bars (gateway {len(a)}, data service {len(b)})")
        missing = [t for t in b if a and min(a) < t < max(a) and t not in a]
        if missing:
            fail(f"{symbol} {interval}: gateway lacks bars the data service has: {missing[:5]}")
        for t in common:
            x, y = a[t], b[t]
            for k in ("open", "high", "low", "close"):
                if x[k] != y[k]:
                    fail(f"{symbol} {interval} time={t} {k}: gateway {x[k]} data service {y[k]}")
            if abs(x["volume"] - y["volume"]) > 0.01 * max(abs(y["volume"]), 1e-12):
                fail(f"{symbol} {interval} time={t} volume: gateway {x['volume']} data service {y['volume']}")
        print(f"ok {symbol} {interval}: {len(common)} bars")

known = set(get(truth, "/api/symbols"))
for t in get(new, "/api/tickers"):
    if t["symbol"] not in known:
        fail(f"ticker for unknown symbol {t['symbol']}")
print("MARKET-REST-SAME")
PY
