"""Summarise knee.sh: python3 knee_summary.py LABEL_A LABEL_B  (run in /tmp/perf-regress/bisect).
Per cell and build: median sent/s, send_to_ack p50/p99, engine batch time (burst stats avg of avgs, max of maxes)."""
import os, glob, json, re, statistics as st, sys, collections
PREFIX = os.environ.get("KNEE_TAG", "k")
for L in sys.argv[1:]:
    cells = collections.defaultdict(list)
    for d in sorted(glob.glob(f"{L}/{PREFIX}?-c*")):
        if d.endswith(".noisy"): continue
        cell = d.split("-", 1)[1]
        try:
            r = [json.loads(x) for x in open(d + "/results.jsonl")]
        except OSError: continue
        r = [x for x in r if x["layout"] == "split" and x.get("passed")]
        if not r: continue
        q = r[0]["quantiles_us"]["send_to_ack"]
        avgs, mx = [], 0
        for lg in glob.glob(d + "/*split/exchange-engine.log"):
            for m in re.finditer(r"batch_dur_us avg=(\d+) max=(\d+)", open(lg, errors="replace").read()):
                avgs.append(int(m[1])); mx = max(mx, int(m[2]))
        cells[cell].append((r[0]["send_per_second"], q["p50"], q["p99"], st.mean(avgs) if avgs else -1, mx))
    for c in sorted(cells, key=lambda s: -int(s.split("-i")[1])):
        v = cells[c]; med = lambda i: st.median(x[i] for x in v)
        print("%-6s %-9s n=%d  sent/s %8.0f  p50 %8.1f  p99 %9.1f  engine batch avg %6.1f us  max %7d us" % (L, c, len(v), med(0), med(1), med(2), med(3), max(x[4] for x in v)))
