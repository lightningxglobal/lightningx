#!/usr/bin/env python3
"""Reference mark poster: posts fixed mark prices to every OMS shard.

For tests only, not the index service: in production a fixed price never
moves, so marks look fresh while liquidation keeps using a wrong price. Posts
MARK_PRICES to each MARK_POST_TARGETS management port every
MARK_STALE_MS / 3 with an increasing seq, and logs non-200 answers and
ignored marks.

  MARK_POST_TARGETS  host:port,host:port  every OMS shard's MGMT_ADDR
  OMS_MGMT_TOKEN     the management bearer token
  MARK_PRICES        SYMBOL=price_atoms,...  e.g. BTC_USDT=4500000000000
  MARK_STALE_MS      default 30000
  MARK_SOURCE        default "mark-poster"
"""
import json
import os
import sys
import time
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen


def main():
    targets = [t.strip() for t in os.environ["MARK_POST_TARGETS"].split(",") if t.strip()]
    token = os.environ["OMS_MGMT_TOKEN"]
    marks = []
    for pair in os.environ["MARK_PRICES"].split(","):
        symbol, price = pair.strip().split("=")
        marks.append({"symbol": symbol, "price_atoms": int(price)})
    period = int(os.environ.get("MARK_STALE_MS", "30000")) / 3000
    source = os.environ.get("MARK_SOURCE", "mark-poster")
    # Wall-clock milliseconds: still increasing after a poster restart.
    while True:
        body = json.dumps({"source": source, "seq": time.time_ns() // 1_000_000, "marks": marks}).encode()
        for target in targets:
            request = Request(f"http://{target}/mgmt/v1/mark-prices", data=body, headers={
                "Authorization": f"Bearer {token}", "Content-Type": "application/json"})
            try:
                with urlopen(request, timeout=5) as response:
                    answer = json.load(response)
                    if answer.get("ignored"):
                        print(f"{target}: ignored {answer['ignored']}", file=sys.stderr, flush=True)
            except HTTPError as error:
                print(f"{target}: HTTP {error.code} {error.read()[:200]!r}", file=sys.stderr, flush=True)
            except (URLError, OSError) as error:
                print(f"{target}: {error}", file=sys.stderr, flush=True)
        time.sleep(period)


if __name__ == "__main__":
    main()
