"""Icon regeneration must keep the previous catalog when rendering fails."""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent


class BuildIconsTests(unittest.TestCase):
    def test_missing_renderer_keeps_the_previous_catalog(self):
        with tempfile.TemporaryDirectory() as tmp:
            tree = Path(tmp)
            (tree / "brand").mkdir()
            shutil.copy2(ROOT / "brand" / "build-icons.py", tree / "brand" / "build-icons.py")
            shutil.copy2(ROOT / "brand" / "glyphs.json", tree / "brand" / "glyphs.json")
            catalog = tree / "wrapper-patch" / "app-icon" / "AppIcon.appiconset"
            catalog.mkdir(parents=True)
            (catalog / "Contents.json").write_text('{"images":[]}\n', encoding="utf-8")
            (catalog / "notes.txt").write_text("keep me\n", encoding="utf-8")
            (tree / "jaryo" / "marks").mkdir(parents=True)
            env = os.environ.copy()
            env["PATH"] = "/usr/bin:/bin"
            result = subprocess.run(
                [sys.executable, "-B", str(tree / "brand" / "build-icons.py")],
                cwd=tree,
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertTrue(catalog.is_dir())
            self.assertTrue((catalog / "notes.txt").is_file())
            self.assertEqual((catalog / "notes.txt").read_text(encoding="utf-8"), "keep me\n")


if __name__ == "__main__":
    unittest.main()
