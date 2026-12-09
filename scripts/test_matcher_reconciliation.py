import contextlib
import json
import sqlite3
import tempfile
import time
import unittest
from pathlib import Path

import matcher_reconciliation as audit


class HandoffAuditTest(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.op = "SW-7"
        self.symbol = "BTC_USDT"
        self.state = dict(request=dict(id=self.op, epoch=6), symbols=[self.symbol],
                          cuts={self.symbol: 83}, histories={self.symbol: 52}, phase="done")
        self.base = dict(history=52, cut=83, epoch=7, operation=self.op, symbol=self.symbol)
        self.directory = self.root / "handoff-audit" / self.op / self.symbol
        self.directory.mkdir(parents=True)
        self.candidate = dict(publication=5, session=-17, end=128, kind="cancel",
                              order_id=2**64-1, participant_id=1)

    def write(self, name, **fields):
        (self.directory / (name + ".json")).write_text(json.dumps(self.base | fields))

    def refresh(self):
        audit.refresh(self.root, self.state, {"environment": {"MATCHER_WAL_HISTORY": "52"}})
        return audit.report(self.root, self.op)

    def test_only_complete_same_image_evidence_can_confirm_a_missed_request(self):
        self.write("old", candidates=[self.candidate])
        self.assertEqual(self.refresh()["counts"], {"pending": 1, "admitted": 0, "missed": 0})
        for complete, publication, end in [(False, 5, 192), (True, 6, 192), (True, 5, 64)]:
            self.write("new", complete=complete, receipts=[],
                       frontiers=[dict(publication=publication, session=-17, end=end)])
            self.assertEqual(self.refresh()["counts"]["pending"], 1)
        self.write("new", complete=True, receipts=[], frontiers=[dict(publication=5, session=-17, end=192)])
        self.assertEqual(self.refresh()["counts"]["missed"], 1)
        self.assertEqual(self.refresh()["missed_requests"][0]["order_id"], str(2**64-1))
        result = audit.report(self.root, self.op, order_id=str(2**64-1))
        self.assertEqual([(r["kind"], r["status"]) for r in result["requests"]], [("cancel", "missed")])

    def test_order_lookup_preserves_payload_across_database_upgrade(self):
        legacy_schema = audit._SCHEMA.split("CREATE INDEX")[0].replace("raw_sbe TEXT,", "")
        with contextlib.closing(sqlite3.connect(self.root / "handoff-audit.sqlite3")) as db:
            db.executescript(legacy_schema)
        body = bytes(range(32)).hex()
        self.write("old", candidates=[self.candidate, self.candidate | {"end": 192, "raw_sbe": body}])
        for _ in range(2):
            self.refresh()
            rows = audit.report(self.root, self.op, order_id=self.candidate["order_id"])["requests"]
            self.assertEqual([r["raw_sbe"] for r in rows], [None, body])
        self.write("old", candidates=[self.candidate | {"raw_sbe": "00"}])
        self.assertEqual(self.refresh()["status"], "invalid_evidence")

    def test_admission_correlates_by_source_position_and_is_idempotent(self):
        self.write("old", candidates=[self.candidate, self.candidate | {"end": 192}])
        self.write("new", complete=False, frontiers=[], receipts=[dict(publication=5, session=-17, end=128, seq=84)])
        for _ in range(2):
            result = self.refresh()
            self.assertEqual(result["counts"], {"pending": 1, "admitted": 1, "missed": 0})
        self.assertEqual(len(audit.report(self.root,self.op,order_id=str(2**64-1))["requests"]), 2)

    def test_absent_manifest_and_identity_mismatch_cannot_report_no_loss(self):
        self.assertEqual(self.refresh()["status"], "pending")
        self.write("old", candidates=[])
        self.assertEqual(self.refresh()["status"], "complete")
        self.write("old", history=99, candidates=[])
        self.assertEqual(self.refresh()["status"], "invalid_evidence")

    def test_background_report_recovers_when_manifests_arrive_after_promotion(self):
        audit.schedule(self.root, self.state, {"environment": {"MATCHER_WAL_HISTORY": "52"}})
        self.assertEqual(audit.report(self.root,self.op)["status"], "pending")
        self.write("old", candidates=[self.candidate])
        self.write("new", complete=True, receipts=[dict(publication=5, session=-17, end=128, seq=84)],
                   frontiers=[dict(publication=5, session=-17, end=128)])
        deadline = time.monotonic() + 2
        while True:
            r = audit.report(self.root,self.op)
            if r["status"] == "complete":
                break
            self.assertLess(time.monotonic(), deadline)
            time.sleep(.01)
        self.assertEqual(r["counts"], {"pending": 0, "admitted": 1, "missed": 0})

    def test_malformed_receipts_cannot_classify_a_missing_admission(self):
        self.write("old", candidates=[self.candidate])
        self.write("new", complete=True, receipts={},
                   frontiers=[dict(publication=5, session=-17, end=192)])
        result = self.refresh()
        self.assertEqual(result["status"], "invalid_evidence")
        self.assertEqual(result["counts"]["missed"], 0)
