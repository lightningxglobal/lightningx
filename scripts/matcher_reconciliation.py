"""Slow-path audit of the old primary's unsequenced prefetch at a handoff."""
import contextlib
import json
import logging
import re
import sqlite3
import threading
import time
from pathlib import Path

_SCHEMA = """
CREATE TABLE IF NOT EXISTS audit_symbol (
    operation TEXT, symbol TEXT, status TEXT NOT NULL, detail TEXT NOT NULL,
    PRIMARY KEY (operation, symbol)
);
CREATE TABLE IF NOT EXISTS audit_request (
    operation TEXT, symbol TEXT, publication INTEGER, session INTEGER, end INTEGER,
    kind TEXT NOT NULL, participant_id TEXT NOT NULL, order_id TEXT NOT NULL,
    status TEXT NOT NULL, matcher_seq TEXT, raw_sbe TEXT,
    PRIMARY KEY (operation, symbol, publication, session, end)
);
CREATE INDEX IF NOT EXISTS audit_order ON audit_request(operation, order_id);
"""
_guard = threading.Condition()
_jobs = {}
_thread = None


def _key(row):
    values = tuple(row[field] for field in ("publication", "session", "end"))
    if any(type(v) is not int for v in values) or not (
        0 <= values[0] < 2**63 and -2**31 <= values[1] < 2**31 and 0 < values[2] < 2**63
    ):
        raise ValueError("invalid OMS source position")
    return values


def _u64(value):
    if type(value) is not int or not 0 <= value < 2**64:
        raise ValueError("invalid unsigned identifier")
    return str(value)


def _manifest(directory, side, identity):
    try:
        data = json.loads((directory / (side + ".json")).read_bytes())
    except FileNotFoundError:
        return None
    if not isinstance(data, dict) or any(data.get(k) != v or type(data.get(k)) is not type(v)
                                         for k, v in identity.items()):
        raise ValueError(f"{side} manifest does not match the handoff")
    return data


def _classify(directory, identity):
    old = _manifest(directory, "old", identity)
    if old is None:
        return [], "pending", "awaiting old primary prefetch manifest"
    candidates = old["candidates"]
    if not isinstance(candidates, list):
        raise ValueError("invalid prefetch manifest")
    original = {_key(r): r for r in candidates}
    if len(original) != len(candidates):
        raise ValueError("duplicate prefetch source position")
    new = _manifest(directory, "new", identity)
    receipts, frontiers = {}, {}
    if new is not None:
        if not isinstance(new["receipts"], list) or not isinstance(new["frontiers"], list):
            raise ValueError("invalid admission evidence collections")
        if type(new["complete"]) is not bool:
            raise ValueError("invalid receipt completeness")
        for receipt in new["receipts"]:
            key = _key(receipt)
            seq = int(_u64(receipt["seq"]))
            if seq <= identity["cut"] or key in receipts:
                raise ValueError("invalid admission receipt")
            receipts[key] = seq
        if len(set(receipts.values())) != len(receipts):
            raise ValueError("same matcher sequence reported for multiple requests")
        if new["complete"]:
            for frontier in new["frontiers"]:
                pub, session, end = _key(frontier)
                if (pub, session) in frontiers:
                    raise ValueError("duplicate receipt frontier")
                frontiers[pub, session] = end
    rows = []
    for key, row in original.items():
        if row["kind"] not in ("new", "cancel"):
            raise ValueError("invalid command type")
        seq = receipts.get(key)
        status = "pending"
        if seq is not None:
            status = "admitted"
        elif frontiers.get(key[:2], -1) > key[2]:
            status = "missed"
        raw = row.get("raw_sbe")
        if raw is not None:
            size = 144 if row["kind"] == "new" else 64
            if not isinstance(raw, str) or len(raw) != size or not re.fullmatch("[0-9a-f]+", raw):
                raise ValueError("invalid raw SBE payload")
        rows.append((*key, row["kind"], _u64(row["participant_id"]), _u64(row["order_id"]),
                     status, str(seq) if seq is not None else None, raw))
    pending = any(r[-3] == "pending" for r in rows)
    return rows, "pending" if pending else "complete", "" if rows else "empty recorded prefetch set"


def refresh(root, state, cfg):
    """Read atomic manifests and publish all results for one cut in one transaction."""
    root = Path(root)
    op = state["request"]["id"]
    if not re.fullmatch(r"[A-Za-z0-9_-]{1,64}", op):
        raise ValueError("invalid operation id")
    computed = {}
    for symbol in state["symbols"]:
        if not re.fullmatch(r"[A-Z0-9_]{1,16}", symbol):
            raise ValueError("invalid symbol")
        identity = dict(operation=op, symbol=symbol, history=state["histories"][symbol], cut=state["cuts"][symbol],
                        epoch=state["request"]["epoch"] + 1)
        try:
            computed[symbol] = _classify(root / "handoff-audit" / op / symbol, identity)
        except (KeyError, TypeError, ValueError) as exc:
            computed[symbol] = [], "invalid_evidence", str(exc)
    with contextlib.closing(sqlite3.connect(root / "handoff-audit.sqlite3")) as db:
        db.execute("PRAGMA journal_mode=WAL")
        db.executescript(_SCHEMA)
        with db:
            if "raw_sbe" not in {r[1] for r in db.execute("PRAGMA table_info(audit_request)")}:
                db.execute("ALTER TABLE audit_request ADD COLUMN raw_sbe TEXT")
            for symbol, (rows, status, detail) in computed.items():
                db.execute("INSERT OR REPLACE INTO audit_symbol VALUES (?, ?, ?, ?)", (op, symbol, status, detail))
                db.execute("DELETE FROM audit_request WHERE operation=? AND symbol=?", (op, symbol))
                db.executemany("INSERT INTO audit_request VALUES (?,?,?,?,?,?,?,?,?,?,?)",
                               ((op, symbol, *r) for r in rows))
    return all(result[1] != "pending" for result in computed.values())


def report(root, operation_id, *, order_id=None):
    """A missing report or incomplete receipt coverage always remains pending."""
    counts = dict(pending=0, admitted=0, missed=0)
    result = dict(operation=operation_id, status="pending", counts=counts, symbols=[], requests=[], missed_requests=[])
    path = Path(root) / "handoff-audit.sqlite3"
    if not path.is_file():
        return result
    with contextlib.closing(sqlite3.connect(path.resolve().as_uri() + "?mode=ro", uri=True)) as db:
        db.row_factory = sqlite3.Row
        db.execute("BEGIN")
        if not db.execute("SELECT 1 FROM sqlite_master WHERE name='audit_request'").fetchone():
            return result
        result["symbols"] = [dict(r) for r in db.execute(
            "SELECT symbol,status,detail FROM audit_symbol WHERE operation=? ORDER BY symbol", (operation_id,))]
        for status, count in db.execute(
            "SELECT status,count(*) FROM audit_request WHERE operation=? GROUP BY status", (operation_id,)
        ):
            counts[status] = count
        result["missed_requests"] = [dict(r) for r in db.execute(
            "SELECT symbol,publication,session,end,kind,participant_id,order_id FROM audit_request "
            "WHERE operation=? AND status='missed' ORDER BY symbol,publication,session,end LIMIT 100",
            (operation_id,))]
        # Summary stays bounded; an order lookup returns each occurrence, including repeat cancels.
        if order_id is not None:
            cols = {r[1] for r in db.execute("PRAGMA table_info(audit_request)")}
            raw = "raw_sbe" if "raw_sbe" in cols else "NULL AS raw_sbe"
            result["requests"] = [dict(r) for r in db.execute(
                f"SELECT symbol,publication,session,end,kind,participant_id,order_id,status,matcher_seq,{raw} "
                "FROM audit_request WHERE operation=? AND order_id=? ORDER BY symbol,publication,session,end",
                (operation_id, str(order_id)))]
    states = {s["status"] for s in result["symbols"]}
    if "invalid_evidence" in states:
        result["status"] = "invalid_evidence"
    elif states == {"complete"}:
        result["status"] = "complete"
    return result


def _run():
    global _thread
    while True:
        with _guard:
            if not _jobs:
                _thread = None
                return
            key = min(_jobs, key=lambda k: _jobs[k][0])
            due, delay, root, state, cfg = _jobs[key]
            if due > time.monotonic():
                _guard.wait(due - time.monotonic())
                continue
        try:
            finished = refresh(root, state, cfg)
        except (OSError, sqlite3.Error, ValueError, KeyError):
            logging.exception("handoff audit worker failed for %s", key)
            finished = False
        with _guard:
            if finished:
                _jobs.pop(key, None)
            else:
                _jobs[key] = (time.monotonic() + delay, min(delay * 2, 60), root, state, cfg)


def schedule(root, state, cfg):
    """Enqueue a promoted operation; the HTTP/role path does no audit I/O."""
    global _thread
    key = (str(root), state["request"]["id"])
    with _guard:
        if key not in _jobs:
            _jobs[key] = (time.monotonic(), 0.25, root, state, cfg)
        if _thread is None:
            _thread = threading.Thread(target=_run, name="matcher-handoff-audit", daemon=True)
            _thread.start()
        _guard.notify()
