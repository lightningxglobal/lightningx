import fcntl
import os
import tempfile
import threading
import unittest
from pathlib import Path
from unittest.mock import patch

import matcher_admin as admin


class ModelPair(admin.Pair):
    def __init__(self, root):
        super().__init__({"control_dir": root, "symbols": ["BTC", "ETH"], "versions": {"v2": "exchange-engine"}})
        self.process_symbols = self.symbols.copy()
        self.owner, self.epochs, self.active, self.trades = {}, {}, {}, {}
        for symbol in self.symbols:
            self.owner[symbol] = "a"
            self.epochs[symbol] = {"a": 1, "b": 0}
            self.active[symbol] = ("a", 1)
            self.trades[symbol] = 91
        admin.store(self.root / "authority.json", {"owner": "a", "epoch": 1})
        self.restarted = False
        self.calls = []

    def schedule_report(self, state):
        self.audit_operation = state["request"]["id"]

    def call(self, slot, symbol, /, cmd="status", **params):
        self.calls.append((slot, symbol, cmd))
        if slot not in ("a", "b"):
            raise AssertionError("only two workers exist")
        if cmd == "hold":
            self.active[symbol] = (None, params["epoch"])
        if cmd in ("resume", "release"):
            self.active[symbol] = (slot, params["epoch"])
        if cmd == "demote":
            self.owner[symbol] = None
        if cmd == "promote":
            self.owner[symbol] = slot
            self.epochs[symbol][slot] = params["epoch"]
        pid = (12 if self.restarted else 11) if slot == "b" else 10
        return dict(images=[42], orders_stream=10000, ready=True, covered=True, durable=self.trades[symbol], boundaries=[[42, 128]],
                    accepting=self.active[symbol][0] == slot, primary=self.owner[symbol] == slot, drained=True, seq=self.trades[symbol],
                    history=1, depth=7, pid=pid, epoch=self.epochs[symbol][slot], outputs=[57],
                    publications=[42], symbols=self.process_symbols)


class ManagementTest(unittest.TestCase):
    request = {"action": "role", "slot": "b", "role": "master", "epoch": 1, "id": "handoff"}

    def test_replacement_preserves_cluster_directory_and_selects_only_pair_symbols(self):
        with tempfile.TemporaryDirectory() as root:
            pair = ModelPair(root)
            self.addCleanup(pair.guard.close)
            pair.symbols = ["ETH_USDT"]
            pair.cfg["environment"] = {"SYMBOLS": "BTC_USDT,ETH_USDT", "MATCHER_SYMBOLS": "ETH_USDT"}
            pair.cfg["workers"] = {"a": {}}
            env = pair.replacement_environment("a", "v2")
            self.assertEqual(env["SYMBOLS"], "BTC_USDT,ETH_USDT")
            self.assertEqual(env["MATCHER_SYMBOLS"], "ETH_USDT")
            pair.cfg["environment"]["SYMBOLS"] = "BTC_USDT"
            with self.assertRaisesRegex(ValueError, "missing hosted symbols"):
                pair.replacement_environment("a", "v2")
            # Legacy configurations specify the hosted symbols only in the pair.
            pair.cfg["environment"] = {}
            with patch.dict(os.environ, {"SYMBOLS": "BTC_USDT,ETH_USDT"}):
                self.assertEqual(pair.replacement_environment("a", "v2")["SYMBOLS"], "ETH_USDT")

    def test_rejects_different_input_streams_before_holding_current_primary(self):
        with tempfile.TemporaryDirectory() as root:
            pair = ModelPair(root)
            self.addCleanup(pair.guard.close)
            original = pair.call
            def call(slot, symbol, cmd="status", **params):
                reply = original(slot, symbol, cmd, **params)
                if slot == "b":
                    reply["orders_stream"] += 1
                return reply
            pair.call = call
            with self.assertRaisesRegex(ValueError, "different input streams"):
                pair.do(dict(self.request))
            self.assertFalse(any(cmd == "hold" for _, _, cmd in pair.calls))

    def test_refuse_mixed_catalog_protocol_before_holding_primary(self):
        with tempfile.TemporaryDirectory() as root:
            pair = ModelPair(root)
            self.addCleanup(pair.guard.close)
            original = pair.call
            def call(slot, symbol, cmd="status", **params):
                reply = original(slot, symbol, cmd, **params)
                if slot == "a":
                    reply["approved"] = 1
                return reply
            pair.call = call
            with self.assertRaisesRegex(ValueError, "different approved catalogs"):
                pair.do(dict(self.request))
            self.assertFalse(any(cmd == "hold" for _, _, cmd in pair.calls))

    def test_takeover_keeps_authority_when_standby_has_another_catalog(self):
        with tempfile.TemporaryDirectory() as root:
            pair = ModelPair(root)
            self.addCleanup(pair.guard.close)
            authority = {"owner": "a", "epoch": 1, "approved": 7}
            admin.store(pair.root / "authority.json", authority)
            original = pair.call
            def call(slot, symbol, cmd="status", **params):
                if slot == "a":
                    raise ConnectionRefusedError()
                return dict(original(slot, symbol, cmd, **params), approved=8)
            pair.call = call
            with self.assertRaisesRegex(ValueError, "takeover catalog"):
                pair.takeover(dict(id="takeover", epoch=1, slot="b", old_isolated=True))
            self.assertEqual(admin.load(pair.root / "authority.json"), authority)
            self.assertFalse(any(cmd == "prepare" for _, _, cmd in pair.calls))

    def interrupted(self, pair, stage):
        write = admin.store
        def save(path, obj):
            write(path, obj)
            if obj.get("phase") == stage:
                raise ConnectionAbortedError(stage)
        with patch.object(admin, "store", save), self.assertRaises(ConnectionAbortedError):
            pair.do(dict(self.request))

    def test_retry_from_every_persisted_handoff_phase(self):
        for phase in ("prepare", "hold", "drain", "demote", "grant", "promote", "release", "done"):
            with self.subTest(phase=phase), tempfile.TemporaryDirectory() as root:
                pair = ModelPair(root)
                self.addCleanup(pair.guard.close)
                self.interrupted(pair, phase)
                self.assertEqual(pair.do(dict(self.request))["phase"], "done")
                self.assertEqual(pair.active, {"BTC": ("b", 2), "ETH": ("b", 2)})
                before = list(pair.calls)
                pair.do(dict(self.request))
                self.assertEqual(before, pair.calls)
                with self.assertRaisesRegex(ValueError, "stale"):
                    pair.do(dict(self.request, id="stale"))

    def test_waits_for_local_execution_to_reach_the_assigned_cut(self):
        with tempfile.TemporaryDirectory() as root:
            pair = ModelPair(root)
            self.addCleanup(pair.guard.close)
            remaining = {}
            original = pair.call

            def pending(slot, symbol, /, cmd="status", **params):
                reply = original(slot, symbol, cmd, **params)
                if cmd == "hold":
                    reply.update(seq=89, cut=91)
                    remaining[symbol] = 1
                elif slot == "a" and cmd == "status" and remaining.get(symbol):
                    reply["seq"] = 90
                    remaining[symbol] -= 1
                if cmd == "cover":
                    self.assertEqual(remaining[symbol], 0)
                    self.assertEqual(params["cut"], 91)
                return reply

            with patch.object(pair, "call", pending):
                result = pair.do(dict(self.request))
            self.assertEqual(result["cuts"], {"BTC": 91, "ETH": 91})
            self.assertEqual(result["phase"], "done")

    def test_incomplete_session_coverage_preserves_old_authority(self):
        with tempfile.TemporaryDirectory() as root:
            pair = ModelPair(root)
            self.addCleanup(pair.guard.close)
            pair.cfg["operation_timeout_seconds"] = 0
            original = pair.call
            def no_coverage(slot, symbol, /, cmd="status", **params):
                reply = original(slot, symbol, cmd, **params)
                if cmd == "cover":
                    self.assertEqual(params["boundaries"], [[42, 128]])
                    reply["covered"] = False
                return reply
            with patch.object(pair, "call", no_coverage), self.assertRaises(TimeoutError):
                pair.do(dict(self.request))
            self.assertEqual(pair.owner, {"BTC": "a", "ETH": "a"})
            self.assertEqual(pair.active, {"BTC": ("a", 1), "ETH": ("a", 1)})
            self.assertEqual(admin.load(pair.root / "op-handoff.json")["phase"], "cancelled")

    def test_cancel_resumes_old_primary_when_prepared_target_is_down(self):
        with tempfile.TemporaryDirectory() as root:
            pair = ModelPair(root)
            self.addCleanup(pair.guard.close)
            self.interrupted(pair, "drain")
            original = pair.call
            def target_down(slot, symbol, /, cmd="status", **params):
                if slot == "b":
                    raise ConnectionRefusedError("standby unavailable")
                return original(slot, symbol, cmd, **params)
            with patch.object(pair, "call", target_down):
                with self.assertRaises(ConnectionRefusedError):
                    pair.cancel("handoff")
                self.assertEqual(pair.active, {"BTC": ("a", 1), "ETH": ("a", 1)})
                self.assertEqual(admin.load(pair.root / "op-handoff.json")["phase"], "cancelling")
            self.assertEqual(pair.cancel("handoff")["phase"], "cancelled")

    def test_release_reply_lost_after_input_has_reopened(self):
        with tempfile.TemporaryDirectory() as root:
            pair = ModelPair(root)
            self.addCleanup(pair.guard.close)
            original = pair.call
            def lost_reply(slot, symbol, /, cmd="status", **params):
                reply = original(slot, symbol, cmd, **params)
                if cmd == "release":
                    raise ConnectionResetError("reply lost")
                return reply
            with patch.object(pair, "call", lost_reply), self.assertRaises(ConnectionResetError):
                pair.do(dict(self.request))
            self.assertEqual(pair.active["BTC"], ("b", 2))
            pair.trades["BTC"] += 1
            self.assertEqual(pair.do(dict(self.request))["phase"], "done")

    def test_target_restart_after_cover_cannot_receive_grant(self):
        with tempfile.TemporaryDirectory() as root:
            pair = ModelPair(root)
            self.addCleanup(pair.guard.close)
            self.interrupted(pair, "grant")
            pair.restarted = True
            with self.assertRaisesRegex(ValueError, "target|standby"):
                pair.do(dict(self.request))
            self.assertEqual(admin.load(pair.root / "authority.json")["epoch"], 1)
            self.assertTrue(all(owner is None for owner in pair.owner.values()))

    def test_dead_old_worker_needs_matching_receipt_and_both_free_locks(self):
        with tempfile.TemporaryDirectory() as root:
            pair = ModelPair(root)
            self.addCleanup(pair.guard.close)
            self.interrupted(pair, "demote")
            original = pair.call
            def old_gone(slot, symbol, /, cmd="status", **params):
                if slot == "a":
                    raise ConnectionRefusedError()
                return original(slot, symbol, cmd, **params)
            pair.cfg["environment"] = {"MATCHER_WAL_DIR": root}
            with patch.object(pair, "call", old_gone):
                with self.assertRaisesRegex(ValueError, "receipt"):
                    pair.do(dict(self.request))
                for symbol in pair.symbols:
                    admin.store(pair.root / f"a.{symbol}.demoted.json",
                                dict(id="handoff", epoch=1, cut=91, history=1, pid=10, depth=7))
                    (pair.root / f"{symbol}.writer.lock").touch()
                wal = pair.root / "10000.wal"
                wal.touch()
                for path in (wal, pair.root / "BTC.writer.lock"):
                    with path.open("rb") as lock:
                        fcntl.flock(lock, fcntl.LOCK_EX)
                        with self.assertRaises(BlockingIOError):
                            pair.do(dict(self.request))
                        self.assertEqual(admin.load(pair.root / "authority.json")["epoch"], 1)
                self.assertEqual(pair.do(dict(self.request))["phase"], "done")

    def test_late_coverage_refusal_resumes_only_if_every_old_writer_is_intact(self):
        for refuse_at in ("BTC", "ETH"):
            with self.subTest(symbol=refuse_at), tempfile.TemporaryDirectory() as root:
                pair = ModelPair(root)
                self.addCleanup(pair.guard.close)
                original = pair.call
                def changed(slot, symbol, /, cmd="status", **params):
                    if cmd == "demote" and symbol == refuse_at:
                        raise ValueError("input coverage changed before demotion")
                    reply = original(slot, symbol, cmd, **params)
                    reply.update(id="handoff", resumable=reply["primary"] and not reply["accepting"])
                    return reply
                with patch.object(pair, "call", changed), self.assertRaisesRegex(ValueError, "coverage"):
                    pair.do(dict(self.request))
                saved = admin.load(pair.root / "op-handoff.json")
                if refuse_at == "BTC":
                    self.assertEqual(saved["phase"], "cancelled")
                    self.assertEqual(pair.active, {"BTC": ("a", 1), "ETH": ("a", 1)})
                else:
                    self.assertEqual(saved["phase"], "demote")
                    self.assertTrue(all(slot is None for slot, _ in pair.active.values()))

    def test_running_binary_must_match_the_release_pinned_before_shutdown(self):
        with tempfile.TemporaryDirectory() as root:
            target = Path(root) / "exchange-engine"
            target.write_bytes(b"original build")
            pinned = admin.release_identity(target)
            replacement = Path(root) / "replacement"
            replacement.write_bytes(b"unexpected build")
            os.replace(replacement, target)
            running = Path(root) / "running-exe"
            running.symlink_to(target)
            self.assertTrue(running.samefile(target))
            self.assertNotEqual(admin.release_identity(running), pinned)

    def test_cancel_interrupts_an_active_drain_wait(self):
        with tempfile.TemporaryDirectory() as root:
            pair = ModelPair(root)
            self.addCleanup(pair.guard.close)
            reached = threading.Event()
            original = pair.call
            def blocked(slot, symbol, /, cmd="status", **params):
                state = original(slot, symbol, cmd, **params)
                if slot == "a" and pair.active[symbol][0] is None:
                    state["drained"] = False
                    reached.set()
                return state
            failures = []
            def run():
                try:
                    pair.do(dict(self.request))
                except ValueError as error:
                    failures.append(str(error))
            with patch.object(pair, "call", blocked):
                thread = threading.Thread(target=run)
                thread.start()
                self.assertTrue(reached.wait(2))
                self.assertEqual(pair.cancel("handoff")["phase"], "cancelled")
                thread.join(2)
            self.assertEqual(failures, ["handoff wait cancelled"])
            self.assertEqual(pair.active["BTC"], ("a", 1))

    def test_new_operation_refuses_an_incomplete_worker_symbol_set(self):
        with tempfile.TemporaryDirectory() as root:
            pair = ModelPair(root)
            self.addCleanup(pair.guard.close)
            pair.symbols = ["BTC"]
            with self.assertRaisesRegex(ValueError, "symbol set"):
                pair.do(dict(self.request))
            self.assertFalse((Path(root) / "op-handoff.json").exists())
            self.assertEqual(pair.active["ETH"], ("a", 1))

    def test_cancel_after_one_of_two_symbols_is_held(self):
        with tempfile.TemporaryDirectory() as root:
            pair = ModelPair(root)
            self.addCleanup(pair.guard.close)
            self.interrupted(pair, "hold")
            pair.call("a", "BTC", "hold", id="handoff", epoch=1)
            with self.assertRaisesRegex(ValueError, "resume pending"):
                pair.do(dict(self.request, id="opposite", slot="a"))
            self.assertEqual(pair.cancel("handoff")["phase"], "cancelled")
            self.assertEqual(pair.active, {"BTC": ("a", 1), "ETH": ("a", 1)})
            self.assertTrue(all(owner == "a" for owner in pair.owner.values()))
            self.assertEqual(pair.do(dict(self.request, id="retry"))["phase"], "done")

    def test_release_refuses_restarted_target_and_symbol_changes(self):
        with tempfile.TemporaryDirectory() as root:
            pair = ModelPair(root)
            self.addCleanup(pair.guard.close)
            self.interrupted(pair, "release")
            pair.restarted = True
            with self.assertRaisesRegex(ValueError, "grant"):
                pair.do(dict(self.request))
            self.assertTrue(all(a is None for a, _ in pair.active.values()))
            pair.symbols = ["BTC"]
            with self.assertRaisesRegex(ValueError, "symbol configuration"):
                pair.do(dict(self.request))


if __name__ == "__main__":
    unittest.main()
