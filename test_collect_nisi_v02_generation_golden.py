"""Generation collector outputs recorded from the same unmodified source."""

import test_support.posix_only  # noqa: F401  (skips this module on Windows)

# isort: split
import unittest

import nisi_v02
from test_support.collect_nisi_v02_golden.support import load_cases, run_case
from test_support.collector_golden import add_collector_tests


class CollectNisiV02GenerationGoldenTests(unittest.TestCase):
    """Preserve manifest pinning, host ordering and activation boundaries."""


add_collector_tests(CollectNisiV02GenerationGoldenTests, load_cases("generation"), nisi_v02, run_case)


if __name__ == "__main__":
    unittest.main()
