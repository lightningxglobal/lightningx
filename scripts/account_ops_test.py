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

    def test_separate_retention_requires_explicit_deletion(self):
        flags = dict(remove_verified=True, restore_drill_confirmed=True)
        self.assertEqual(archive.retention({}), (365, False, None))
        self.assertEqual(archive.retention(dict(flags, retention_days=30, archive_retention_days=60)),
                         (30, True, None))
        flags["remove_expired_archives"] = True
        self.assertEqual(archive.retention(dict(flags, retention_days=30, archive_retention_days=60)),
                         (30, True, 60))
        for days in (None, 0, True, -1):
            with self.assertRaises(ValueError):
                archive.retention(dict(flags, archive_retention_days=days))
        with self.assertRaises(ValueError):
            archive.retention(dict(remove_expired_archives=True, archive_retention_days=1))

    def test_partition_mismatch_is_not_transient(self):
        import subprocess
        error = subprocess.CalledProcessError(3, "psql", stderr=b"ERROR:  P0001: partition mismatch")
        with patch.object(subprocess, "check_output", side_effect=error):
            with self.assertRaises(ValueError):
                archive.sql("SELECT 1")

    def test_parallel_archive_is_rejected(self):
        with tempfile.TemporaryDirectory() as d, patch.object(archive, "sql") as sql:
            with archive.exclusive(Path(d)):
                with self.assertRaises(BlockingIOError):
                    archive.main(dict(directory=d))
                sql.assert_not_called()

    def test_retry_then_recover(self):
        with tempfile.TemporaryDirectory() as d, patch.object(archive, "run", side_effect=[OSError(), OSError(), None]) as job, \
             patch.object(archive, "sql") as sql, patch("time.sleep") as sleep:
            archive.main(dict(directory=d))
            self.assertEqual(job.call_count, 3)
            self.assertEqual([c.args[0] for c in sleep.call_args_list], [1, 2])
            self.assertIn("last_success", sql.call_args.args[0])

    def test_persistent_failure_and_integrity_failure(self):
        for failure, attempts in [(OSError(), 3), (ValueError(), 1)]:
            with tempfile.TemporaryDirectory() as d, patch.object(archive, "run", side_effect=failure) as job, \
                 patch.object(archive, "sql") as sql, patch("time.sleep"):
                with self.assertRaises(type(failure)):
                    archive.main(dict(directory=d))
                self.assertEqual(job.call_count, attempts)
                self.assertIn("failed=true", sql.call_args.args[0])

    def test_corrupt_archive(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d)/"broken"
            path.write_bytes(b"bad")
            with self.assertRaises(ValueError):
                archive.verify(path,"0"*64)


if __name__=="__main__":
    unittest.main()
