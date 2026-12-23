import hashlib
import json
import unittest
from pathlib import Path


class NisiDocsTests(unittest.TestCase):
    def test_vendor_sync_guide_matches_the_script_and_pin(self):
        root = Path(__file__).resolve().parent
        digest = hashlib.sha256((root / "scripts" / "vendor-sync.py").read_bytes()).hexdigest()
        version = json.loads((root / "vendor" / "nisi" / "manifest.json").read_text(encoding="utf-8"))["version"]
        guide = (root / "scripts" / "NISI_SYNC.md").read_text(encoding="utf-8")
        self.assertIn(digest, guide)
        self.assertIn(f"--tag v{version}", guide)
        self.assertNotIn("012f80e37f15416c0a9150b1ef2daf8636234947dc61089f767998586ea361b7", guide)
        self.assertNotIn("3ab6f9671dd2760994e3d2ed9dd5df475fb3e1cc", guide)

    def test_agents_verify_version_matches_manifest(self):
        root = Path(__file__).resolve().parent
        manifest_path = root / "vendor" / "nisi" / "manifest.json"
        version = json.loads(manifest_path.read_text(encoding="utf-8"))["version"]
        self.assertIn(
            f"Nisi verify prints `PASS` and `{version}`.",
            (root / "AGENTS.md").read_text(encoding="utf-8"),
        )
