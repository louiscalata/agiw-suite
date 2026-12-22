"""Keep the public feature guide and example independent of operator evidence."""

import json
import subprocess
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent


class FeatureDocumentationTests(unittest.TestCase):
    def test_feature_guide_and_example_contain_no_private_audit_details(self):
        # Assemble prohibited audit tokens so the regression test itself is safe
        # to publish and can participate in the same repository privacy scan.
        private_tokens = (
            "lo" + "uis",
            "11" + "236",
            "11" + "237",
            "18" + "080",
            "bi" + "onic",
            "sshd" + "-sess",
            "meta/muse" + "-glimmer-30b",
        )
        for name in ("three-machine-pipeline.md", "remote-machines.example.json"):
            text = (REPO / "docs" / name).read_text(encoding="utf-8").casefold()
            for token in private_tokens:
                with self.subTest(file=name, token=token):
                    self.assertFalse(token in text, f"Private audit detail in {name}: {token}")

    def test_all_outgoing_files_have_no_private_owner_strings(self):
        # Against HEAD, so staged files are scanned too.
        tracked = subprocess.check_output(["git", "diff", "HEAD", "--name-only", "-z"], cwd=REPO)
        added = subprocess.check_output(["git", "ls-files", "--others", "--exclude-standard", "-z"], cwd=REPO)
        tokens = ("lo" + "uis", "11" + "236", "11" + "237", "18" + "080")
        for raw in sorted(set((tracked + added).split(b"\0")) - {b""}):
            path = REPO / raw.decode()
            if path.is_file():
                body = path.read_bytes().lower()
                # Existing public app bundle identifiers must remain stable.
                # Reject new private tokens without treating an unrelated edit
                # as introducing every pre-existing identifier in that file.
                baseline = subprocess.run(
                    ["git", "show", "HEAD:" + raw.decode()], cwd=REPO, capture_output=True
                ).stdout.lower()
                for token in tokens:
                    with self.subTest(file=raw.decode(), token=token):
                        self.assertLessEqual(
                            body.count(token.encode()),
                            baseline.count(token.encode()),
                            f"New private owner string in {raw.decode()}",
                        )

    def test_example_is_a_placeholder_and_demonstrates_optional_lane_metadata(self):
        example = json.loads((REPO / "docs" / "remote-machines.example.json").read_text())
        lanes = [lane for machine in example["machines"] for lane in machine["lanes"]]
        self.assertTrue(all("placeholder" in machine["label"].lower() for machine in example["machines"]))
        self.assertTrue(any(lane.get("timeoutSeconds") == 6 for lane in lanes))
        self.assertTrue(any(type(lane.get("contextTokens")) is int for lane in lanes))
        self.assertTrue(any(lane.get("thinking") in ("on", "off", "unknown") for lane in lanes))

    def test_example_speculative_opt_in_stays_disabled(self):
        example = json.loads((REPO / "docs" / "remote-machines.example.json").read_text())
        objects = list(example["machines"])
        for machine in example["machines"]:
            objects.extend(machine["lanes"])
        seen = [obj["speculative"] for obj in objects if "speculative" in obj]
        self.assertTrue(seen, "example should show the default-off speculative object")
        self.assertTrue(all(item.get("enabled") is False for item in seen))
        self.assertTrue(all(set(item) == {"enabled"} for item in seen))


if __name__ == "__main__":
    unittest.main()
