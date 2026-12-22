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
    text = (REPO / script).read_text()
    listed = shlex.split(re.search(r"rust_inputs=\((.*?)\)", text, re.DOTALL).group(1))
    trees = shlex.split(re.search(r"rust_sources=\((.*?)\)", text, re.DOTALL).group(1))
    if sorted(trees) != ["rust/agiw-orchestrator-mcp/src", "rust/agiw-posix-sys/src"]:
        raise AssertionError(f"{script} must freeze both complete source trees")
    sources = []
    for tree in trees:
        paths = sorted(path for path in (REPO / tree).rglob("*") if path.is_file())
        if not paths or any(path.suffix != ".rs" for path in paths if not path.name.startswith(".")):
            raise AssertionError(f"{tree} must contain Rust sources only")
        sources.extend(path.relative_to(REPO).as_posix() for path in paths)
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

    def test_install_instructions_name_the_native_nisi_action(self):
        script = (REPO / "package-release.sh").read_text()
        instructions = script.split('cat > "$stage_dir/INSTALL.txt"', 1)[1].split('cp "$stage_dir/INSTALL.txt"', 1)[0]
        self.assertIn("Open Components", instructions)
        self.assertIn('"Run Nisi self-check"', instructions)
        self.assertNotIn("Browse > Nisi", instructions)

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

    def test_manifest_invocation_passes_each_field_once_in_order(self):
        text = (REPO / "package-release.sh").read_text().replace("\\\n", " ")
        command = text.split("<<'PY'\n", 1)[0].strip().splitlines()[-1]
        self.assertEqual(
            shlex.split(command),
            [
                "/usr/bin/python3",
                "-",
                "$stage_dir/manifest.json",
                "$input_dir",
                "$source_commit",
                "$source_dirty",
                "$script_sha256",
                "$version",
                "$build",
                "$bundle_id",
                "$arch",
                "$xcode_version",
                "$sdk_version",
                "$swiftc_version",
                "$cargo_version",
                "$rustc_version",
                "$mcp_sha256",
                "$dmg_sha256",
                "$install_sha256",
                "$monitor_server",
                "$stage_app",
                "${manifest_inputs[@]}",
            ],
        )
        inputs = re.search(r"manifest_inputs=\((.*?)\)", text, re.DOTALL).group(1)
        self.assertIn("preview-pilot/fleet-workers.json", shlex.split(inputs))
        self.assertIn('"${swift_files[@]#"$input_dir/"}"', inputs)
        self.assertIn("JevKeychain.swift", shlex.split(inputs))
        self.assertIn('diff -qr "$input_dir/monitor-app" "$rechecked_dir/monitor-app"', text)
        self.assertIn('diff -qr "$input_dir/rust" "$rechecked_dir/rust"', text)
        self.assertIn('for resource in "${manifest_inputs[@]}"', text)

    def test_rust_mcp_inputs_are_frozen_outside_resources(self):
        required = {
            "rust/agiw-orchestrator-mcp/Cargo.toml",
            "rust/agiw-orchestrator-mcp/Cargo.lock",
            "rust/agiw-orchestrator-mcp/.cargo/config.toml",
            "rust/agiw-posix-sys/Cargo.toml",
            "rust/agiw-posix-sys/Cargo.lock",
            "preview-pilot/fleet-workers.json",
        }
        for script in ("build.sh", "package-release.sh"):
            frozen, text = rust_freeze_inputs(script)
            packaged = set(resources(script))
            self.assertTrue(required <= set(frozen), script)
            for tree in ("rust/agiw-orchestrator-mcp/src", "rust/agiw-posix-sys/src"):
                sources = [name for name in frozen if name.startswith(tree + "/")]
                self.assertTrue(sources, script)
                self.assertIn(tree + "/lib.rs", sources, script)
            self.assertIn("rust/agiw-orchestrator-mcp/src/eci_tuning/policy.rs", frozen)
            self.assertEqual(len(frozen), len(set(frozen)))
            self.assertNotIn("/tests/", " ".join(frozen))
            self.assertIn("preview-pilot/fleet-workers.json", frozen)
            self.assertEqual(set(frozen) & packaged, set(), script)
            self.assertNotIn("preview-pilot/fleet-workers.json", packaged)
            if script == "build.sh":
                self.assertIn('"${rust_sources[@]}" "${rust_inputs[@]}" vendor/nisi <<\'PYFREEZE\'', text)
            else:
                self.assertIn(
                    '"${rust_sources[@]}" "${rust_inputs[@]}" vendor/nisi)', text.split("build_inputs=", 1)[1]
                )
                self.assertIn('"${build_inputs[@]}"', text)


if __name__ == "__main__":
    unittest.main()
