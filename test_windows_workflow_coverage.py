"""Keep Windows workflow triggers aligned with shipped shared dependencies."""

import ast
import fnmatch
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent


class WindowsWorkflowCoverageTests(unittest.TestCase):
    def test_cli_and_windows_cover_shared_test_inputs(self):
        def matches(path, pattern):
            # GitHub's single star cannot cross a directory boundary.
            if pattern.endswith("/**"):
                return path.startswith(pattern[:-2])
            return path.count("/") == pattern.count("/") and fnmatch.fnmatchcase(path, pattern)

        cli = ["mem_guard*.py", "preview-pilot/*.py", "preview-pilot/fleet-workers.json"]
        windows = [
            "model_control.py",
            "server.py",
            "checks/*.mjs",
            "preview-pilot/*.mjs",
            "preview-pilot/*.json",
            "test_support/*.mjs",
            "test_support/*.cjs",
            "test_support/*.json",
            "vendor/nisi/package/workflow/contracts.mjs",
        ]
        for name, inputs in (("cli.yml", cli), ("windows-edition.yml", windows)):
            workflow = (ROOT / ".github/workflows" / name).read_text()
            filters = re.findall(r"paths: \[(.*?)\]", workflow, re.S)
            self.assertEqual(len(filters), 2)
            needed = {p.relative_to(ROOT).as_posix() for pattern in inputs for p in ROOT.glob(pattern)}
            for event, block in zip(("push", "pull_request"), filters):
                with self.subTest(workflow=name, event=event):
                    patterns = re.findall(r"'([^']+)'", block)
                    missing = {p for p in needed if not any(matches(p, pat) for pat in patterns)}
                    self.assertFalse(missing, sorted(missing))

    def test_windows_workflow_covers_shipped_shared_runtime_files(self):
        installer = (ROOT / "windows/install.ps1").read_text()
        shared = re.search(r"foreach \(\$file in ('usage-format\.mjs'.*?)\) \{", installer).group(1)
        paths = re.findall(r"'([^']+)'", shared)
        runtime = [p for p in paths if p.endswith((".py", ".json", ".mjs"))]
        runtime.append("online_code_repair.py")
        workflow = (ROOT / ".github/workflows/windows-edition.yml").read_text()
        filters = re.findall(r"paths: \[(.*?)\]", workflow, re.S)
        self.assertEqual(len(filters), 2)
        for event, block in zip(("push", "pull_request"), filters):
            patterns = re.findall(r"'([^']+)'", block)
            for path in runtime:
                with self.subTest(event=event, path=path):
                    self.assertTrue(
                        any(fnmatch.fnmatchcase(path, pattern) for pattern in patterns),
                        f"{event} misses shipped dependency {path}",
                    )

    def test_windows_workflow_covers_root_files_the_windows_tests_read(self):
        # Root test modules (and the root modules they import) and test_support fixtures that windows/tests use.
        def root_module(name):
            top = name.split(".")[0]
            shadows = (
                ROOT / "windows" / f"{top}.py",
                ROOT / "windows" / top,
                ROOT / "windows/tests" / f"{top}.py",
                ROOT / "windows/agiw_win" / f"{top}.py",
            )
            path = ROOT / f"{top}.py"
            return path if path.is_file() and not any(shadow.exists() for shadow in shadows) else None

        def parts(node):
            # 'a/b' and ROOT / 'a' / 'b' both name a root-relative path.
            if isinstance(node, ast.Constant) and isinstance(node.value, str):
                return [node.value]
            if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Div):
                left, right = parts(node.left), parts(node.right)
                return left + right if right else []
            return []

        needed, pending = set(), sorted((ROOT / "windows/tests").glob("*.py"))
        while pending:
            source = pending.pop()
            for node in ast.walk(ast.parse(source.read_text(encoding="utf-8"))):
                names = []
                if isinstance(node, ast.Import):
                    names = [alias.name for alias in node.names]
                elif isinstance(node, ast.ImportFrom) and node.module and node.level == 0:
                    names = [node.module]
                for name in names:
                    module = root_module(name)
                    if module is not None and module.name not in needed:
                        needed.add(module.name)
                        pending.append(module)
                if source.parent.name == "tests" and isinstance(node, ast.BinOp):
                    path = "/".join(parts(node))
                    if path.startswith("test_support/") and (ROOT / path).is_file():
                        needed.add(path)
                elif (
                    source.parent.name == "tests"
                    and isinstance(node, ast.Constant)
                    and isinstance(node.value, str)
                    and node.value.startswith("test_support/")
                    and (ROOT / node.value).is_file()
                ):
                    needed.add(node.value)
        self.assertIn("test_eci_fast_check.py", needed)
        self.assertIn("test_support/eci_tuning/results.json", needed)
        workflow = (ROOT / ".github/workflows/windows-edition.yml").read_text()
        filters = re.findall(r"paths: \[(.*?)\]", workflow, re.S)
        self.assertEqual(len(filters), 2)
        for event, block in zip(("push", "pull_request"), filters):
            patterns = re.findall(r"'([^']+)'", block)
            for path in sorted(needed):
                with self.subTest(event=event, path=path):
                    self.assertTrue(
                        any(fnmatch.fnmatchcase(path, pattern) for pattern in patterns),
                        f"{event} misses {path}, which a Windows test reads",
                    )

    def test_pc_runner_workflow_covers_every_windows_and_cli_push_path(self):
        def push_paths(name):
            workflow = (ROOT / ".github/workflows" / name).read_text()
            return re.findall(r"'([^']+)'", re.findall(r"paths: \[(.*?)\]", workflow, re.S)[0])

        pc = set(push_paths("windows-pc.yml"))
        for name in ("windows-edition.yml", "cli.yml"):
            for path in push_paths(name):
                with self.subTest(workflow=name, path=path):
                    self.assertIn(path, pc)
        self.assertIn(".github/workflows/windows-pc.yml", pc)

    def test_only_the_pc_workflow_names_the_pc_runner(self):
        for workflow in sorted((ROOT / ".github/workflows").glob("*.yml")):
            text = workflow.read_text()
            with self.subTest(workflow=workflow.name):
                if workflow.name == "windows-pc.yml":
                    self.assertEqual(text.count("""windows_runner: '["self-hosted","pc-win"]"""), 2)
                    self.assertNotIn("concurrency:", text)
                else:
                    self.assertNotIn("pc-win", text)

    def test_reusable_windows_workflows_cancel_a_stale_pc_run(self):
        for name, group in (("windows-edition.yml", "windows-edition-"), ("cli.yml", "cli-")):
            text = (ROOT / ".github/workflows" / name).read_text()
            with self.subTest(workflow=name):
                self.assertIn("  workflow_call:\n    inputs:\n      windows_runner:\n", text)
                self.assertIn(f"  group: {group}${{{{ github.workflow }}}}-", text)
                self.assertIn(
                    "cancel-in-progress: ${{ github.event_name == 'pull_request' || "
                    "startsWith(inputs.windows_runner, '[') }}",
                    text,
                )


if __name__ == "__main__":
    unittest.main()
