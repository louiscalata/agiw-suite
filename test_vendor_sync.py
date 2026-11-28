"""Check the vendored Nisi tree from a source checkout."""

import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch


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

    def test_interrupted_publication_restores_the_bundle(self):
        root = Path(__file__).resolve().parent
        vendor = root / "vendor/nisi"
        script = runpy.run_path(str(root / "scripts/vendor-sync.py"))
        manifest = script["check"](vendor)
        sync = script["sync"]
        rename = Path.rename

        def interrupt_publication(path, target):
            if path.name == "next":
                raise KeyboardInterrupt
            return rename(path, target)

        def stage_package(_data, stage, _manifest):
            shutil.copytree(vendor / "package", stage / "package")

        with tempfile.TemporaryDirectory() as directory:
            dest = Path(directory) / "nisi"
            shutil.copytree(vendor, dest)
            with (
                patch.dict(sync.__globals__, {"unpack": stage_package}),
                patch.object(Path, "rename", interrupt_publication),
                self.assertRaises(KeyboardInterrupt),
            ):
                sync("v" + manifest["version"], dest, vendor / "manifest.json")
            self.assertEqual(script["check"](dest), manifest)
            self.assertFalse(dest.with_suffix(".sync").exists())
