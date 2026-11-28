"""Check the vendored Nisi tree from a source checkout."""

import json
import os
import runpy
import stat
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parent
VENDOR = ROOT / "vendor/nisi"


class VendorSyncTests(unittest.TestCase):
    def test_committed_tree_matches_manifest(self):
        result = subprocess.run(
            [sys.executable, "-B", "scripts/vendor-sync.py", "check", "--dest", "vendor/nisi"],
            cwd=ROOT,
            capture_output=True,
            text=True,
            timeout=15,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_interrupted_publication_restores_the_bundle(self):
        self.check_publication_failure(collision=False)

    def test_publication_collision_retains_both_directories(self):
        self.check_publication_failure(collision=True)

    def check_publication_failure(self, *, collision):
        script = runpy.run_path(str(ROOT / "scripts/vendor-sync.py"))
        manifest = script["check"](VENDOR)
        sync = script["sync"]
        rename = Path.rename
        tag = "v" + manifest["version"]

        with tempfile.TemporaryDirectory() as directory:
            dest = Path(directory) / "nisi"
            work = dest.with_suffix(".sync")
            archive = dest.with_suffix(".tgz")
            with tarfile.open(archive, "w:gz") as bundle:
                bundle.add(VENDOR / "package", arcname="package")
            data = archive.read_bytes()
            manifest.update(archive_bytes=len(data), archive_sha256=script["digest"](data))
            archive.with_name("manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
            sync(tag, dest, archive)
            if os.name == "posix":
                self.assertTrue((dest / "package/bin/nisi.mjs").stat().st_mode & stat.S_IXUSR)

            def interrupt_publication(path, target):
                if path == work / "next":
                    if collision:
                        target.mkdir()
                        (target / "other").write_bytes(b"competing destination")
                        return rename(path, target)
                    raise KeyboardInterrupt
                return rename(path, target)

            with patch.object(Path, "rename", interrupt_publication):
                with self.assertRaises(OSError if collision else KeyboardInterrupt):
                    sync(tag, dest, archive)
            if collision:
                self.assertEqual(script["check"](work / "previous"), manifest)
                self.assertEqual((dest / "other").read_bytes(), b"competing destination")
            else:
                self.assertEqual(script["check"](dest), manifest)
                self.assertFalse(work.exists())
