import unittest
from run_admin_validation import measured_reads


class Collection(unittest.TestCase):
    def test_excludes_warmup_and_samples_already_in_cache(self):
        samples = [(0, "old"), (1, "old"), (2, "fresh"), (3, "fresh"), (4, "new")]
        self.assertEqual(measured_reads(samples, 5, 4), {"reads": 4, "refreshes": 2})
