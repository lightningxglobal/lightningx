from contextlib import redirect_stdout
import io
import unittest
from unittest.mock import Mock, patch

from matcher_admin import pair_settings
from matcher_ops import execute, inspect_pair, verify


def sample():
    return {"BTC": {
        "a": {"primary": False, "accepting": False, "epoch": 3, "history": 9,
              "seq": 14, "pid": 10, "publications": [2]},
        "b": {"primary": True, "accepting": True, "durable": 13, "epoch": 4, "history": 9,
              "seq": 15, "pid": 11, "publications": [2]},
    }}


REQUEST = {"action": "role", "role": "master", "epoch": 3, "slot": "b", "id": "ticket"}
DONE = {"phase": "done", "request": REQUEST, "old": "a", "target": "b", "symbols": ["BTC"],
        "cuts": {"BTC": 12}, "new_pids": {"BTC": 11}}


class MatcherOpsTests(unittest.TestCase):
    def test_worker_restart_cannot_override_shared_wal_or_history(self):
        cfg = {"symbols": ["BTC"], "versions": {}, "control_dir": "/ctl",
               "environment": {"MATCHER_WAL_DIR": "/wal", "MATCHER_WAL_HISTORY": "9"},
               "workers": {"a": {"MATCHER_DR_DIR": "/a"}, "b": {"MATCHER_DR_DIR": "/b"}}}
        for key, stale in [("MATCHER_WAL_DIR", "/stale"), ("MATCHER_WAL_HISTORY", "8")]:
            cfg["workers"]["b"][key] = stale
            with self.assertRaisesRegex(ValueError, key):
                pair_settings(cfg)
            del cfg["workers"]["b"][key]

    def test_upgrade_verification_requires_both_old_slots_to_have_stopped_cleanly(self):
        nodes = sample()
        for node in nodes["BTC"].values():
            node["version"] = "v2"
        slots = {"a": {"phase": "ready", "stop_verified": True}, "b": {"phase": "ready"}}
        op = dict(DONE, request=dict(REQUEST, action="upgrade", version="v2"),
                  workers=slots, release_file=[1, 2, 3, 4])
        with patch("matcher_ops.release_identity", return_value=op["release_file"]):
            with self.assertRaisesRegex(ValueError, "槽 b.*停机"):
                verify(op, nodes, ["BTC"], 9)
            slots["b"]["stop_verified"] = True
            self.assertTrue(verify(op, nodes, ["BTC"], 9))

    def test_failed_stop_prints_recorded_reason_without_resubmitting(self):
        op = dict(DONE, request=dict(REQUEST, action="upgrade", version="v2"),
                  phase="failed_stop", stop_error="exit code 17")
        call = Mock(side_effect=[op])
        with self.assertRaisesRegex(ValueError, "exit code 17"):
            execute(call, "ticket", "v2", ["BTC"], 9, None, 0)
        call.assert_called_once_with("/operations/ticket")

    def test_verify_busy_pair_at_distinct_positions(self):
        self.assertTrue(verify(DONE, sample(), ["BTC"], 9))

    def test_durable_lag_only_can_retry(self):
        nodes = sample()
        nodes["BTC"]["b"]["durable"] = 11
        self.assertFalse(verify(DONE, nodes, ["BTC"], 9))
        del nodes["BTC"]["b"]["durable"]
        with self.assertRaises(ValueError):
            verify(DONE, nodes, ["BTC"], 9)

    def test_dual_primary_wrong_history_and_missing_symbol_fail(self):
        for key, value in [("primary", True), ("history", 10), ("seq", 11)]:
            nodes = sample()
            nodes["BTC"]["a"][key] = value
            with self.assertRaises(ValueError):
                verify(DONE, nodes, ["BTC"], 9)
        with self.assertRaises(ValueError):
            inspect_pair(sample(), ["BTC", "ETH"], 9)

    def test_success_reports_prefetch_audit_without_waiting(self):
        for report, expected in [
            (ConnectionRefusedError(), "核查中"),
            ({"status": "pending", "counts": {"pending": 2, "admitted": 3, "missed": 0}}, "待核查=2"),
            ({"status": "complete", "counts": {"pending": 0, "admitted": 3, "missed": 1}}, "已错失=1"),
        ]:
            output = io.StringIO()
            call = Mock(side_effect=[DONE, sample(), report])
            with redirect_stdout(output):
                execute(call, "ticket", None, ["BTC"], 9, None, 0)
            self.assertIn(expected, output.getvalue())
            self.assertIn("matcher-ops report --id ticket", output.getvalue())
            self.assertEqual(call.call_args.args, ("/operations/ticket/reconciliation",))

    def test_existing_done_does_not_post_again(self):
        call = Mock(side_effect=[DONE, sample(), {"status": "pending", "counts": {}}])
        execute(call, "ticket", None, ["BTC"], 9, None, 0)
        self.assertTrue(all(len(c.args) == 1 for c in call.call_args_list))

    def test_existing_operation_cannot_change_version_or_reverse_a_later_switch(self):
        for version, responses in [("v2", [DONE]), (None, [DONE, {"BTC": dict(sample()["BTC"], b=dict(sample()["BTC"]["b"], epoch=5))}])]:
            call = Mock(side_effect=responses)
            with self.assertRaises(ValueError):
                execute(call, "ticket", version, ["BTC"], 9, None, 0)
            self.assertTrue(all(len(c.args) == 1 for c in call.call_args_list))

    def test_resume_uses_saved_request_even_if_status_unavailable_mid_upgrade(self):
        pending = dict(DONE, phase="release")
        call = Mock(side_effect=[pending, DONE, sample(), {"status": "pending", "counts": {}}])
        execute(call, "ticket", None, ["BTC"], 9, None, 0)
        self.assertEqual(call.call_args_list[1].args, ("/role", REQUEST))

    def test_new_operation_chooses_current_standby(self):
        nodes = sample()
        request = dict(REQUEST, slot="a", epoch=4)
        call = Mock(side_effect=[None, nodes, dict(DONE, request=request, phase="cancelled")])
        with self.assertRaises(ValueError):
            execute(call, "ticket", None, ["BTC"], 9, None, 0)
        self.assertEqual(call.call_args_list[-1].args, ("/role", request))
