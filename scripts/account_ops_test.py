"""Unit checks for account operations. No live services."""
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch
import account_rollout as rollout
import account_archive as archive


class Operations(unittest.TestCase):
    def test_wrong_target(self):
        with self.assertRaises(ValueError):
            rollout.validate({"id":"A","endpoint":"http://example.org"}, {"instance_id":"B"})

    def test_failed_verification_stays_drained(self):
        actions = []
        def hook(node, key):
            actions.append(key)
            if key == "verify":
                raise RuntimeError("verification")
        def control(node, mode=None):
            return dict(instance_id="a",mode=mode or ("MAINTENANCE" if "install" in actions else "RUNNING"),in_flight=0,sha256="a"*64,pid=1,boot=2 if "install" in actions else 1)
        with patch.object(rollout,"hook",hook), patch.object(rollout,"control",control):
            with self.assertRaises(RuntimeError):
                rollout.upgrade({"id":"a","sha256":"a"*64,"timeout":2})
        self.assertIn("drain",actions)
        self.assertNotIn("join",actions)

    def test_corrupt_archive(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d)/"broken"
            path.write_bytes(b"bad")
            with self.assertRaises(ValueError):
                archive.verify(path,"0"*64)


if __name__=="__main__":
    unittest.main()
