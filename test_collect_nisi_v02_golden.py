"""Legacy collector outputs and ordered reads recorded from unmodified source."""

import test_support.posix_only  # noqa: F401  (skips this module on Windows)

# isort: split
import unittest

import nisi_v02
from test_support.collect_nisi_v02_golden.support import load_cases, run_case
from test_support.collector_golden import add_collector_tests


class CollectNisiV02GoldenTests(unittest.TestCase):
    """Preserve complete results, partial snapshots and escaping errors."""

    def test_traced_catches_follow_the_raising_line(self):
        import sys
        from collections import Counter

        from test_support.collect_nisi_v02_golden.audit import make_trace

        wanted = {"host_missing", "fault_owned_1_invalid_missing"}
        seen = set()
        for mode in ("commit", "generation"):
            for case in load_cases(mode):
                if case["name"] not in wanted:
                    continue
                seen.add(case["name"])
                branches = Counter()
                case_outer = []
                previous = sys.gettrace()
                sys.settrace(make_trace(nisi_v02, set(), Counter(), branches, case_outer))
                try:
                    actual = run_case(nisi_v02, case)
                finally:
                    sys.settrace(previous)
                # Same rule as the audit: a caught outer fault is recorded, so it is not a normal completion.
                if not case_outer and any(event[0] == "_owned" for event in actual["events"]):
                    branches["outer_try_normal_completion_or_early_return"] += 1
                attempts = branches["inner_try_attempts"]
                inner_normal = (
                    attempts - branches["inner_try_matched_exception"] - branches["inner_try_unmatched_exception"]
                )
                with self.subTest(mode=mode, name=case["name"]):
                    if case["name"] == "host_missing":
                        self.assertGreaterEqual(branches["inner_try_matched_exception"], 1)
                        self.assertEqual(branches["outer_try_matched_exception"], 0)
                        self.assertGreaterEqual(branches["outer_try_normal_completion_or_early_return"], 1)
                        self.assertEqual((attempts, inner_normal), (5, 4))
                    else:
                        self.assertGreaterEqual(branches["outer_try_matched_exception"], 1)
                        self.assertEqual(branches["outer_try_normal_completion_or_early_return"], 0)
        self.assertEqual(seen, wanted)


add_collector_tests(CollectNisiV02GoldenTests, load_cases("commit"), nisi_v02, run_case)


if __name__ == "__main__":
    unittest.main()
