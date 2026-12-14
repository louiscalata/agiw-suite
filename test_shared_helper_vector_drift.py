"""Ensure shared-helper fixture files match their deterministic generator."""

import importlib.util
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent
GENERATOR_PATH = ROOT / "test_support/fixtures/generate_shared_helper_vectors.py"
SPEC = importlib.util.spec_from_file_location("shared_helper_vector_generator", GENERATOR_PATH)
GENERATOR = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(GENERATOR)


@unittest.skipIf(sys.platform == "win32", "CPython's Windows time functions reject negative timestamps")
class SharedHelperVectorDriftTests(unittest.TestCase):
    def test_saved_vectors_match_generator_byte_for_byte(self):
        timestamp, contracts = GENERATOR.render()
        self.assertEqual(
            (ROOT / "test_support/fixtures/shared-helper-timestamps.json").read_text(encoding="utf-8"),
            timestamp,
        )
        self.assertEqual(
            (ROOT / "test_support/fixtures/shared-helper-frozen-contracts.json").read_text(encoding="utf-8"),
            contracts,
        )


if __name__ == "__main__":
    unittest.main()
