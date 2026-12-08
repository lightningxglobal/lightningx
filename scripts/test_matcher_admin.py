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

    def call(self, slot, symbol, /, cmd="status", **params):
        self.calls.append((slot, symbol, cmd))
        if slot == "ingress":
            if cmd == "hold":
                self.active[symbol] = (None, 1)
            if cmd == "resume":
                self.active[symbol] = (params["slot"], params["epoch"])
            if cmd == "release":
                self.active[symbol] = (params["slot"], params["epoch"])
            return dict(slot=slot, active=self.active[symbol][0], epoch=self.active[symbol][1],
                        history=1, seq=self.trades[symbol])
        if cmd == "demote":
            self.owner[symbol] = None
        if cmd == "promote":
            self.owner[symbol] = slot
            self.epochs[symbol][slot] = params["epoch"]
        pid = (12 if self.restarted else 11) if slot == "b" else 10
        return dict(primary=self.owner[symbol] == slot, drained=True, seq=self.trades[symbol],
                    history=1, depth=7, pid=pid, epoch=self.epochs[symbol][slot], outputs=[57],
                    publications=[42], symbols=self.process_symbols)


class ManagementTest(unittest.TestCase):
    request = {"action": "role", "slot": "b", "role": "master", "epoch": 1, "id": "handoff"}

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
            pair.call("ingress", "BTC", "hold", epoch=1)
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
