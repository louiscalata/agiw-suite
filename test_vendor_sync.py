"""Check the vendored Nisi tree from a source checkout."""

import io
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


def local_archive(directory, script):
    manifest = script["check"](VENDOR)
    archive = directory / "nisi.tgz"
    with tarfile.open(archive, "w:gz") as bundle:
        bundle.add(VENDOR / "package", arcname="package")
    data = archive.read_bytes()
    manifest.update(archive_bytes=len(data), archive_sha256=script["digest"](data))
    archive.with_name("manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    return archive, manifest


class VendorSyncTests(unittest.TestCase):
    def test_rejects_compressed_archive_that_expands_past_limit(self):
        script = runpy.run_path(str(ROOT / "scripts/vendor-sync.py"))
        with tempfile.TemporaryDirectory() as directory:
            archive_path = Path(directory) / "expanded.tgz"
            with tarfile.open(archive_path, "w:gz") as archive:
                member_size = script["MAX_EXTRACTED_BYTES"] // 2 + 1
                for name in ("first.bin", "second.bin"):
                    info = tarfile.TarInfo(f"package/{name}")
                    info.size = member_size
                    archive.addfile(info, io.BytesIO(b"x" * member_size))
            archive_data = archive_path.read_bytes()
            stage = Path(directory) / "stage"
            stage.mkdir()
            manifest = {
                "archive_bytes": len(archive_data),
                "archive_sha256": script["digest"](archive_data),
                "files": {"first.bin": "0" * 64, "second.bin": "1" * 64},
            }
            self.assertLess(len(archive_data), 1024 * 1024)
            with self.assertRaisesRegex(ValueError, "Extracted package exceeds"):
                script["unpack"](archive_data, stage, manifest)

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
        self.check_publication_failure(collision_on=None)

    def test_publication_collision_retains_both_directories(self):
        self.check_publication_failure(collision_on="next")

    def test_rollback_collision_retains_both_directories(self):
        self.check_publication_failure(collision_on="previous")

    def check_publication_failure(self, *, collision_on):
        script = runpy.run_path(str(ROOT / "scripts/vendor-sync.py"))
        sync = script["sync"]

        with tempfile.TemporaryDirectory() as directory:
            dest = Path(directory) / "nisi"
            work = dest.with_suffix(".sync")
            archive, manifest = local_archive(dest.parent, script)
            tag = "v" + manifest["version"]
            sync(tag, dest, archive)
            if os.name == "posix":
                self.assertTrue((dest / "package/bin/nisi.mjs").stat().st_mode & stat.S_IXUSR)

            def interrupt_move(source, target):
                if source.name == collision_on:
                    target.mkdir()
                elif source == work / "next":
                    raise KeyboardInterrupt
                script["rename_no_replace"](source, target)

            with patch.dict(sync.__globals__, rename_no_replace=interrupt_move):
                with self.assertRaises(FileExistsError if collision_on else KeyboardInterrupt):
                    sync(tag, dest, archive)
            if collision_on:
                self.assertEqual(script["check"](work / "previous"), manifest)
                self.assertEqual(list(dest.iterdir()), [])
            else:
                self.assertEqual(script["check"](dest), manifest)
                self.assertFalse(work.exists())

    def test_sync_preserves_nested_files_written_during_staging(self):
        script = runpy.run_path(str(ROOT / "scripts/vendor-sync.py"))
        sync = script["sync"]

        with tempfile.TemporaryDirectory() as directory:
            dest = Path(directory) / "nisi"
            archive, manifest = local_archive(dest.parent, script)
            tag = "v" + manifest["version"]
            sync(tag, dest, archive)

            for relative, error in (
                ("bin/extra.mjs", "Package entries differ"),
                ("bin/nisi.mjs", "changed during staging"),
            ):
                with self.subTest(relative=relative):
                    entry = dest / "package" / relative
                    original = entry.read_bytes() if entry.exists() else None

                    def edit_before_backup(source, target, entry=entry):
                        if source == dest:
                            entry.write_bytes(b"written during staging")
                        script["rename_no_replace"](source, target)

                    with patch.dict(sync.__globals__, rename_no_replace=edit_before_backup):
                        with self.assertRaisesRegex(ValueError, error):
                            sync(tag, dest, archive)
                    self.assertEqual(entry.read_bytes(), b"written during staging")
                    self.assertFalse(dest.with_suffix(".sync").exists())
                    if original is None:
                        entry.unlink()
                    else:
                        entry.write_bytes(original)
                    self.assertEqual(script["check"](dest), manifest)

    @unittest.skipUnless(os.name == "posix", "POSIX rename with an open file")
    def test_sync_retains_write_during_backup_scan(self):
        script = runpy.run_path(str(ROOT / "scripts/vendor-sync.py"))
        sync = script["sync"]

        with tempfile.TemporaryDirectory() as directory:
            dest = Path(directory) / "nisi"
            archive, manifest = local_archive(dest.parent, script)
            tag = "v" + manifest["version"]
            sync(tag, dest, archive)
            relative = "package/bin/nisi.mjs"
            previous = dest.with_suffix(".sync") / "previous" / relative
            original = (dest / relative).read_bytes()
            written = b"written during backup scan"

            with (dest / relative).open("ab", buffering=0) as writer:

                def hash_with_concurrent_write(data):
                    hash_ = script["digest"](data)
                    if data == original and previous.exists():
                        writer.write(written)
                    return hash_

                with patch.dict(sync.__globals__, digest=hash_with_concurrent_write):
                    sync(tag, dest, archive)
            self.assertEqual(script["check"](dest), manifest)
            self.assertEqual(previous.read_bytes(), original + written)
