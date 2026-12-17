"""Admin-facing view of the local matcher controller. Never expose release paths."""
import re
from pathlib import Path
from matcher_admin import load, other, pair_settings, require
from matcher_ops import check_paths, inspect_pair, verify
from matcher_reconciliation import report


def status(nodes, versions):
    def public(node):
        result = {k: node[k] for k in ("primary", "accepting", "ready", "unreachable", "version") if k in node}
        result.update({k: str(node[k]) for k in ("seq", "epoch", "durable", "catalog") if k in node})
        return result
    return dict(versions=sorted(versions), nodes={
        symbol: {slot: public(node) for slot, node in slots.items()} for symbol, slots in nodes.items()
    })


def outcome(op, nodes, symbols, history, reconciliation):
    req = op["request"]
    counts = reconciliation.get("counts", {})
    result = "unknown"
    if op["phase"] in ("cancelled", "failed_stop"):
        result = "failed"
    elif op["phase"] == "done" and verify(op, nodes, symbols, history):
        if reconciliation["status"] == "complete" and counts.get("missed") == counts.get("pending") == 0:
            result = "applied"
    return dict(id=req["id"], action=req["action"], slot=req["slot"], epoch=str(req["epoch"]),
                version=req.get("version", ""), result=result, phase=op["phase"],
                reconciliation=reconciliation["status"], counts=counts,
                cuts={k: str(v) for k, v in op.get("cuts", {}).items()})


def handle(pair, route, body=None):
    settings = pair_settings(pair.cfg)
    symbols, history = settings["symbols"], settings["history"]
    if body is None:
        if route == "/console/status":
            view = status(pair.status(), settings["versions"])
            for symbol, slots in view["nodes"].items():
                for slot, fields in slots.items():
                    directory = Path(settings["snapshots"][slot]) / symbol
                    seq = max((int(p.stem) for p in directory.glob("*.sbe") if p.stem.isdecimal()), default=None)
                    if seq is not None:
                        fields["snapshot"] = str(seq)
            return view
        match = re.fullmatch(r"/console/operations/([a-f0-9]{64})", route)
        require(match, "unknown operation")
        ident = match[1]
        op = load(pair.root / f"op-{ident}.json")
        if not op:
            return None
        require(op["request"]["id"] == ident, "wrong operation")
    else:
        require(route in ("/console/role", "/console/upgrade"), "invalid action")
        ident = body["id"]
        require(re.fullmatch(r"[a-f0-9]{64}", ident), "invalid operation")
        try:
            nodes = pair.status()
            active, epoch = inspect_pair(nodes, symbols, history)
            require(body["epoch"] == str(epoch) and body["slot"] == other(active), "stale target")
            req = dict(id=ident, epoch=epoch, action=route.split("/")[-1], slot=other(active))
            if req["action"] == "upgrade":
                require(body["version"] in settings["versions"], "unknown version")
                req["version"] = body["version"]
            else:
                req["role"] = "master"
            check_paths(settings, nodes, req.get("version"))
        except (ValueError, OSError, KeyError, TypeError):
            return dict(id=ident, action=route.split("/")[-1], slot=body.get("slot"), epoch=body.get("epoch"),
                        version=body.get("version", ""), result="failed", phase="preflight_rejected")
        op = pair.do(req)
    return outcome(op, pair.status(), symbols, history, report(pair.root, ident))
