"""Live mode requires an explicit model and a discoverable Node binary."""

import contextlib
import io
import os
import sys
import unittest
from pathlib import Path
from unittest.mock import patch

from agiw import fleet_local_pilot as pilot


class ModelSelectionTests(unittest.TestCase):
    def test_live_mode_requires_explicit_model(self):
        with patch.object(sys, "argv", ["prog", "--mode", "live"]):
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                code = pilot.main()
        result = __import__("json").loads(out.getvalue())
        self.assertEqual(code, 2)
        self.assertEqual(result["outcome"], "BLOCKED")
        self.assertIn("MODEL", result["reason"])

    def test_missing_node_is_refused(self):
        with (
            patch.dict(os.environ, {}, clear=True),
            patch.object(pilot.shutil, "which", return_value=None),
            patch.object(pilot, "NODE_FALLBACK_DIRS", ()),
        ):
            with self.assertRaises(pilot.Refused):
                pilot.node_binary()

    def test_node_found_in_user_bin_when_path_is_minimal(self):
        import tempfile

        with tempfile.TemporaryDirectory() as td:
            node = Path(td) / "node"
            node.write_text("#!/bin/sh\n")
            node.chmod(0o755)
            with (
                patch.dict(os.environ, {}, clear=True),
                patch.object(pilot.shutil, "which", return_value=None),
                patch.object(pilot, "NODE_FALLBACK_DIRS", (td,)),
                patch.object(pilot.os, "name", "posix"),
            ):
                self.assertEqual(pilot.node_binary(), str(node))

    def test_node_from_env(self):
        with patch.dict(os.environ, {"AGIW_NODE": "/fixture/node"}):
            self.assertEqual(pilot.node_binary(), "/fixture/node")


if __name__ == "__main__":
    unittest.main()
