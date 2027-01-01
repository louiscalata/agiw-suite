"""Icon regeneration must keep the previous catalog when rendering fails."""

from __future__ import annotations

import errno
import os
import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parent


class BuildIconsTests(unittest.TestCase):
    def test_failed_publication_and_interrupted_swap_keep_the_previous_catalog(self):
        main = runpy.run_path(str(ROOT / "brand" / "build-icons.py"))["main"]
        with tempfile.TemporaryDirectory() as tmp:
            tree = Path(tmp)
            (tree / "brand").mkdir()
            (tree / "jaryo/marks").mkdir(parents=True)
            catalog = tree / "wrapper-patch/app-icon/AppIcon.appiconset"
            backup = catalog.with_suffix(".appiconset.previous")
            catalog.mkdir(parents=True)
            old = catalog / "icon_16x16.png"
            old.write_bytes(b"old")
            (catalog / "Contents.json").write_text('{"images":[]}', encoding="utf-8")

            def render(src, out, *args):
                out.parent.mkdir(parents=True, exist_ok=True)
                out.write_bytes(b"new")

            rename = Path.rename

            def fail_publish(src, dest):
                if dest == catalog and src != backup:
                    raise OSError(errno.ENOSPC, "no space")
                return rename(src, dest)

            with (
                patch.dict(main.__globals__, ROOT=tree, BRAND=tree / "brand", render=render),
                patch.object(sys, "argv", ["build-icons.py"]),
            ):
                with patch.object(shutil, "move", side_effect=OSError(errno.ENOSPC, "no space")):
                    with self.assertRaises(OSError):
                        main()
                self.assertEqual(old.read_bytes(), b"old")
                with patch.object(Path, "rename", fail_publish):
                    with self.assertRaises(OSError):
                        main()
                self.assertEqual(old.read_bytes(), b"old")
                catalog.rename(backup)
                with patch.dict(main.__globals__, render=Mock(side_effect=OSError("render failed"))):
                    with self.assertRaises(OSError):
                        main()
                self.assertEqual(old.read_bytes(), b"old")
                self.assertEqual(list(catalog.parent.iterdir()), [catalog])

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
