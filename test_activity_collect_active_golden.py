"""Active collector fold outcomes recorded for projected-row fixtures."""

import unittest

import activity
from test_support.activity_collect_golden.support import load_cases, run_case
from test_support.collector_golden import add_collector_tests


class ActivityCollectActiveGoldenTests(unittest.TestCase):
    """Pin active priority, liveness, inventory reconciliation and failures."""


add_collector_tests(ActivityCollectActiveGoldenTests, load_cases("active"), activity, run_case)


if __name__ == "__main__":
    unittest.main()
