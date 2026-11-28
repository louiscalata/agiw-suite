"""Check the vendored Nisi tree from a source checkout."""

import subprocess
import sys
import unittest
from pathlib import Path


class VendorSyncTests(unittest.TestCase):
    def test_committed_tree_matches_manifest(self):
        root = Path(__file__).resolve().parent
        result = subprocess.run(
            [sys.executable, "-B", "scripts/vendor-sync.py", "check", "--dest", "vendor/nisi"],
            cwd=root,
            capture_output=True,
            text=True,
            timeout=15,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
