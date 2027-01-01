"""SHA256SUMS.txt matches the 1.0.0 line format."""

import hashlib
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from scripts import make_sha256sums

ROOT = Path(__file__).resolve().parent
SCRIPT = ROOT / "scripts" / "make_sha256sums.py"


class Sha256SumsTest(unittest.TestCase):
    def test_late_manifest_is_preserved(self):
        with tempfile.TemporaryDirectory() as temp:
            folder = Path(temp)
            target = folder / make_sha256sums.SUM_NAME
            (folder / "file").write_bytes(b"data")
            original = hashlib.sha256

            def late_manifest(*args):
                target.write_bytes(b"keep")
                return original(*args)

            with patch.object(hashlib, "sha256", late_manifest):
                with self.assertRaisesRegex(SystemExit, "refusing to replace"):
                    make_sha256sums.write_sums(folder)
            self.assertEqual(target.read_bytes(), b"keep")
            self.assertEqual(sorted(os.listdir(folder)), [target.name, "file"])

    def test_directory_swap_during_hash_does_not_redirect_publication(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            folder = root / "release"
            moved = root / "moved"
            other = root / "other"
            folder.mkdir()
            other.mkdir()
            (folder / "file").write_bytes(b"data")
            original = hashlib.sha256

            def swap(*args):
                folder.rename(moved)
                folder.symlink_to(other)
                return original(*args)

            with patch.object(hashlib, "sha256", swap):
                with self.assertRaisesRegex(SystemExit, "Checksum directory changed"):
                    make_sha256sums.write_sums(folder)
            self.assertEqual(os.listdir(other), [])
            self.assertEqual(os.listdir(moved), ["file"])

    def test_replaced_temporary_file_is_left_alone(self):
        with tempfile.TemporaryDirectory() as temp:
            folder = Path(temp)
            sentinel = folder / "sentinel"
            sentinel.write_bytes(b"keep")
            sentinel.chmod(0o600)
            chmod, fchmod = os.chmod, os.fchmod

            def swap(file, mode, **kwargs):
                staged = next(folder.glob(".SHA256SUMS.txt.*.tmp"))
                staged.unlink()
                staged.symlink_to(sentinel)
                return (fchmod if isinstance(file, int) else chmod)(file, mode, **kwargs)

            with patch.object(os, "chmod", swap), patch.object(os, "fchmod", swap):
                with self.assertRaisesRegex(SystemExit, "Temporary checksum file changed"):
                    make_sha256sums.write_sums(folder)
            self.assertEqual(sentinel.stat().st_mode & 0o777, 0o600)
            self.assertEqual(next(folder.glob(".SHA256SUMS.txt.*.tmp")).readlink(), sentinel)
            self.assertFalse((folder / make_sha256sums.SUM_NAME).exists())

    def test_canonical_link_is_preserved(self):
        with tempfile.TemporaryDirectory() as temp:
            folder = Path(temp)
            target = folder / make_sha256sums.SUM_NAME
            target.symlink_to("absent")
            with self.assertRaisesRegex(SystemExit, "refusing to replace"):
                make_sha256sums.write_sums(folder)
            self.assertTrue(target.is_symlink())

    def test_write_and_check_round_trip(self):
        with tempfile.TemporaryDirectory() as temp:
            folder = Path(temp)
            (folder / "AGIW-example.zip").write_bytes(b"zip-bytes")
            (folder / "notes.txt").write_bytes(b"notes")
            write = subprocess.run([sys.executable, "-B", str(SCRIPT), str(folder)], capture_output=True, text=True)
            self.assertEqual(write.returncode, 0, write.stderr)
            sums = (folder / "SHA256SUMS.txt").read_text(encoding="utf-8")
            lines = sums.splitlines()
            self.assertEqual(len(lines), 2)
            self.assertTrue(sums.endswith("\n"))
            names = []
            for line in lines:
                self.assertEqual(line[64:66], "  ")
                digest, name = line[:64], line[66:]
                self.assertTrue(all(char in "0123456789abcdef" for char in digest))
                self.assertEqual(digest, hashlib.sha256((folder / name).read_bytes()).hexdigest())
                names.append(name)
            self.assertEqual(names, ["AGIW-example.zip", "notes.txt"])
            check = subprocess.run(
                [sys.executable, "-B", str(SCRIPT), "--check", str(folder)], capture_output=True, text=True
            )
            self.assertEqual(check.returncode, 0, check.stderr)
            (folder / "notes.txt").write_bytes(b"changed")
            failed = subprocess.run(
                [sys.executable, "-B", str(SCRIPT), "--check", str(folder)], capture_output=True, text=True
            )
            self.assertEqual(failed.returncode, 1)
            self.assertIn("checksum mismatch: notes.txt", failed.stderr)

    @unittest.skipIf(os.name == "nt", "Windows disallows control characters in file names")
    def test_line_breaks_are_rejected_before_staging(self):
        with tempfile.TemporaryDirectory() as temp:
            folder = Path(temp)
            target = folder / make_sha256sums.SUM_NAME
            target.write_bytes(b"original")
            for separator in "\n\r\v\f\x1c\x1d\x1e\x85\u2028\u2029":
                with self.subTest(separator=separator):
                    path = folder / f"part1{separator}part2"
                    path.write_bytes(b"data")
                    with patch("tempfile.NamedTemporaryFile", wraps=tempfile.NamedTemporaryFile) as stage:
                        with self.assertRaisesRegex(SystemExit, "line break"):
                            make_sha256sums.main([temp])
                        stage.assert_not_called()
                    self.assertEqual(target.read_bytes(), b"original")
                    path.unlink()

    def test_v1_0_0_line_shape(self):
        with tempfile.TemporaryDirectory() as temp:
            folder = Path(temp)
            name = "AGIW-Inference-Monitor-1.0.0-7-arm64.zip"
            (folder / name).write_bytes(b"zip-bytes")
            write = subprocess.run([sys.executable, "-B", str(SCRIPT), str(folder)], capture_output=True, text=True)
            self.assertEqual(write.returncode, 0, write.stderr)
            line = (folder / "SHA256SUMS.txt").read_text(encoding="utf-8")
            body = line.splitlines()[0]
            digest, filename = body[:64], body[66:]
            self.assertEqual(len(digest), 64)
            self.assertTrue(all(char in "0123456789abcdef" for char in digest))
            self.assertEqual(body[64:66], "  ")
            self.assertEqual(filename, name)
            self.assertTrue(line.endswith(".zip\n"))

    def test_case_folded_sums_name_is_not_replaced(self):
        with tempfile.TemporaryDirectory() as temp:
            folder = Path(temp)
            original = folder / "sha256sums.txt"
            original.write_text("user-data", encoding="utf-8")
            (folder / "notes.txt").write_bytes(b"notes")
            write = subprocess.run([sys.executable, "-B", str(SCRIPT), str(folder)], capture_output=True, text=True)
            target = folder / "SHA256SUMS.txt"
            if original.exists() and target.exists() and original.samefile(target):
                self.assertNotEqual(write.returncode, 0, write.stdout)
                self.assertEqual(original.read_text(encoding="utf-8"), "user-data")
                self.assertIn("sha256sums.txt", write.stderr)
            else:
                self.assertEqual(write.returncode, 0, write.stderr)
                self.assertEqual(original.read_text(encoding="utf-8"), "user-data")
                self.assertIn("sha256sums.txt", target.read_text(encoding="utf-8"))

    def test_dangling_case_folded_symlink_is_not_replaced(self):
        with tempfile.TemporaryDirectory() as temp:
            folder = Path(temp)
            link = folder / "sha256sums.txt"
            link.symlink_to("missing-target")
            (folder / "notes.txt").write_bytes(b"notes")
            try:
                target = folder / "SHA256SUMS.txt"
                same = link.lstat().st_ino == target.lstat().st_ino and link.lstat().st_dev == target.lstat().st_dev
            except OSError:
                same = False
            write = subprocess.run(
                [sys.executable, "-B", str(SCRIPT), str(folder)],
                capture_output=True,
                text=True,
                stdin=subprocess.DEVNULL,
            )
            self.assertTrue(link.is_symlink())
            self.assertEqual(link.readlink(), Path("missing-target"))
            if same:
                self.assertNotEqual(write.returncode, 0, write.stdout + write.stderr)
                self.assertIn("sha256sums.txt", write.stderr)
                self.assertFalse((folder / "SHA256SUMS.txt").is_file())
            else:
                self.assertEqual(write.returncode, 0, write.stderr)
                self.assertTrue((folder / "SHA256SUMS.txt").is_file())
                self.assertFalse((folder / "SHA256SUMS.txt").is_symlink())

    def test_case_variant_hard_link_is_checksummed(self):
        folder = _case_sensitive_directory()
        if folder is None:
            self.skipTest("this disk ignores letter case")
        try:
            canonical = folder / "SHA256SUMS.txt"
            canonical.write_bytes(b"old-sums\n")
            link = folder / "sha256sums.txt"
            os.link(canonical, link)
            (folder / "notes.txt").write_bytes(b"notes")
            write = subprocess.run(
                [sys.executable, "-B", str(SCRIPT), str(folder)],
                capture_output=True,
                text=True,
                stdin=subprocess.DEVNULL,
            )
            self.assertEqual(write.returncode, 0, write.stderr)
            self.assertIn("sha256sums.txt", canonical.read_text(encoding="utf-8"))
            self.assertIn("notes.txt", canonical.read_text(encoding="utf-8"))
            self.assertEqual(link.read_bytes(), b"old-sums\n")
            check = subprocess.run(
                [sys.executable, "-B", str(SCRIPT), "--check", str(folder)],
                capture_output=True,
                text=True,
                stdin=subprocess.DEVNULL,
            )
            self.assertEqual(check.returncode, 0, check.stderr)
        finally:
            shutil.rmtree(folder, ignore_errors=True)


def _case_sensitive_directory():
    """A real directory that can hold both letter-cases, or None on a folding volume."""
    folder = Path(tempfile.mkdtemp())
    (folder / "Case").write_text("A", encoding="utf-8")
    (folder / "case").write_text("B", encoding="utf-8")
    distinct = (folder / "Case").read_text(encoding="utf-8") == "A" and (folder / "case").read_text(
        encoding="utf-8"
    ) == "B"
    if not distinct:
        shutil.rmtree(folder, ignore_errors=True)
        return None
    (folder / "Case").unlink()
    (folder / "case").unlink()
    return folder
