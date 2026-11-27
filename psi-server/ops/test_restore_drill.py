import argparse
from datetime import datetime, timezone
from io import StringIO
import unittest

from pitr_drill import database_name, timestamp
from restore_drill import compare_lines


class RecoveryEvidenceTest(unittest.TestCase):
    def test_recovers_postgresql_timestamps_with_trimmed_fractional_seconds(self):
        expected = datetime(2026, 11, 27, 14, 3, 10, 123400, tzinfo=timezone.utc)
        self.assertEqual(timestamp("2026-11-27T14:03:10.1234+00:00"), expected)
        self.assertEqual(timestamp("2026-11-27T22:03:10.1234+08:00"), expected)
        self.assertEqual(timestamp("2026-11-27T14:03:10Z"), expected.replace(microsecond=0))
        with self.assertRaises(argparse.ArgumentTypeError):
            timestamp("2026-11-27T14:03:10")

    def test_keeps_libpq_database_argument_on_the_drill_socket(self):
        self.assertEqual(database_name("psi_business"), "psi_business")
        for value in ("postgresql://other/psi_business", "host=other dbname=psi_business"):
            with self.assertRaises(argparse.ArgumentTypeError):
                database_name(value)

    def test_distinguishes_missing_posting_and_pending_receipt(self):
        header = "posting_id,line_id,finance_status\n"
        psi = StringIO(header + "already_booked,a,booked\npending,b,pending\n")
        finance = StringIO(header + "already_booked,a,booked\n")
        report = compare_lines(psi, finance, ("already_booked", "pending", "missing"))
        self.assertEqual(report["mismatched_trade_lines"], 1)
        self.assertEqual(report["trade_examples"], [
            {"posting_id": "pending", "line_id": "b", "fields": ["missing_finance_line"]},
        ])
        self.assertEqual(report["missing_required_postings"], [
            {"posting_id": "missing", "missing_from": ["finance", "psi"]},
            {"posting_id": "pending", "missing_from": ["finance", "psi"]},
        ])


if __name__ == "__main__":
    unittest.main()
