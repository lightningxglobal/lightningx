#!/usr/bin/env python3
"""Local management service for a two-process matcher pair."""
import argparse
import contextlib
import errno
import fcntl
import functools
import json
import os
from pathlib import Path
import re
import select
import signal
import socket
import struct
import subprocess
import threading
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


def require(ok, message):
    if not ok:
        raise ValueError(message)


def store(path, value):
    tmp = path.with_suffix(".tmp")
    with tmp.open("w") as out:
        json.dump(value, out, sort_keys=True)
        out.flush()
        os.fsync(out.fileno())
    os.replace(tmp, path)
    fd = os.open(path.parent, os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def load(path, default=None):
    return json.loads(path.read_text()) if path.exists() else default


def pair_settings(cfg):
    # Expose only deployment paths used by the operator, never the process environment.
    env = cfg["environment"]
    for slot in ("a", "b"):
        worker = cfg["workers"][slot]
        for key in ("MATCHER_WAL_DIR", "MATCHER_WAL_HISTORY"):
            require(worker.get(key, env[key]) == env[key], f"槽 {slot} 的 {key} 与共用配置冲突")
    return dict(control_dir=cfg["control_dir"], symbols=cfg["symbols"], versions=cfg["versions"],
                wal_dir=env["MATCHER_WAL_DIR"], history=int(env["MATCHER_WAL_HISTORY"]),
                snapshots={slot: cfg["workers"][slot]["MATCHER_DR_DIR"] for slot in ("a", "b")})


def release_identity(path):
    stat = path.stat()
    return [stat.st_dev, stat.st_ino, stat.st_size, stat.st_mtime_ns]


def other(slot):
    require(slot in ("a", "b"), "unknown worker")
    return "b" if slot == "a" else "a"


def newest_wal(wal_dir, stream):
    """The WAL segment the writer holds locked: the highest `<stream>.wal.<first>`, else `<stream>.wal`."""
    rolled = [p for p in wal_dir.glob(f"{stream}.wal.*") if p.suffix[1:].isdigit()]
    return max(rolled, key=lambda p: int(p.suffix[1:])) if rolled else wal_dir / f"{stream}.wal"


class Pair:
    def __init__(self, config):
        self.cfg = config
        self.root = Path(config["control_dir"]).resolve()
        self.root.mkdir(mode=0o700, parents=True, exist_ok=True)
        require(self.root.stat().st_mode & 0o077 == 0, "control directory must be private")
        self.symbols = config["symbols"]
        require(self.symbols and len(set(self.symbols)) == len(self.symbols)
                and all(re.fullmatch(r"[A-Z0-9_]{1,16}", s) for s in self.symbols), "invalid symbol list")
        self.mutex = threading.Lock()
        self.active_wait = None
        self.guard = (self.root / "admin.lock").open("a")
        fcntl.flock(self.guard, fcntl.LOCK_EX | fcntl.LOCK_NB)

    def call(self, slot, symbol, /, cmd="status", *, expected_pid=None, **params):
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
            client.settimeout(30)
            client.connect(str(self.root / f"{slot}.{symbol}.sock"))
            peer = struct.unpack("3i", client.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))[0]
            require(expected_pid is None or peer == expected_pid, "worker PID changed before command")
            client.sendall(json.dumps(dict(cmd=cmd, **params)).encode() + b"\n")
            try:
                with client.makefile("rb") as inp:
                    answer = json.loads(inp.readline(1024 * 1024))
            except TimeoutError:
                raise TimeoutError(f"worker {slot} did not answer {cmd} for {symbol}") from None
        if "error" in answer:
            raise ValueError(answer["error"])
        result = answer["ok"]
        if "pid" in result:
            require(result["pid"] == peer, "control reply did not come from the expected worker")
        return result

    def node_status(self, slot, symbol):
        try:
            return self.call(slot, symbol)
        except OSError:
            return {"unreachable": True}

    def status(self):
        return {s: {n: self.node_status(n, s) for n in ("a", "b")} for s in self.symbols}

    def until(self, test, detail):
        end = time.monotonic() + self.cfg.get("operation_timeout_seconds", 60)
        while True:
            if self.active_wait and self.active_wait[1].is_set():
                raise ValueError("handoff wait cancelled")
            if test():
                return
            if time.monotonic() >= end:
                raise TimeoutError(detail)
            time.sleep(0.002)

    def do(self, req):
        with self.mutex:
            op = req.get("id", "")
            require(isinstance(op, str) and re.fullmatch(r"[A-Za-z0-9_-]{1,64}", op), "invalid operation id")
            path = self.root / f"op-{op}.json"
            state = load(path)
            if state:
                require(state["symbols"] == self.symbols, "symbol configuration changed during operation")
                require(req == state["request"], "operation id already used with different parameters")
                if state["phase"] in ("done", "cancelled"):
                    return state
                if state["phase"] == "failed_stop":
                    raise ValueError(state["stop_error"])
                require(all(w.get("phase") not in ("start", "ready") or w.get("stop_verified") is True
                            for w in state.get("workers", {}).values()),
                        "pending legacy upgrade has no verified stop; finish with its original controller")
            else:
                for f in self.root.glob("op-*.json"):
                    require(load(f)["phase"] in ("done", "cancelled", "failed_stop"), f"resume pending {f.stem}")
                authority = load(self.root / "authority.json", {"owner": None, "epoch": 0})
                require(req.get("epoch") == authority["epoch"], "stale expected epoch")
                action = req.get("action")
                slot = req.get("slot")
                other(slot)
                old = authority["owner"]
                if action == "bootstrap":
                    require(old is None, "pair already initialized")
                elif action == "role":
                    require(req.get("role") in ("master", "slave"), "invalid role")
                    slot = slot if req["role"] == "master" else other(slot)
                    require(old == other(slot), "role already changed")
                elif action == "upgrade":
                    require(old == other(slot) and req.get("version") in self.cfg["versions"], "invalid standby or version")
                else:
                    raise ValueError("unknown operation")
                for node in ("a", "b"):
                    info = self.call(node, self.symbols[0])
                    require(sorted(info["symbols"]) == sorted(self.symbols), "worker serves a different symbol set")
                    if action == "upgrade" and info.get("stop_receipt_version") != 1:
                        fd = os.pidfd_open(info["pid"])
                        try:
                            require_legacy_status(fd)
                        finally:
                            os.close(fd)
                state = dict(request=req, symbols=self.symbols, phase="prepare", old=old, target=slot, cuts={}, depth={})
                store(path, state)
            require(state["phase"] != "cancelling", "resume cancellation")
            self.active_wait = (op, threading.Event())
            try:
                return self.run(path, state)
            finally:
                self.active_wait = None

    def takeover(self, req):
        """Crash takeover on one host: the old primary is gone, the standby becomes primary.

        Every step is repeatable, so a failed call is retried with the same request.
        Orders the old primary had not yet passed to the standby are lost; users resend.
        """
        with self.mutex:
            ident, epoch, target = req.get("id", ""), req.get("epoch"), req.get("slot")
            require(isinstance(ident, str) and re.fullmatch(r"[A-Za-z0-9_-]{1,64}", ident), "invalid operation id")
            require(req.get("old_isolated") is True, "confirm the old primary is stopped or isolated (old_isolated=true)")
            path = self.root / f"op-{ident}.json"
            prior = load(path)
            if prior:
                require(prior["request"] == req, "operation id already used with different parameters")
                if prior["phase"] == "done":
                    return prior
            else:
                for f in self.root.glob("op-*.json"):
                    require(load(f)["phase"] in ("done", "cancelled", "failed_stop"), f"resume pending {f.stem}")
            authority = load(self.root / "authority.json", {"owner": None, "epoch": 0})
            grant_epoch = epoch + 1
            old = other(target)
            resumed = authority["owner"] == target and authority["epoch"] == grant_epoch
            require(resumed or (authority["owner"] == old and authority["epoch"] == epoch), "stale expected epoch or owner")
            state = prior or dict(request=req, symbols=self.symbols, phase="takeover", old=old, target=target, cuts={}, depth={})
            store(path, state)
            for s in self.symbols:
                try:
                    self.call(old, s)
                except (OSError, ConnectionError):
                    pass
                else:
                    raise ValueError(f"old primary still answers for {s}; stop it first")
                with (self.root / f"{s}.writer.lock").open("a+b") as writer:
                    fcntl.flock(writer, fcntl.LOCK_EX | fcntl.LOCK_NB)
            pids = {}
            for s in self.symbols:
                node = self.call(target, s)
                if self.cfg.get("environment", {}).get("CATALOG_CONFIG"):
                    require(node.get("approved"), "takeover needs catalog-aware worker")
                require(node.get("approved") == authority.get("approved"), "takeover catalog differs from current grant")
                require(sorted(node["symbols"]) == sorted(self.symbols), "worker symbol set changed")
                pids[s] = node["pid"]
                if resumed:
                    require(node["primary"] and node["epoch"] == grant_epoch, "takeover grant not held")
                    continue
                require(not node["primary"] and not node["accepting"], "target is already active")
                self.until(lambda: self.call(target, s, "prepare", expected_pid=pids[s], id=ident, epoch=epoch)["ready"],
                           f"waiting for target subscription on {s}")
                # Late frames already in the shared buffer may still arrive; take the cut once it is stable.
                last = None
                for _ in range(20):
                    node = self.call(target, s, "backfill", expected_pid=pids[s])
                    if node["seq"] == last:
                        break
                    last = node["seq"]
                    time.sleep(0.05)
                else:
                    raise ValueError(f"standby position on {s} keeps moving")
                state["cuts"][s] = node["seq"]
                state["depth"][s] = node["depth"]
            if not resumed:
                store(self.root / "authority.json", {"owner": target, "epoch": grant_epoch, "cuts": state["cuts"], "approved": authority.get("approved")})
            for s in self.symbols:
                cut = state["cuts"][s]
                node = self.call(target, s, "promote", expected_pid=pids[s], id=ident, epoch=grant_epoch,
                                 cut=cut, depth=state["depth"][s], takeover=True)
                require(node["primary"] and node["epoch"] == grant_epoch, "target grant unconfirmed")
                node = self.call(target, s, "release", expected_pid=pids[s], id=ident, epoch=grant_epoch, cut=cut)
                require(node["accepting"] and node["primary"], "input not open")
            state["phase"] = "done"
            store(path, state)
            return state

    def cancel(self, op):
        require(isinstance(op, str) and re.fullmatch(r"[A-Za-z0-9_-]{1,64}", op), "invalid operation id")
        path = self.root / f"op-{op}.json"
        waiting = self.active_wait
        if waiting and waiting[0] == op and load(path, {}).get("phase") in ("hold", "drain"):
            waiting[1].set()
        with self.mutex:
            st = load(path)
            require(st and st["symbols"] == self.symbols and st["old"], "unknown or uninitialized operation")
            if st["phase"] == "cancelled":
                return st
            require(st["phase"] in ("prepare", "hold", "drain", "cancelling"), "ownership release already started")
            return self.rollback(path, st)

    def rollback(self, path, st):
        old, target = st["old"], st["target"]
        epoch, ident = st["request"]["epoch"], st["request"]["id"]
        for s in self.symbols:
            node = self.call(old, s)
            require(node["primary"] and node["epoch"] == epoch and
                    sorted(node["symbols"]) == sorted(self.symbols), "old writer unavailable")
            require(node["pid"] == st.get("old_pids", {}).get(s, node["pid"]), "old writer restarted")
        st["phase"] = "cancelling"
        store(path, st)
        # Only the old writer owns this epoch. Restore service even if the shadow is unreachable.
        for s, pid in st.get("old_pids", {}).items():
            self.call(old, s, "resume", expected_pid=pid, id=ident, epoch=epoch)
        for s, pid in st.get("target_pids", {}).items():
            node = self.call(target, s)
            require(not node["primary"] and not node["accepting"], "standby unexpectedly active during cancellation")
            if node["pid"] == pid:
                self.call(target, s, "cancel", expected_pid=pid, id=ident, epoch=epoch)
        st["phase"] = "cancelled"
        store(path, st)
        return st

    def run(self, path, st):
        req = st["request"]
        epoch, ident, old, target = req["epoch"], req["id"], st["old"], st["target"]

        def phase(name):
            st["phase"] = name
            store(path, st)

        def target_call(s, cmd="status", **params):
            return self.call(target, s, cmd, expected_pid=st["target_pids"][s], **params)

        if st["phase"] == "prepare":
            if req["action"] == "upgrade":
                self.replace(path, st, target)
            for s in self.symbols:
                nodes = {slot: self.call(slot, s) for slot in ("a", "b")}
                a, b = nodes["a"], nodes["b"]
                require(sorted(a["symbols"]) == sorted(b["symbols"]) == sorted(self.symbols), "worker symbol set changed")
                require(a.get("approved") == b.get("approved"), "different approved catalogs or matcher protocols")
                if self.cfg.get("environment", {}).get("CATALOG_CONFIG"):
                    require(a.get("approved"), "catalog-aware workers required")
                require(st.setdefault("approved", a.get("approved")) == a.get("approved"),
                        "different catalogs across symbols")
                if old:
                    require(load(self.root / "authority.json").get("approved") == st["approved"],
                            "worker catalog differs from current grant")
                require(a["orders_stream"] == b["orders_stream"], "different input streams")
                require(a["publications"] == b["publications"] and a["history"] == b["history"],
                        "different output publications or input history")
                require(not nodes[target]["primary"] and not nodes[target]["accepting"], "target is already active")
                if old:
                    source = nodes[old]
                    require(source["primary"] and source["accepting"] and source["epoch"] == epoch, "old primary unavailable")
                    st.setdefault("old_pids", {})[s] = source["pid"]
                    st.setdefault("streams", {})[s] = source["orders_stream"]
                else:
                    require(all(not n["primary"] and n["seq"] == 0 for n in nodes.values()), "bootstrap requires empty pair")
                st.setdefault("histories", {})[s] = a["history"]
                st.setdefault("target_pids", {})[s] = nodes[target]["pid"]
            phase("hold")
        try:
            if st["phase"] == "hold":
                for s in self.symbols:
                    if s in st["cuts"]:
                        continue
                    def prepared():
                        params = {}
                        if old:
                            source = self.call(old, s, expected_pid=st["old_pids"][s])
                            params["images"] = source["images"]
                        return target_call(s, "prepare", id=ident, epoch=epoch, **params)["ready"]
                    self.until(prepared,
                               f"waiting for target subscription on {s}")
                    if old:
                        held = self.call(old, s, "hold", expected_pid=st["old_pids"][s], id=ident, epoch=epoch)
                        require(held["primary"] and not held["accepting"] and held["epoch"] == epoch, "old writer is not held")
                        st.setdefault("boundaries", {})[s] = held["boundaries"]
                        st["cuts"][s] = held.get("cut", held["seq"])
                    else:
                        st["cuts"][s] = 0
                    store(path, st)
                phase("drain")
            if st["phase"] == "drain":
                for s, cut in st["cuts"].items():
                    if old:
                        def ready():
                            a, b = self.call(old, s, expected_pid=st["old_pids"][s]), target_call(s)
                            require(a["primary"] and not a["accepting"] and a["epoch"] == epoch and a["seq"] <= cut
                                    and not b["primary"] and b["seq"] <= cut, "handoff position or ownership changed")
                            if a["seq"] != cut or not a["drained"] or a["durable"] != cut or b["seq"] != cut:
                                return False
                            require(a["outputs"] == b["outputs"] and a["publications"] == b["publications"],
                                    "business sequence or shared publication mismatch")
                            covered = target_call(s, "cover", id=ident, epoch=epoch, cut=cut, boundaries=st["boundaries"][s])
                            st["depth"][s] = a["depth"]
                            return covered["covered"]
                        self.until(ready, f"waiting for outputs, durable WAL or input coverage on {s}")
                    else:
                        st["depth"][s] = 0
                phase("demote")
        except (ValueError, TimeoutError):
            if old and st["phase"] in ("hold", "drain"):
                self.rollback(path, st)
            raise
        if st["phase"] == "demote":
            for s, cut in st["cuts"].items():
                if old:
                    try:
                        ack = self.call(old, s, "demote", expected_pid=st["old_pids"][s], id=ident, epoch=epoch, cut=cut)
                        require(not ack["primary"] and not ack["accepting"] and ack["depth"] == st["depth"][s],
                                "old writer release unconfirmed")
                    except ValueError as error:
                        if str(error) == "input coverage changed before demotion":
                            resumable = True
                            for symbol, held_cut in st["cuts"].items():
                                held = self.call(old, symbol, expected_pid=st["old_pids"][symbol])
                                resumable &= (held.get("resumable") is True and held["primary"] and not held["accepting"]
                                              and held["id"] == ident and held["epoch"] == epoch and held["seq"] == held_cut)
                            if resumable:
                                self.rollback(path, st)
                        raise
                    except (ConnectionError, FileNotFoundError):
                        self.check_demotion_receipt(st, s)
            phase("grant")
        if st["phase"] == "grant":
            for s in self.symbols:
                standby = target_call(s)
                require(standby.get("approved") == st.get("approved"), "target catalog changed")
                require(standby["pid"] == st["target_pids"][s] and not standby["primary"]
                        and standby["seq"] == st["cuts"][s], "target changed after handoff preparation")
            authority = load(self.root / "authority.json", {"owner": None, "epoch": 0})
            grant = {"owner": target, "epoch": epoch + 1, "cuts": st["cuts"], "approved": st.get("approved")}
            require(authority == grant or (authority["owner"] == old and authority["epoch"] == epoch),
                    "durable grant changed")
            store(self.root / "authority.json", grant)
            phase("promote")
        if st["phase"] == "promote":
            for s, cut in st["cuts"].items():
                node = target_call(s, "promote", id=ident, epoch=epoch + 1, cut=cut, depth=st["depth"][s])
                require(node["primary"] and not node["accepting"] and node["epoch"] == epoch + 1, "target grant unconfirmed")
                st.setdefault("new_pids", {})[s] = node["pid"]
            phase("release")
        if st["phase"] == "release":
            for s, cut in st["cuts"].items():
                node = self.check_primary(st, s)
                if not node["accepting"]:
                    node = target_call(s, "release", id=ident, epoch=epoch + 1, cut=cut)
                    require(node["accepting"] and node["primary"] and node["epoch"] == epoch + 1, "input not open")
            phase("replace_old" if req["action"] == "upgrade" else "done")
            if old:
                self.schedule_report(st)
        if st["phase"] == "replace_old":
            for s in self.symbols:
                require(self.check_primary(st, s)["accepting"], "new primary input closed")
            self.replace(path, st, old)
            phase("done")
        return st

    def check_demotion_receipt(self, st, symbol):
        old, req = st["old"], st["request"]
        proof = load(self.root / f"{old}.{symbol}.demoted.json", {})
        expected = dict(id=req["id"], epoch=req["epoch"], cut=st["cuts"][symbol], pid=st["old_pids"][symbol],
                        history=st["histories"][symbol], depth=st["depth"][symbol])
        require(all(proof.get(k) == v for k, v in expected.items()), "old writer release receipt missing or stale")
        wal_dir = Path(self.cfg["environment"]["MATCHER_WAL_DIR"])
        with (self.root / f"{symbol}.writer.lock").open("rb") as writer, newest_wal(wal_dir, st["streams"][symbol]).open("rb") as wal:
            for handle in (writer, wal):
                fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)

    def schedule_report(self, state):
        from matcher_reconciliation import schedule
        schedule(self.root, state, self.cfg)

    def check_primary(self, st, symbol):
        node = self.call(st["target"], symbol)
        require(node["pid"] == st["new_pids"][symbol] and node["primary"]
                and node["epoch"] == st["request"]["epoch"] + 1, "new primary grant no longer held")
        return node

    def replacement_environment(self, slot, version):
        configured = self.cfg["environment"] | self.cfg["workers"][slot]
        env = os.environ | configured
        local = ",".join(self.symbols)
        if "MATCHER_SYMBOLS" in configured:
            directory = {s.strip() for s in configured.get("SYMBOLS", "").split(",")}
            require(set(self.symbols) <= directory, "cluster SYMBOLS directory is missing hosted symbols")
            env["MATCHER_SYMBOLS"] = local
        else:
            env.pop("MATCHER_SYMBOLS", None)
            env["SYMBOLS"] = local
        env.pop("MATCHER_INIT_HISTORY", None)
        env.update(MATCHER_ROLE=slot, MATCHER_CONTROL_DIR=str(self.root), MATCHER_VERSION=version)
        return env

    def replace(self, path, st, slot):
        version = st["request"]["version"]
        env = self.replacement_environment(slot, version)
        exe = Path(self.cfg["versions"][version]).resolve(strict=True)
        require(exe.is_file() and os.access(exe, os.X_OK), "staged binary is not executable")
        release = release_identity(exe)
        require(st.setdefault("release_file", release) == release, "staged release file changed")
        progress = st.setdefault("workers", {}).setdefault(slot, {})
        if not progress:
            nodes = [self.call(slot, s) for s in self.symbols]
            pid = nodes[0]["pid"]
            with contextlib.ExitStack() as stack:
                fd = os.pidfd_open(pid)
                stack.callback(os.close, fd)
                birth = process_birth(pid)
                require(birth and all(not n["primary"] and n["pid"] == pid and
                        sorted(n["symbols"]) == sorted(self.symbols) for n in nodes), "stop requires one silent standby")
                for s in self.symbols:
                    snap = self.call(slot, s, "snapshot")
                    require(snap["pid"] == pid and not snap["primary"], "standby changed during snapshot")
                require(process_birth(pid) == birth, "standby exited during snapshot")
                signal.pidfd_send_signal(fd, 0)
                progress.update(phase="stop", pid=pid, birth=birth)
                if all(n.get("stop_receipt_version") == 1 for n in nodes):
                    progress["stop_request"] = dict(token=uuid.uuid4().hex, slot=slot, pid=pid,
                                                    birth=birth, symbols=sorted(self.symbols))
            store(path, st)
        if progress["phase"] == "stop":
            pid = progress["pid"]
            receipt = progress.get("stop_request")
            birth = progress["birth"]
            if process_birth(pid, include_zombie=True) == birth:
                with contextlib.ExitStack() as stack:
                    fd = os.pidfd_open(pid)
                    stack.callback(os.close, fd)
                    require(process_birth(pid, include_zombie=True) == birth, "standby process identity changed")
                    if process_birth(pid) == birth:
                        if receipt:
                            store(self.root / f"{slot}.stop-request.json", receipt)
                        else:
                            require_legacy_status(fd)
                        signal.pidfd_send_signal(fd, signal.SIGINT)
                    poller = select.poll()
                    poller.register(fd, select.POLLIN)
                    require(poller.poll(30000), "standby still shutting down")
                    code = exit_code(fd, pid, birth)
                    if code is None and not receipt and process_birth(pid, include_zombie=True) == birth:
                        raise TimeoutError("old worker is an unreadable zombie; retry this stop while its supervisor reaps it")
                    if code is not None:
                        progress["exit_code"] = code
                        store(path, st)
            code = progress.get("exit_code")
            reason = None
            if code not in (0, None):
                reason = f"standby {slot} pid {pid} exit code {code}"
            elif receipt:
                try:
                    acknowledged = load(self.root / f"{slot}.stopped.json")
                except (UnicodeDecodeError, json.JSONDecodeError):
                    acknowledged = None
                if acknowledged != receipt:
                    reason = f"standby {slot} pid {pid} clean shutdown receipt missing or stale"
            elif code != 0:
                reason = f"legacy standby {slot} pid {pid} exit status unavailable"
            if reason:
                st.update(phase="failed_stop", failed_slot=slot, stop_error=reason)
                store(path, st)
                raise ValueError(reason)
            progress["stop_verified"] = True
            progress["phase"] = "start"
            store(path, st)
        if progress["phase"] == "start":
            # A controller restart may find the intended version already running.
            try:
                node = self.call(slot, self.symbols[0])
            except (ConnectionError, FileNotFoundError):
                node = None
            if node is None:
                with (self.root / f"{slot}.log").open("ab") as log:
                    child = subprocess.Popen([str(exe)], env=env, stdin=subprocess.DEVNULL, stdout=log,
                                             stderr=subprocess.STDOUT, start_new_session=True)
                def ready():
                    require(child.poll() is None, "replacement worker exited")
                    try:
                        return self.call(slot, self.symbols[0])["version"] == version
                    except (ConnectionError, FileNotFoundError):
                        return False
                self.until(ready, "replacement worker startup")
            else:
                require(node["version"] == version and not node["primary"], "unexpected running worker")
            for s in self.symbols:
                replacement = self.call(slot, s)
                require(replacement["version"] == version and not replacement["primary"]
                        and release_identity(Path(f"/proc/{replacement['pid']}/exe")) == st["release_file"],
                        "replacement process is not running the staged executable")
                source = self.call(other(slot), s)
                require(source["orders_stream"] == replacement["orders_stream"], "different input streams")
                horizon = source["seq"]
                self.until(lambda: self.call(slot, s)["seq"] >= horizon, f"replacement catching up {s}")
            progress["phase"] = "ready"
            store(path, st)


def pidfd_exit_code(fd):
    # Linux UAPI linux/pidfd.h: PIDFD_GET_INFO with the original 64-byte
    # struct. The returned mask indicates whether exit_code is available.
    info = bytearray(64)
    struct.pack_into("=Q", info, 0, 1 << 3)  # PIDFD_INFO_EXIT
    try:
        fcntl.ioctl(fd, 0xc040ff0b, info, True)
    except OSError as error:
        if error.errno not in (errno.ENOTTY, errno.EINVAL, errno.ENOSYS, errno.ESRCH):
            raise
        return None
    if struct.unpack_from("=Q", info)[0] & (1 << 3):
        return os.waitstatus_to_exitcode(struct.unpack_from("=i", info, 60)[0])
    return None


@functools.cache
def pidfd_exit_status_supported():
    # Probe a completed process once. Older kernels may recognize GET_INFO
    # without supporting EXIT; a live pidfd cannot distinguish the two.
    with subprocess.Popen(["/bin/true"]) as child:
        fd = os.pidfd_open(child.pid)
        try:
            child.wait()
            return pidfd_exit_code(fd) == 0
        finally:
            os.close(fd)


def child_exit_status(fd):
    return os.waitid(os.P_PIDFD, fd, os.WEXITED | os.WNOWAIT | os.WNOHANG)


def require_legacy_status(fd):
    if pidfd_exit_status_supported():
        return
    try:
        child_exit_status(fd)
    except (ChildProcessError, AttributeError):
        raise ValueError("cannot verify old worker exit on this kernel; keep it running") from None


def zombie_exit_code(pid, birth):
    # proc_pid_stat(5): a ptrace restriction masks exit_code as zero.
    # namespaces(7): reading the namespace symlink uses the same
    # PTRACE_MODE_READ_FSCREDS check. A zombie's credentials are final.
    try:
        directory = os.open(f"/proc/{pid}", os.O_DIRECTORY)
        try:
            with os.fdopen(os.open("stat", os.O_RDONLY, dir_fd=directory)) as stat:
                fields = stat.read().rsplit(")", 1)[1].split()
            if fields[0] != "Z" or fields[19] != birth:
                return None
            os.readlink("ns/pid", dir_fd=directory)
            return os.waitstatus_to_exitcode(int(fields[49]))
        finally:
            os.close(directory)
    except (PermissionError, FileNotFoundError, ProcessLookupError):
        return None


def exit_code(fd, pid, birth):
    code = pidfd_exit_code(fd)
    if code is not None:
        return code
    try:
        info = child_exit_status(fd)
    except (ChildProcessError, AttributeError):
        info = None
    if info:
        return info.si_status if info.si_code == os.CLD_EXITED else -info.si_status
    code = zombie_exit_code(pid, birth)
    if code is not None:
        return code
    # On Linux POLLIN also fires for zombies. GET_INFO publishes EXIT after
    # the external parent reaps the process, signalled separately by POLLHUP.
    if pidfd_exit_status_supported():
        poller = select.poll()
        poller.register(fd, select.POLLHUP)
        if poller.poll(30000):
            return pidfd_exit_code(fd)
    return None


def process_birth(pid, include_zombie=False):
    try:
        # Field 22 follows the parenthesized process name and 19 preceding fields.
        fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
        return None if fields[0] == "Z" and not include_zombie else fields[19]
    except FileNotFoundError:
        return None


def serve(pair, port):
    import hmac
    import matcher_console
    from matcher_reconciliation import report
    token = os.environ.pop("MATCHER_CONSOLE_TOKEN", None)
    require(token is None or (len(token) >= 32 and token.isascii() and not any(c.isspace() for c in token)),
            "invalid console credential")
    for path in pair.root.glob("op-*.json"):
        state = load(path)
        if state["old"] and (state["phase"] in ("done", "replace_old")
                             or (state["phase"] == "failed_stop" and state.get("new_pids"))):
            pair.schedule_report(state)

    class Handler(BaseHTTPRequestHandler):
        def answer(self, action):
            if token is not None and not hmac.compare_digest(
                    self.headers.get("Authorization", "").encode(), ("Bearer " + token).encode()):
                self.send_error(401)
                return
            if self.path.startswith("/console/") and token is None:
                self.send_error(404)
                return
            try:
                response, status = action(), 200
                if response is None:
                    response, status = {"error": "operation not found"}, 404
            except (ValueError, OSError, KeyError, TypeError) as e:
                response, status = {"error": str(e)}, 409
            data = json.dumps(response).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            def get():
                if self.path.startswith("/console/"):
                    return matcher_console.handle(pair, self.path)
                if self.path == "/pair":
                    return pair_settings(pair.cfg)
                if self.path == "/status":
                    return pair.status()
                inquiry = re.fullmatch(r"/operations/([A-Za-z0-9_-]{1,64})/reconciliation(?:\?order_id=([0-9]+))?", self.path)
                if inquiry:
                    state = load(pair.root / f"op-{inquiry[1]}.json")
                    if state is None:
                        return None
                    result = report(pair.root, inquiry[1], order_id=inquiry[2])
                    if state["old"] and (state["phase"] in ("replace_old", "done")
                                         or (state["phase"] == "failed_stop" and state.get("new_pids"))) and result["status"] == "pending":
                        pair.schedule_report(state)
                    return result
                m = re.fullmatch(r"/operations/([A-Za-z0-9_-]{1,64})", self.path)
                require(m, "unknown endpoint")
                return load(pair.root / f"op-{m[1]}.json")
            self.answer(get)

        def do_POST(self):
            def post():
                require(self.path in ("/console/role", "/console/upgrade", "/bootstrap", "/role", "/upgrade", "/cancel", "/takeover"), "unknown endpoint")
                size = int(self.headers.get("Content-Length", "0"))
                require(0 < size <= 4096, "invalid request size")
                body = json.loads(self.rfile.read(size))
                if self.path.startswith("/console/"):
                    return matcher_console.handle(pair, self.path, body)
                if self.path == "/cancel":
                    return pair.cancel(body["id"])
                if self.path == "/takeover":
                    return pair.takeover(body)
                body["action"] = self.path[1:]
                return pair.do(body)
            self.answer(post)
    ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("config", type=Path)
    parser.add_argument("--port", type=int)
    args = parser.parse_args()
    config = json.loads(args.config.read_text())
    serve(Pair(config), args.port if args.port is not None else config.get("admin_port", 9061))
