"""Historical collector fold outcomes recorded for projected-row fixtures."""

import unittest

import activity
from test_support.activity_collect_golden.support import load_cases, run_case
from test_support.collector_golden import add_collector_tests


class ActivityCollectGoldenTests(unittest.TestCase):
    """Pin history merging, bounds, errors, ordering and global calls."""


add_collector_tests(ActivityCollectGoldenTests, load_cases("history"), activity, run_case)


if __name__ == "__main__":
    unittest.main()
