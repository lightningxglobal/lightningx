import contextlib
import os
import signal
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import matcher_admin as admin


@unittest.skipUnless(hasattr(os, "pidfd_open"), "Linux matcher management")
class ReplacementShutdownTest(unittest.TestCase):
    def setUp(self):
        admin.pidfd_exit_status_supported()
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        cfg = dict(control_dir=root.name, symbols=["BTC"], versions={"v2": sys.executable},
                   workers={"a": {}}, environment={})
        self.pair = admin.Pair(cfg)
        self.addCleanup(self.pair.guard.close)
        self.path = Path(root.name) / "op-upgrade.json"
        self.state = {"request": {"id": "upgrade", "version": "v2"}}

    def worker(self, code, protocol, receipt=False):
        # The launcher reaps the matcher. The controller is a sibling of
        # the launcher and cannot use waitpid on this worker.
        code_text = """
import os, pathlib, signal, sys
root = pathlib.Path(sys.argv[1])
def stop(*args):
    if sys.argv[3] == "yes":
        (root / "a.stopped.json").write_bytes((root / "a.stop-request.json").read_bytes())
    os._exit(int(sys.argv[2]))
signal.signal(signal.SIGINT, stop)
print(os.getpid(), flush=True)
while True: signal.pause()
"""
        launcher = subprocess.Popen([sys.executable, "-c",
            "import subprocess,sys,time; p=subprocess.Popen(sys.argv[1:]); time.sleep(.12); sys.exit(p.wait())",
            sys.executable, "-c", code_text, str(self.pair.root), str(code), "yes" if receipt else "no"],
            stdout=subprocess.PIPE, text=True)
        pid = int(launcher.stdout.readline())
        birth = admin.process_birth(pid)
        def cleanup():
            if birth and admin.process_birth(pid) == birth:
                with contextlib.suppress(ProcessLookupError):
                    os.kill(pid, signal.SIGKILL)
            launcher.wait(timeout=3)
            launcher.stdout.close()
        self.addCleanup(cleanup)
        self.launcher = launcher
        def call(slot, symbol, cmd="status", **params):
            if admin.process_birth(pid) is None:
                raise FileNotFoundError()
            return dict(pid=pid, symbols=["BTC"], primary=False, stop_receipt_version=protocol)
        self.pair.call = call
        return pid

    def test_zombie_exit_code_requires_identity_and_ptrace_read_permission(self):
        for dumpable in (True, False):
            with self.subTest(dumpable=dumpable):
                child = subprocess.Popen([sys.executable, "-c",
                    "import ctypes,os,sys; ctypes.CDLL(None).prctl(4,int(sys.argv[1]),0,0,0); os._exit(17)",
                    str(int(dumpable))])
                try:
                    pid = child.pid
                    birth = admin.process_birth(pid)
                    os.waitid(os.P_PID, pid, os.WEXITED | os.WNOWAIT)
                    self.assertIsNone(admin.zombie_exit_code(pid, "wrong birth"))
                    # A process with CAP_SYS_PTRACE can still observe this child.
                    try:
                        os.readlink(f"/proc/{pid}/ns/pid")
                        visible = True
                    except PermissionError:
                        visible = False
                    self.assertEqual(admin.zombie_exit_code(pid, birth), 17 if visible else None)
                finally:
                    child.wait(timeout=3)

    def test_nonchild_abnormal_exit_cannot_start_replacement_even_on_retry(self):
        self.worker(17, 1)
        for attempt in range(2):
            with patch.object(admin.subprocess, "Popen", side_effect=AssertionError("replacement started")):
                with self.assertRaisesRegex(ValueError, "exit|receipt"):
                    self.pair.replace(self.path, self.state, "a")
            self.state = admin.load(self.path)
            self.assertEqual(self.state["workers"]["a"]["phase"], "stop")

    def test_nonchild_zero_exit_still_requires_current_clean_receipt(self):
        self.worker(0, 1)
        admin.store(self.pair.root / "a.stopped.json", {"token": "earlier"})
        with patch.object(admin.subprocess, "Popen", side_effect=AssertionError("replacement started")):
            with self.assertRaisesRegex(ValueError, "receipt"):
                self.pair.replace(self.path, self.state, "a")

    def test_controller_restarts_after_clean_receipt_before_recording_start(self):
        self.worker(0, 1, receipt=True)
        original = admin.store
        def crash(path, obj):
            if path == self.path:
                progress = obj["workers"]["a"]
                if "exit_code" in progress or progress["phase"] == "start":
                    raise InterruptedError("control process exited")
            original(path, obj)
        with patch.object(admin, "store", crash), self.assertRaises(InterruptedError):
            self.pair.replace(self.path, self.state, "a")
        self.launcher.wait(timeout=3)
        state = admin.load(self.path)
        self.assertEqual(state["workers"]["a"]["phase"], "stop")
        self.assertNotIn("exit_code", state["workers"]["a"])
        self.pair.guard.close()
        recovered = admin.Pair(self.pair.cfg)
        self.addCleanup(recovered.guard.close)
        with patch.object(recovered, "call", side_effect=FileNotFoundError), \
             patch.object(admin.subprocess, "Popen", side_effect=InterruptedError("replacement launched")), \
             self.assertRaisesRegex(InterruptedError, "replacement launched"):
            recovered.replace(self.path, state, "a")
        self.assertEqual(admin.load(self.path)["workers"]["a"]["phase"], "start")

    def test_legacy_nonchild_exit_code_controls_replacement(self):
        if not admin.pidfd_exit_status_supported():
            self.skipTest("kernel cannot report a reaped nonchild's status")
        self.worker(0, 0)
        with patch.object(admin.subprocess, "Popen", side_effect=InterruptedError("replacement launched")), \
             self.assertRaisesRegex(InterruptedError, "replacement launched"):
            self.pair.replace(self.path, self.state, "a")
        self.assertEqual(admin.load(self.path)["workers"]["a"]["exit_code"], 0)

    def test_legacy_nonchild_nonzero_exit_is_persisted(self):
        if not admin.pidfd_exit_status_supported():
            self.skipTest("kernel cannot report a reaped nonchild's status")
        self.worker(17, 0)
        with self.assertRaisesRegex(ValueError, "17"):
            self.pair.replace(self.path, self.state, "a")
        self.assertEqual(admin.load(self.path)["workers"]["a"]["exit_code"], 17)

    def test_current_receipt_cannot_override_known_nonzero_exit(self):
        if not admin.pidfd_exit_status_supported():
            self.skipTest("kernel cannot report a reaped nonchild's status")
        self.worker(31, 1, receipt=True)
        with self.assertRaisesRegex(ValueError, "31"):
            self.pair.replace(self.path, self.state, "a")
        self.assertEqual(admin.load(self.path)["phase"], "failed_stop")

    def test_unsupported_legacy_kernel_keeps_worker_running(self):
        pid = self.worker(0, 0)
        with patch.object(admin, "pidfd_exit_status_supported", return_value=False), \
             self.assertRaisesRegex(ValueError, "cannot verify"):
            self.pair.replace(self.path, self.state, "a")
        self.assertIsNotNone(admin.process_birth(pid))

    def test_failed_stop_is_final_and_allows_new_operation_after_repair(self):
        req = dict(id="upgrade", action="upgrade", version="v2", slot="b", epoch=4)
        admin.store(self.path, dict(request=req, symbols=["BTC"], phase="failed_stop",
                                    failed_slot="a", stop_error="standby failed", old="a"))
        admin.store(self.pair.root / "authority.json", dict(owner="b", epoch=5))
        self.pair.call = lambda *args, **kwargs: dict(symbols=["BTC"])
        with self.assertRaisesRegex(ValueError, "standby failed"):
            self.pair.do(req)
        next_req = dict(id="next", action="role", role="master", epoch=5, slot="a")
        with patch.object(self.pair, "run", return_value="new operation") as new_op:
            self.assertEqual(self.pair.do(next_req), "new operation")
        self.assertEqual(new_op.call_args.args[1]["old"], "b")
        self.assertEqual(admin.load(self.path)["phase"], "failed_stop")

    def test_pending_legacy_start_is_not_reinterpreted_as_verified(self):
        req = dict(id="upgrade", action="upgrade", version="v2", slot="b", epoch=4)
        admin.store(self.path, dict(request=req, symbols=["BTC"], phase="prepare", old="a",
                                    workers={"b":dict(phase="start", pid=1234)}))
        with self.assertRaisesRegex(ValueError, "no verified stop"):
            self.pair.do(req)
