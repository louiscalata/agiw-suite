"""Check workflow triggers, test commands and action pins."""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent
WORKFLOWS = sorted((ROOT / ".github/workflows").glob("*.yml"))
ACTION_PINS = {
    "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1",
    "actions/setup-python@5fda3b95a4ea91299a34e894583c3862153e4b97 # v7.0.0",
    "actions/setup-node@820762786026740c76f36085b0efc47a31fe5020 # v7.0.0",
    "actions/setup-java@77dd5b2ce225ea11469928ac317850245a74ae78 # v6.2.0",
}


class WorkflowPinTests(unittest.TestCase):
    def test_rust_parity_runs_for_all_main_pushes_and_pull_requests(self):
        workflow = (ROOT / ".github/workflows/rust-orchestrator-mcp.yml").read_text()
        triggers = workflow.split("\non:\n", 1)[1].split("\npermissions:", 1)[0]
        self.assertIn("  push:\n    branches: [main]", triggers)
        self.assertIn("  pull_request:\n", triggers)
        self.assertNotRegex(triggers, r"\bpaths(?:-ignore)?:")

    def test_node_commands_include_offline_nested_tests(self):
        expected = {
            "jaryo/mcp-recovery.test.mjs",
            "jaryo/demo/gpulink.test.mjs",
            "preview-pilot/report-store.test.mjs",
            "wrapper-patch/web-edition/test_adapt_rules.mjs",
            "wrapper-patch/web-edition/test_edition_preferences.mjs",
            "wrapper-patch/web-edition/test_jaryo_admission.mjs",
        }
        for name in ("source-checks.yml", "windows-edition.yml"):
            with self.subTest(workflow=name):
                workflow = (ROOT / ".github/workflows" / name).read_text()
                patterns = re.search(r"node --require \S+ --test ((?:\s*\S+\.mjs)+)", workflow).group(1).split()
                self.assertIn("test_*.mjs", patterns)
                nested = {
                    path.relative_to(ROOT).as_posix()
                    for pattern in patterns
                    for path in ROOT.glob(pattern)
                    if path.parent != ROOT
                }
                self.assertEqual(nested, expected)

    def test_workflows_exist(self):
        self.assertTrue(WORKFLOWS)

    def test_every_action_uses_the_release_commit_and_version_comment(self):
        found = {}
        local = {}
        for workflow in WORKFLOWS:
            for number, line in enumerate(workflow.read_text(encoding="utf-8").splitlines(), 1):
                match = re.fullmatch(r"\s*(?:-\s+)?uses:\s*(.+)", line)
                if match and match.group(1).startswith("./.github/workflows/"):
                    local[f"{workflow.name}:{number}"] = match.group(1)
                elif match:
                    found[f"{workflow.name}:{number}"] = match.group(1)
        self.assertEqual(set(found.values()), ACTION_PINS, found)
        for where, ref in local.items():
            with self.subTest(where=where):
                self.assertIn("\n  workflow_call:\n", (ROOT / ref).read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
