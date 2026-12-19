"""The packagers copy every module the observer imports and every page it serves; reads source text only."""

import ast
import re
import shlex
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent


def resources(script):
    text = (REPO / script).read_text()
    return shlex.split(re.search(r"resources=\((.*?)\)", text, re.DOTALL).group(1))


def rust_freeze_inputs(script):
    """Static rust_inputs plus every flat source the packager glob freezes."""
    text = (REPO / script).read_text()
    match = re.search(r"rust_inputs=\((.*?)\)", text, re.DOTALL)
    if match is None:
        raise AssertionError(f"{script} has no rust_inputs array")
    listed = shlex.split(match.group(1))
    src_dir = REPO / "rust/agiw-orchestrator-mcp/src"
    sources = sorted(
        path.relative_to(REPO).as_posix() for path in src_dir.glob("*.rs") if path.is_file()
    )
    extras = [
        path.name
        for path in src_dir.iterdir()
        if path.is_file() and not path.name.startswith(".") and path.suffix != ".rs"
    ]
    if not sources or extras:
        raise AssertionError("orchestrator src must be a flat directory of .rs files")
    if '"$project_dir"/rust/agiw-orchestrator-mcp/src/*.rs' not in text:
        raise AssertionError(f"{script} does not glob orchestrator sources")
    if 'rust_inputs+=("${src#"$project_dir"/}")' not in text:
        raise AssertionError(f"{script} does not append relative src files")
    return listed + sources, text


def windows_root_resources(text):
    """Read the explicit root copy inventory, not filenames quoted elsewhere.

    The installer uses a literal foreach list feeding the root Join-Path pair.
    This is a source contract check, not a claim to execute PowerShell.
    """
    code = re.sub(r"(?ms)<#.*?#>", "", text)
    code = re.sub(r"(?m)^\s*#.*$", "", code)
    pattern = (
        r"foreach\s*\(\$file\s+in\s+((?:'(?:[^']|'')*'\s*,?\s*)+)\)\s*\{"
        r"\s*\$files\.Add\(@\(\(Join-Path\s+\$repo\s+\$file\),\s*\$file\)\)\s*\}"
    )
    matches = re.findall(pattern, code)
    if len(matches) != 1:
        raise AssertionError("expected one literal root resource copy loop")
    return [name.replace("''", "'") for name in re.findall(r"'((?:[^']|'')*)'", matches[0])]


def local_imports(module):
    """Repository modules reachable from ``module`` through import statements."""
    seen, pending = set(), [module]
    while pending:
        name = pending.pop()
        if name in seen or not (REPO / f"{name}.py").is_file():
            continue
        seen.add(name)
        for node in ast.walk(ast.parse((REPO / f"{name}.py").read_text())):
            if isinstance(node, ast.Import):
                pending.extend(alias.name.split(".")[0] for alias in node.names)
            elif isinstance(node, ast.ImportFrom) and node.module and node.level == 0:
                pending.append(node.module.split(".")[0])
    return seen


def served_assets():
    for node in ast.parse((REPO / "server.py").read_text()).body:
        if isinstance(node, ast.Assign) and any(getattr(t, "id", None) == "ASSETS" for t in node.targets):
            return [f"web/{name}" for name, _ in ast.literal_eval(node.value).values()]
    raise AssertionError("server.py has no ASSETS table")


class PackageResourceTests(unittest.TestCase):
    def test_eci_runtime_data_is_packaged(self):
        for script in ("build.sh", "package-release.sh"):
            for name in (
                "eci_tuning_catalog.json",
                "eci_tuning_routes.json",
                "eci_tuning.schema.json",
                "eci_fast_check.py",
                "eci_fast_check.schema.json",
            ):
                self.assertIn(name, resources(script))

    def test_windows_installer_retains_fast_check_dependency_and_schema(self):
        text = (REPO / "windows/install.ps1").read_text()
        for name in ("eci_fast_check.py", "eci_fast_check.schema.json"):
            self.assertIn(name, windows_root_resources(text))

    def test_windows_resource_contract_ignores_names_only_in_comments(self):
        text = (REPO / "windows/install.ps1").read_text()
        for name in ("eci_fast_check.py", "eci_fast_check.schema.json"):
            text = text.replace("'" + name + "', ", "")
            text += "\n# '" + name + "' is only a comment\n"
        names = windows_root_resources(text)
        self.assertNotIn("eci_fast_check.py", names)
        self.assertNotIn("eci_fast_check.schema.json", names)
        self.assertIn("eci_tuning.py", names)

    def test_both_packagers_copy_the_same_resources(self):
        self.assertEqual(sorted(resources("build.sh")), sorted(resources("package-release.sh")))

    def test_mem_guard_siblings_are_packaged(self):
        expected = {
            "mem_guard.py",
            "mem_guard_common.py",
            "mem_guard_consumers.py",
            "mem_guard_events.py",
            "mem_guard_policy.py",
            "mem_guard_probes.py",
        }
        for script in ("build.sh", "package-release.sh"):
            self.assertEqual(expected - set(resources(script)), set(), script)

    def test_every_observer_import_is_packaged(self):
        modules = local_imports("server")
        self.assertIn("inference_collect", modules)
        for script in ("build.sh", "package-release.sh"):
            missing = sorted(f"{name}.py" for name in modules if f"{name}.py" not in resources(script))
            self.assertEqual(missing, [], script)

    def test_every_served_page_is_packaged(self):
        for script in ("build.sh", "package-release.sh"):
            missing = sorted(set(served_assets()) - set(resources(script)))
            self.assertEqual(missing, [], script)

    def test_rust_mcp_inputs_are_frozen_outside_resources(self):
        required = {
            "rust/agiw-orchestrator-mcp/Cargo.toml",
            "rust/agiw-orchestrator-mcp/Cargo.lock",
            "rust/agiw-orchestrator-mcp/.cargo/config.toml",
            "preview-pilot/fleet-workers.json",
        }
        for script in ("build.sh", "package-release.sh"):
            frozen, text = rust_freeze_inputs(script)
            packaged = set(resources(script))
            self.assertTrue(required <= set(frozen), script)
            sources = [name for name in frozen if name.startswith("rust/agiw-orchestrator-mcp/src/")]
            self.assertTrue(sources, script)
            self.assertIn("preview-pilot/fleet-workers.json", frozen)
            self.assertEqual(set(frozen) & packaged, set(), script)
            self.assertNotIn("preview-pilot/fleet-workers.json", packaged)
            if script == "build.sh":
                self.assertIn('"${rust_inputs[@]}" vendor/nisi <<\'PYFREEZE\'', text)
            else:
                self.assertIn('"${rust_inputs[@]}" vendor/nisi)', text.split("build_inputs=", 1)[1])
                self.assertIn('"${build_inputs[@]}"', text)


if __name__ == "__main__":
    unittest.main()
