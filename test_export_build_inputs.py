"""The build-input exporter carries every file wrapper-patch/sync-web.sh needs from the tree."""

import importlib.util
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent
_SPEC = importlib.util.spec_from_file_location("export_build_inputs", ROOT / "scripts" / "export-build-inputs.py")
EXPORT = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(EXPORT)


class ExportBuildInputs(unittest.TestCase):
    def test_mac_web_holds_every_sync_web_source(self):
        script = (ROOT / "wrapper-patch" / "sync-web.sh").read_text(encoding="utf-8")
        block = re.search(r"^SOURCES=\((.*?)\)", script, re.S | re.M)
        self.assertIsNotNone(block, "sync-web.sh no longer declares SOURCES")
        sources = block.group(1).split()
        self.assertIn("usage-format.mjs", sources)
        with tempfile.TemporaryDirectory(prefix="agiw-export-test-") as folder:
            out = Path(folder) / "out"
            result = subprocess.run(
                [sys.executable, "-B", str(ROOT / "scripts" / "export-build-inputs.py"), str(out)],
                capture_output=True,
                text=True,
                cwd=ROOT,
                env=dict(os.environ, PYTHONDONTWRITEBYTECODE="1"),
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            missing = [name for name in sources if not (out / "payload" / "mac-web" / name).is_file()]
            self.assertEqual(missing, [], "sync-web.sh would stop on these")

    def test_failed_git_status_is_not_a_clean_tree(self):
        original = EXPORT.subprocess.run

        def fake_run(cmd, **kwargs):
            if "rev-parse" in cmd:
                return subprocess.CompletedProcess(cmd, 0, stdout="abc\n", stderr="")
            if "status" in cmd:
                return subprocess.CompletedProcess(cmd, 128, stdout="", stderr="fatal: index is a directory\n")
            raise AssertionError(cmd)

        EXPORT.subprocess.run = fake_run
        argv = sys.argv
        try:
            with tempfile.TemporaryDirectory() as folder:
                dest = Path(folder) / "out"
                sys.argv = ["export-build-inputs.py", str(dest)]
                with self.assertRaises(SystemExit) as caught:
                    EXPORT.main()
                self.assertIn("fatal: index is a directory", str(caught.exception))
                self.assertFalse(dest.exists())
        finally:
            sys.argv = argv
            EXPORT.subprocess.run = original

    def test_a_failed_export_does_not_leave_the_destination(self):
        original = EXPORT.regular_file

        def missing(path):
            raise SystemExit(f"Missing or non-regular input: {path}")

        EXPORT.regular_file = missing
        argv = sys.argv
        try:
            with tempfile.TemporaryDirectory() as folder:
                dest = Path(folder) / "out"
                for _ in range(2):
                    sys.argv = ["export-build-inputs.py", str(dest)]
                    with self.assertRaises(SystemExit) as caught:
                        EXPORT.main()
                    self.assertIn("Missing or non-regular input", str(caught.exception))
                    self.assertNotIn("Refusing to replace", str(caught.exception))
                    self.assertFalse(dest.exists())
        finally:
            sys.argv = argv
            EXPORT.regular_file = original


if __name__ == "__main__":
    unittest.main()
