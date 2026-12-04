"""The vendored Nisi pin fails when it is behind the latest release."""

import hashlib
import io
import json
import re
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch

import bundle_nisi
import nisi_release_pin as pin

ROOT = Path(__file__).resolve().parent
MANIFEST = ROOT / "vendor" / "nisi" / "manifest.json"
WORKFLOW = ROOT / ".github" / "workflows" / "nisi-release-pin.yml"
OLDER = "a" * 64
NEWER = "b" * 64


def release_bytes(version, owner="example"):
    return json.dumps(
        {
            "source_url": f"https://github.com/{owner}/nisi/releases/tag/v{version}",
            "version": version,
        },
        sort_keys=True,
    ).encode()


class NisiReleasePinTests(unittest.TestCase):
    def test_matching_version_and_manifest_sha256_is_current(self):
        current = pin.NisiPin("0.3.3", OLDER)
        self.assertIsNone(pin.compare_nisi_pin(current, current, "example/nisi"))

    def test_older_pin_is_behind_and_names_both_versions_and_hashes(self):
        cases = (("0.3.3", "0.3.4"), ("0.3.9", "0.3.10"), ("0.9.0", "0.10.0"), ("1.2.3", "2.0.0"))
        for pinned_version, latest_version in cases:
            with self.subTest(pinned=pinned_version, latest=latest_version):
                with self.assertRaises(pin.NisiPinError) as caught:
                    pin.compare_nisi_pin(
                        pin.NisiPin(pinned_version, OLDER),
                        pin.NisiPin(latest_version, NEWER),
                        "example/nisi",
                    )
                message = str(caught.exception)
                self.assertEqual(caught.exception.relation, "behind")
                self.assertIn("behind", message)
                self.assertIn(pinned_version, message)
                self.assertIn(latest_version, message)
                self.assertIn(OLDER, message)
                self.assertIn(NEWER, message)
                self.assertIn("example/nisi", message)
                self.assertIn("bundle_nisi.py", message)

    def test_same_version_with_a_different_manifest_sha256_is_not_called_behind(self):
        with self.assertRaises(pin.NisiPinError) as caught:
            pin.compare_nisi_pin(pin.NisiPin("0.3.3", OLDER), pin.NisiPin("0.3.3", NEWER), "example/nisi")
        self.assertEqual(caught.exception.relation, "mismatch")
        message = str(caught.exception)
        self.assertNotIn("behind", message)
        self.assertIn(OLDER, message)
        self.assertIn(NEWER, message)
        self.assertIn("0.3.3", message)

    def test_newer_pin_is_not_called_behind(self):
        with self.assertRaises(pin.NisiPinError) as caught:
            pin.compare_nisi_pin(pin.NisiPin("0.4.0", NEWER), pin.NisiPin("0.3.3", OLDER), "example/nisi")
        self.assertEqual(caught.exception.relation, "ahead")
        self.assertNotIn("behind", str(caught.exception))

    def test_version_and_manifest_sha256_must_be_canonical(self):
        for version, digest in (("0.3.03", OLDER), ("0.3", OLDER), ("v0.3.3", OLDER), ("0.3.3", OLDER.upper())):
            with self.subTest(version=version, digest=digest[:8]):
                with self.assertRaises(ValueError):
                    pin.NisiPin(version, digest)

    def test_manifest_bytes_pin_uses_the_exact_sha256_and_version(self):
        body = release_bytes("1.2.3")
        parsed = pin.pin_from_manifest_bytes(body)
        self.assertEqual(parsed, pin.NisiPin("1.2.3", hashlib.sha256(body).hexdigest()))
        self.assertEqual(pin.upstream_from_manifest(body), "example/nisi")

    def test_vendored_pin_requires_the_bundle_nisi_constant(self):
        body = release_bytes("1.2.3")
        digest = hashlib.sha256(body).hexdigest()
        self.assertEqual(pin.vendored_pin(digest, body), pin.NisiPin("1.2.3", digest))
        with self.assertRaises(ValueError) as caught:
            pin.vendored_pin(OLDER, body)
        message = str(caught.exception)
        self.assertIn("MANIFEST_SHA256", message)
        self.assertIn("bundle_nisi.py", message)
        self.assertIn(digest, message)
        self.assertIn(OLDER, message)

    def test_duplicate_manifest_version_is_refused(self):
        with self.assertRaises(ValueError):
            pin.pin_from_manifest_bytes(b'{"version": "0.3.3", "version": "9.0.0"}')

    def test_checked_in_pin_matches_the_vendored_manifest(self):
        body = MANIFEST.read_bytes()
        parsed = pin.vendored_pin(bundle_nisi.MANIFEST_SHA256, body)
        manifest = json.loads(body)
        self.assertEqual(parsed.version, manifest["version"])
        self.assertEqual(parsed.manifest_sha256, bundle_nisi.MANIFEST_SHA256)
        upstream = pin.upstream_from_manifest(body)
        self.assertTrue(upstream.endswith("/nisi"))
        self.assertIsNone(pin.compare_nisi_pin(parsed, pin.NisiPin(parsed.version, parsed.manifest_sha256), upstream))

    def test_cli_fails_with_the_behind_message(self):
        stderr = io.StringIO()
        with patch.object(pin, "_fetch_latest_release_pin", return_value=pin.NisiPin("9.9.9", NEWER)):
            with redirect_stderr(stderr):
                code = pin.main([])
        message = stderr.getvalue()
        self.assertEqual(code, 1)
        self.assertIn("behind", message)
        self.assertIn("9.9.9", message)
        self.assertIn(NEWER, message)
        self.assertIn(bundle_nisi.MANIFEST_SHA256, message)

    def test_cli_passes_when_the_release_matches_the_pin(self):
        body = MANIFEST.read_bytes()
        current = pin.vendored_pin(bundle_nisi.MANIFEST_SHA256, body)
        stdout = io.StringIO()
        with patch.object(pin, "_fetch_latest_release_pin", return_value=current):
            with redirect_stdout(stdout):
                code = pin.main([])
        self.assertEqual(code, 0, stdout.getvalue())
        self.assertIn(current.version, stdout.getvalue())
        self.assertIn(current.manifest_sha256, stdout.getvalue())

    def test_workflow_is_a_weekly_read_only_dispatch(self):
        text = WORKFLOW.read_text(encoding="utf-8")
        self.assertIn("workflow_dispatch:", text)
        cron = re.search(r'cron:\s*"([^"]+)"', text)
        self.assertIsNotNone(cron)
        fields = cron.group(1).split()
        self.assertEqual(len(fields), 5)
        self.assertEqual(fields[2], "*")
        self.assertEqual(fields[3], "*")
        self.assertNotEqual(fields[4], "*")
        self.assertIn("contents: read", text)
        self.assertNotIn("secrets.", text)
        self.assertNotRegex(text, r":\s*write\b")
        self.assertRegex(text, r"actions/checkout@[0-9a-f]{40} # v7\.0\.1\n")
        self.assertRegex(text, r"actions/setup-python@[0-9a-f]{40} # v7\.0\.0\n")
        self.assertIn("persist-credentials: false", text)
        self.assertIn("python3 -B nisi_release_pin.py", text)


if __name__ == "__main__":
    unittest.main()
