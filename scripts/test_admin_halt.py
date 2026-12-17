import unittest
from admin_halt import rejected_batch


class Halt(unittest.TestCase):
    def test_every_order_must_be_rejected_with_the_halt_reason(self):
        item = bytes(16) + bytes([6, 21]) + bytes(6)
        batch = bytes([14]) + bytes(16) + bytes([2]) + bytes(7) + item * 2
        self.assertTrue(rejected_batch(batch))
        self.assertFalse(rejected_batch(batch[:-1]))
        self.assertFalse(rejected_batch(batch[:-7] + bytes(7)))
