import unittest
from matcher_console import outcome, status
from test_matcher_ops import DONE, sample


class Console(unittest.TestCase):
    def test_success_requires_single_owner_and_accounted_inputs(self):
        nodes = sample()
        clean = dict(status="complete", counts=dict(admitted=3, missed=0, pending=0))
        self.assertEqual(outcome(DONE, nodes, ["BTC"], 9, clean)["result"], "applied")
        self.assertEqual(outcome(DONE, nodes, ["BTC"], 9, {"status": "pending"})["result"], "unknown")
        clean["counts"]["missed"] = 1
        self.assertEqual(outcome(DONE, nodes, ["BTC"], 9, clean)["result"], "unknown")
        nodes["BTC"]["a"]["primary"] = True
        with self.assertRaises(ValueError):
            outcome(DONE, nodes, ["BTC"], 9, clean)

    def test_no_process_or_file_details(self):
        nodes = sample()
        nodes["BTC"]["a"]["secret"] = "hidden"
        view = status(nodes, {"v1": "/secret/bin"})
        self.assertNotIn("secret", str(view))
        self.assertEqual(view["versions"], ["v1"])
        self.assertEqual(view["nodes"]["BTC"]["b"]["seq"], "15")

    def test_stale_epoch_is_rejected_before_any_command(self):
        from matcher_console import handle
        from unittest.mock import Mock, patch
        pair = Mock()
        pair.status.return_value = sample()
        with patch("matcher_console.pair_settings", return_value=dict(symbols=["BTC"], history=9)):
            reply = handle(pair, "/console/role", dict(id="1"*64, epoch="3", slot="a"))
        self.assertEqual(reply["result"], "failed")
        pair.do.assert_not_called()
