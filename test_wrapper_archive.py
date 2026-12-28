"""The wrapper handoff must include DemoGolden fixtures and must not carry the node binary."""

import hashlib
import importlib.util
import io
import os
import tarfile
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("check_wrapper_archive", ROOT / "scripts" / "check-wrapper-archive.py")
ARCHIVE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ARCHIVE)
FORBIDDEN = ARCHIVE.FORBIDDEN
REQUIRED = ARCHIVE.REQUIRED
check = ARCHIVE.check


def archive_with(paths, texts=None):
    texts = texts or {}
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as tar:
        for path in paths:
            data = texts.get(path, b"ok\n")
            if isinstance(data, str):
                data = data.encode()
            info = tarfile.TarInfo(path)
            info.size = len(data)
            tar.addfile(info, io.BytesIO(data))
    return buffer.getvalue()


class WrapperArchiveTests(unittest.TestCase):
    def test_repeated_unsafe_global_path_is_bounded(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "shared.tgz"
            with tarfile.open(path, "w:gz", pax_headers={"path": "../" + "x" * 65536}) as tar:
                for _ in range(32):
                    tar.addfile(tarfile.TarInfo("note"))
            with self.assertRaisesRegex(tarfile.ReadError, "unsafe member names"):
                check(path)

    def test_the_apply_note_hashes_the_adapter(self):
        patch = ROOT / "wrapper-patch"
        digest = hashlib.sha256((patch / "web-edition" / "jaryo-adapt.mjs").read_bytes()).hexdigest()
        note = (patch / "APPLY.md").read_text(encoding="utf-8")
        self.assertIn(f"`jaryo-adapt.mjs` in this patch is SHA-256 `{digest}`", note)

    def test_missing_demo_idle_is_rejected(self):
        paths = [path for path in REQUIRED if not path.endswith("demo-idle.json")]
        texts = {"scripts/appstore-distribution.sh": "RELEASE_XCODE_BUILD=27A266a\n"}
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "thin.tgz"
            path.write_bytes(archive_with(paths, texts))
            problems = check(path)
        self.assertTrue(any("demo-idle.json" in problem for problem in problems), problems)

    def test_forbidden_node_binary_is_rejected(self):
        texts = {"scripts/appstore-distribution.sh": "RELEASE_XCODE_BUILD=27A266a\n"}
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "heavy.tgz"
            path.write_bytes(archive_with((*REQUIRED, FORBIDDEN[0]), texts))
            problems = check(path)
        self.assertTrue(any("NisiNode" in problem for problem in problems), problems)

    def test_pin_must_stay_27a266a(self):
        texts = {"scripts/appstore-distribution.sh": "RELEASE_XCODE_BUILD=27B52\n"}
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "pin.tgz"
            path.write_bytes(archive_with(REQUIRED, texts))
            problems = check(path)
        self.assertTrue(any("27A266a" in problem for problem in problems), problems)

    def test_dotted_and_parent_names_are_not_the_required_paths(self):
        texts = {f"../{path}": b"ok\n" for path in REQUIRED}
        texts["../scripts/appstore-distribution.sh"] = b"RELEASE_XCODE_BUILD=27A266a\n"
        names = [f"../{path}" for path in REQUIRED]
        names.append("VendorRuntime/./NisiNode")
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "drift.tgz"
            path.write_bytes(archive_with(names, texts))
            problems = check(path)
        self.assertTrue(any(item == "unsafe member name VendorRuntime/./NisiNode" for item in problems), problems)
        self.assertTrue(any(item.startswith("unsafe member name ../") for item in problems), problems)
        self.assertTrue(any(item == f"missing {REQUIRED[0]}" for item in problems), problems)
        self.assertFalse(any(item.startswith("forbidden binary") for item in problems), problems)

    def test_absolute_member_is_not_the_relative_fixture(self):
        names = list(REQUIRED)
        names[0] = "/" + REQUIRED[0]
        texts = {"scripts/appstore-distribution.sh": "RELEASE_XCODE_BUILD=27A266a\n", names[0]: b"{}\n"}
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "absolute.tgz"
            path.write_bytes(archive_with(names, texts))
            problems = check(path)
        self.assertIn(f"missing {REQUIRED[0]}", problems)
        self.assertIn(f"unsafe member name /{REQUIRED[0]}", problems)

    def test_pin_skip_matches_only_when_skip_and_the_pin_share_a_line(self):
        flagged = "RELEASE_XCODE_BUILD=27A266a\n# skip 27A266a on purpose\n"
        either = "27A266a SKIP\nRELEASE_XCODE_BUILD=27A266a\n"
        unrelated = "RELEASE_XCODE_BUILD=27A266a\nNEVER SKIP THE LEGAL FILE\n"
        for script in (flagged, either):
            with tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "skip.tgz"
                path.write_bytes(archive_with(REQUIRED, {"scripts/appstore-distribution.sh": script}))
                problems = check(path)
            self.assertIn("distribution script names a skip for the pin", problems)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "ok.tgz"
            path.write_bytes(archive_with(REQUIRED, {"scripts/appstore-distribution.sh": unrelated}))
            self.assertEqual(check(path), [])

    def test_directory_named_as_a_required_fixture_is_rejected(self):
        texts = {"scripts/appstore-distribution.sh": "RELEASE_XCODE_BUILD=27A266a\n"}
        buffer = io.BytesIO()
        with tarfile.open(fileobj=buffer, mode="w:gz") as tar:
            for path in REQUIRED:
                if path.endswith("demo-idle.json"):
                    info = tarfile.TarInfo(path)
                    info.type = tarfile.DIRTYPE
                    info.mode = 0o755
                    tar.addfile(info)
                    continue
                data = texts.get(path, "ok\n").encode()
                info = tarfile.TarInfo(path)
                info.size = len(data)
                tar.addfile(info, io.BytesIO(data))
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "dir.tgz"
            path.write_bytes(buffer.getvalue())
            problems = check(path)
        self.assertIn(f"missing {REQUIRED[0]}", problems)

    def test_complete_source_archive_passes_when_present(self):
        archive = os.environ.get("AGIW_WRAPPER_ARCHIVE")
        if not archive:
            self.skipTest("AGIW_WRAPPER_ARCHIVE is not set")
        self.assertEqual(check(Path(archive)), [])


if __name__ == "__main__":
    unittest.main()
