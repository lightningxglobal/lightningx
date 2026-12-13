#!/usr/bin/env python3
"""Summarize rounds.sh results: mean over rounds per (cell, build), and each build's change against the first label.

usage: summarize.py LABEL_A LABEL_B [LABEL_C]   (A is the base; reads /tmp/perf-regress/bisect/LABEL/rN-CELL/results.jsonl)
Runs renamed *.noisy (other tenants above 50 points) are skipped.
"""
import glob, json, os, re, sys
from statistics import mean

ROOT = "/tmp/perf-regress/bisect"
labels = sys.argv[1:]
rows = {}
for label in labels:
    for d in glob.glob(f"{ROOT}/{label}/r*-*"):
        m = re.match(r"r(\d+)-(.+)$", os.path.basename(d))
        if not m or d.endswith(".noisy"):
            continue
        for line in open(f"{d}/results.jsonl"):
            r = json.loads(line)
            if r["layout"] != "split" or not r.get("passed"):
                continue
            q = r["quantiles_us"]
            rows.setdefault((m.group(2), label), []).append({
                "done": r["open_per_second"], "ack50": q["send_to_ack"]["p50"], "ack99": q["send_to_ack"]["p99"],
                "open50": q["send_to_first_order_update"]["p50"], "open99": q["send_to_first_order_update"]["p99"],
                "open999": q["send_to_first_order_update"]["p99.9"], "rej": int(r["wire"].get("rejected", 0))})
def order(c):
    name, _, variant = c.partition("@")
    return (int(name.split("-")[0][1:]), -int(name.split("-i")[1]), variant != "plain", int(variant[1:]) if variant.startswith("h") else 0)
cells = sorted({c for c, _ in rows}, key=order)
print("| cell | build | n | completed/s | ACK p50 | ACK p99 | OPEN p50 | OPEN p99 | OPEN p99.9 | rejected |")
print("|---|---|---|---|---|---|---|---|---|---|")
for c in cells:
    base = None
    for label in labels:
        rs = rows.get((c, label))
        if not rs:
            continue
        m = {k: mean(x[k] for x in rs) for k in rs[0]}
        reps = lambda k: "/".join(f"{x[k]:.0f}" for x in rs)
        print(f"| {c} | {label} | {len(rs)} | {m['done']:,.0f} | {m['ack50']:.0f} | {m['ack99']:.0f} ({reps('ack99')}) | {m['open50']:.0f} | {m['open99']:.0f} ({reps('open99')}) | {m['open999']:.0f} | {m['rej']:.0f} |")
        if base is None:
            base = m
        else:
            d = lambda k: f"{(m[k] / base[k] - 1) * 100:+.1f}%"
            print(f"| | Δ vs {labels[0]} | | {d('done')} | {d('ack50')} | {d('ack99')} | {d('open50')} | {d('open99')} | {d('open999')} | |")
