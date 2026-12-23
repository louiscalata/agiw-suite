"""Black-box architecture gates with fake tools; never compile, sign or install."""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import check_app_link

APPLE_DEVELOPMENT = "A" * 40
DEVELOPER_ID = "B" * 40
SELF_SIGNED = "C" * 40
APPLE_DEVELOPMENT_LINE = f'  1) {APPLE_DEVELOPMENT} "Apple Development: Fixture Person (PERSON0001)"'
DEVELOPER_ID_LINE = f'  2) {DEVELOPER_ID} "Developer ID Application: Fixture Person (TEAM000001)"'
SELF_SIGNED_LINE = f'  3) {SELF_SIGNED} "Fixture Local Signing"'
DEVELOPER_ID_LISTING = "\n".join((APPLE_DEVELOPMENT_LINE, DEVELOPER_ID_LINE, "     2 valid identities found"))


@unittest.skipUnless(sys.platform == "darwin", "build entry points require macOS")
class ArchitectureTests(unittest.TestCase):
    def run_script(
        self,
        script,
        architecture="arm64",
        system="Darwin",
        compiled_architecture=None,
        inspect_resources=False,
        identities=None,
        team=None,
        explicit_identity=None,
        expected_sign_calls=None,
        server=None,
        linked_checkout=False,
        home_name="home",
    ):
        repo = Path(__file__).resolve().parent
        with tempfile.TemporaryDirectory(prefix="agiw architecture-test-") as temporary:
            root = Path(temporary)
            tool_dir = root / "tools"
            tool_dir.mkdir()
            calls = root / "calls.jsonl"
            shim = """#!{python}
import json, os, pathlib, sys
name = pathlib.Path(sys.argv[0]).name
args = sys.argv[1:]
with open(os.environ['ARCH_TEST_CALLS'], 'a') as stream:
    stream.write(json.dumps([name, *args]) + '\\n')
if name == 'uname':
    print(os.environ['ARCH_TEST_SYSTEM'] if args == ['-s'] else os.environ['ARCH_TEST_HOST'])
elif name == 'git' and args[:1] == ['-C']:
    if args[2:] == ['rev-parse', 'HEAD']:
        print('0' * 40)
    elif args[2:] != ['status', '--porcelain', '--untracked-files=normal']:
        sys.exit(98)
elif name == 'security' and args == ['find-identity', '-v', '-p', 'codesigning']:
    print(os.environ['ARCH_TEST_IDENTITIES'])
elif name == 'xcode-select':
    print('/fake/Developer')
elif name == 'xcodebuild':
    print('Xcode test\\nBuild version test')
elif name == 'xcrun' and args == ['--sdk', 'macosx', '--show-sdk-version']:
    print('13.0')
elif name == 'xcrun' and args == ['--find', 'swiftc']:
    print('/fake/swiftc')
elif name == 'xcrun' and args == ['swiftc', '--version']:
    print('Apple Swift test')
elif name == 'xcrun' and args[:2] == ['swiftc', '-O']:
    if not os.environ.get('ARCH_TEST_BINARY'):
        sys.exit(97)
    pathlib.Path(args[args.index('-o') + 1]).write_bytes(b'fixture only')
elif name == 'lipo':
    print('arm64' if pathlib.Path(args[-1]).name.startswith('agiw-') else os.environ['ARCH_TEST_BINARY'])
elif name == 'codesign' and os.environ.get('ARCH_TEST_TEAM'):
    if '--sign' in args:
        sys.exit(0)
    if args[:1] == ['-d']:
        print('TeamIdentifier=' + os.environ['ARCH_TEST_TEAM'], file=sys.stderr)
        sys.exit(0)
    sys.exit(99)
elif name == 'codesign' and os.environ.get('ARCH_TEST_RESOURCES'):
    app = next(path for path in pathlib.Path(args[-1]).parents if path.name.endswith('.app'))
    import plistlib
    resources = app / 'Contents' / 'Resources'
    selected = os.environ.get('MONITOR_SERVER') or 'python'
    assert plistlib.loads((app / 'Contents/Info.plist').read_bytes())['AGIWMonitorServer'] == selected
    assert (app / 'Contents/MacOS/agiw-orchestrator').is_file()
    assert (resources / 'pyproject.toml').is_file() == (selected == 'rust')
    for program in ('agiw-monitor', 'agiw-status'):
        assert (resources / 'bin' / program).is_file() == (selected == 'rust')
    source = pathlib.Path(os.environ['ARCH_TEST_RESOURCES'])
    staged = []
    for filename in ('machine_state.py', 'agiw_status.py', 'agiw-status'):
        path = resources / filename
        staged.append([filename, path.is_file() and path.read_bytes() == (source / filename).read_bytes()])
    with open(os.environ['ARCH_TEST_CALLS'], 'a') as stream:
        stream.write(json.dumps(['staged-resources', staged]) + '\\n')
    sys.exit(98)
elif name == 'cargo' and args == ['--version']:
    print('cargo 1.85.0')
elif name == 'rustc' and args == ['--version']:
    print('rustc 1.85.0')
elif name == 'cargo' and args[:1] == ['build']:
    with open(os.environ['ARCH_TEST_CALLS'], 'a') as stream:
        stream.write(json.dumps(['remaps', os.environ.get('CARGO_ENCODED_RUSTFLAGS'), os.environ['HOME']]) + '\\n')
    target_dir = os.environ.get('CARGO_TARGET_DIR')
    if not target_dir or '--target' not in args:
        sys.exit(98)
    target = args[args.index('--target') + 1]
    for index, flag in enumerate(args):
        if flag == '--bin':
            binary = pathlib.Path(target_dir) / target / 'release' / args[index + 1]
            binary.parent.mkdir(parents=True, exist_ok=True)
            binary.write_bytes(b'fixture only')
            binary.chmod(0o755)
else:
    sys.exit(98)
""".format(python=sys.executable)
            for name in (
                "uname",
                "git",
                "security",
                "xcrun",
                "xcodebuild",
                "xcode-select",
                "codesign",
                "hdiutil",
                "lipo",
                "cargo",
                "rustc",
            ):
                tool = tool_dir / name
                tool.write_text(shim)
                tool.chmod(0o700)
            environment = dict(os.environ)
            environment.pop("MONITOR_SIGN_IDENTITY", None)
            environment.pop("MONITOR_SERVER", None)
            if server is not None:
                environment["MONITOR_SERVER"] = server
            environment.update(
                {
                    "PATH": str(tool_dir) + ":/usr/bin:/bin:/usr/sbin:/sbin",
                    "HOME": str(root / home_name),
                    "TMPDIR": str(root),
                    "PYTHONDONTWRITEBYTECODE": "1",
                    "ARCH_TEST_CALLS": str(calls),
                    "ARCH_TEST_SYSTEM": system,
                    "ARCH_TEST_HOST": architecture,
                    "ARCH_TEST_BINARY": compiled_architecture or "",
                    "ARCH_TEST_RESOURCES": str(repo) if inspect_resources else "",
                    "ARCH_TEST_IDENTITIES": DEVELOPER_ID_LISTING if identities is None else identities,
                    "ARCH_TEST_TEAM": team or "",
                    "MONITOR_RELEASE_SIGN_IDENTITY": "0" * 40,
                    "MONITOR_RELEASE_ALLOW_DIRTY": "1",
                    "MONITOR_RELEASE_OUTPUT_DIR": str(root / "output"),
                }
            )
            if explicit_identity is not None:
                environment["MONITOR_SIGN_IDENTITY"] = explicit_identity
            if linked_checkout:
                link = root / "checkout"
                link.symlink_to(repo, target_is_directory=True)
                repo = link
            result = subprocess.run(
                ["/bin/bash", str(repo / script)], cwd=repo, env=environment, capture_output=True, text=True, timeout=20
            )
            observed = [json.loads(line) for line in calls.read_text().splitlines()]
            self.assertFalse((root / home_name / "Applications/Inference Monitor.app").exists())
            self.assertFalse((root / home_name / ".local").exists())
            self.assertFalse(any(call[0] == "hdiutil" for call in observed), observed)
            sign_calls = [call for call in observed if call[0] == "codesign"]
            expected = int(inspect_resources) if expected_sign_calls is None else expected_sign_calls
            self.assertEqual(len(sign_calls), expected, observed)
            if result.returncode == 2 and script == "build.sh":
                self.assertFalse((root / home_name / "Applications").exists())
            if inspect_resources:
                self.assert_compiler_plan(repo / script, root, observed)
            return result, observed

    def assert_compiler_plan(self, script, stage, calls):
        # The script has removed its stage. Rebase the checker's independent
        # freeze onto the exact input directory recorded by the Cargo shim.
        cargo = next(call for call in calls if call[:2] == ["cargo", "build"])
        inputs = Path(cargo[cargo.index("--manifest-path") + 1]).parents[2]
        plan = check_app_link.read_plan(script, stage)
        compiled = [call for call in calls if call[:3] == ["xcrun", "swiftc", "-O"]]
        self.assertEqual(len(compiled), len(plan))
        for actual, (output, argv) in zip(compiled, plan.items()):
            expected = [
                str(inputs / Path(arg).relative_to(stage / "inputs")) if arg.endswith(".swift") else arg
                for arg in argv[:-1]
            ]
            self.assertEqual(actual[:-1], expected)
            self.assertEqual(Path(actual[-1]).name, output.name)

    def test_installer_refuses_non_native_hosts_before_side_effects(self):
        for system, architecture in (("Darwin", "x86_64"), ("Linux", "arm64")):
            with self.subTest(system=system, architecture=architecture):
                result, calls = self.run_script("build.sh", architecture, system)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertIn("native arm64 macOS terminal", result.stderr)
                self.assertTrue(all(call[0] == "uname" for call in calls), calls)

    def test_installer_freezes_inputs_through_a_checkout_symlink(self):
        result, calls = self.run_script("build.sh", linked_checkout=True)
        self.assertEqual(result.returncode, 97, result.stderr)
        self.assertTrue(any(call[:2] == ["cargo", "build"] for call in calls))

    def test_both_scripts_encode_separate_remaps_with_spaces_in_paths(self):
        for script in ("build.sh", "package-release.sh"):
            with self.subTest(script=script):
                result, calls = self.run_script(script)
                self.assertEqual(result.returncode, 97, result.stderr)
                build = next(call for call in calls if call[:2] == ["cargo", "build"])
                stage = Path(build[build.index("--manifest-path") + 1]).parents[3]
                _, encoded, home = next(call for call in calls if call[0] == "remaps")
                self.assertIn(" ", home)
                self.assertIsNotNone(encoded)
                self.assertEqual(
                    encoded.split("\x1f"),
                    [
                        f"--remap-path-prefix={stage}/inputs=/frozen",
                        f"--remap-path-prefix={stage}=/stage",
                        f"--remap-path-prefix={home}=/home",
                    ],
                )

    def test_both_scripts_refuse_a_unit_separator_in_a_remapped_path(self):
        for script in ("build.sh", "package-release.sh"):
            with self.subTest(script=script):
                result, calls = self.run_script(script, home_name="jane\x1fdoe")
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn("path contains U+001F", result.stderr)
                self.assertFalse(any(call[:2] == ["cargo", "build"] for call in calls), calls)

    def test_native_installer_compiles_only_arm64(self):
        result, calls = self.run_script("build.sh")
        self.assertEqual(result.returncode, 97, result.stderr)
        compile_call = next(call for call in calls if call[:3] == ["xcrun", "swiftc", "-O"])
        self.assertEqual(compile_call[compile_call.index("-target") + 1], "arm64-apple-macosx13.0")
        cargo_call = next(call for call in calls if call[:2] == ["cargo", "build"])
        self.assertIn("--locked", cargo_call)
        self.assertIn("--offline", cargo_call)
        self.assertEqual(cargo_call[cargo_call.index("--target") + 1], "aarch64-apple-darwin")
        self.assertEqual(cargo_call[cargo_call.index("--bin") + 1], "agiw-orchestrator")
        manifest = cargo_call[cargo_call.index("--manifest-path") + 1]
        self.assertTrue(manifest.endswith("/inputs/rust/agiw-orchestrator-mcp/Cargo.toml"), manifest)

    def test_both_modes_build_once_from_frozen_sources(self):
        for script in ("build.sh", "package-release.sh"):
            for server in (None, "python", "rust"):
                with self.subTest(script=script, server=server):
                    result, calls = self.run_script(script, server=server)
                    self.assertEqual(result.returncode, 97, result.stderr)
                    builds = [call for call in calls if call[:2] == ["cargo", "build"]]
                    self.assertEqual(len(builds), 1)
                    args = builds[0]
                    expected = ["agiw-orchestrator"]
                    if server == "rust":
                        expected.extend(["agiw-monitor", "agiw-status"])
                    self.assertEqual([args[i + 1] for i, flag in enumerate(args) if flag == "--bin"], expected)
                    inputs = Path(args[args.index("--manifest-path") + 1]).parents[2]
                    repo = Path(__file__).resolve().parent
                    sources = [
                        str(inputs / path.relative_to(repo))
                        for directory in ("Core", "App", "Screens")
                        for path in (repo / "monitor-app" / directory).rglob("*.swift")
                    ]
                    swift = next(call for call in calls if call[:3] == ["xcrun", "swiftc", "-O"])
                    self.assertEqual(swift[3:6], ["-warnings-as-errors", "-target", "arm64-apple-macosx13.0"])
                    self.assertEqual(
                        [swift[i + 1] for i, flag in enumerate(swift) if flag == "-framework"],
                        ["SwiftUI", "AppKit", "Metal", "Security", "Combine"],
                    )
                    self.assertCountEqual([arg for arg in swift if arg.endswith(".swift")], sources)
                    staged = [Path(call[-1]) for call in calls if call[:2] == ["lipo", "-archs"]]
                    self.assertEqual(swift[-2:], ["-o", str(staged[0].with_name("InferenceMonitor"))])
                    self.assertEqual([path.name for path in staged], expected)
                    self.assertEqual(staged[0].parent.name, "MacOS")
                    for path in staged[1:]:
                        self.assertEqual(path.parts[-3:-1], ("Resources", "bin"))

    def test_installer_rejects_wrong_or_universal_executable_before_signing(self):
        for architecture in ("x86_64", "arm64 x86_64"):
            with self.subTest(architecture=architecture):
                result, _ = self.run_script("build.sh", compiled_architecture=architecture)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn("must contain only arm64", result.stderr)

    def test_packager_selects_arm64_on_either_mac_host(self):
        for architecture in ("arm64", "x86_64"):
            with self.subTest(architecture=architecture):
                result, calls = self.run_script("package-release.sh", architecture)
                self.assertEqual(result.returncode, 97, result.stderr)
                compile_call = next(call for call in calls if call[:3] == ["xcrun", "swiftc", "-O"])
                self.assertEqual(compile_call[compile_call.index("-target") + 1], "arm64-apple-macosx13.0")
                self.assertFalse(any(call[:2] == ["uname", "-m"] for call in calls), calls)
                cargo_call = next(call for call in calls if call[:2] == ["cargo", "build"])
                self.assertIn("--locked", cargo_call)
                self.assertIn("--offline", cargo_call)
                self.assertEqual(cargo_call[cargo_call.index("--target") + 1], "aarch64-apple-darwin")
                self.assertEqual(cargo_call[cargo_call.index("--bin") + 1], "agiw-orchestrator")
                manifest = cargo_call[cargo_call.index("--manifest-path") + 1]
                self.assertTrue(manifest.endswith("/inputs/rust/agiw-orchestrator-mcp/Cargo.toml"), manifest)

    def test_installer_and_packager_stage_three_machine_core_and_status_cli(self):
        for script in ("build.sh", "package-release.sh"):
            for server in (None, "python"):
                with self.subTest(script=script, server=server):
                    result, calls = self.run_script(
                        script, compiled_architecture="arm64", inspect_resources=True, server=server
                    )
                    self.assertEqual(result.returncode, 98, result.stderr)
                    resources = next(call[1] for call in calls if call[0] == "staged-resources")
                    self.assertEqual(
                        resources, [["machine_state.py", True], ["agiw_status.py", True], ["agiw-status", True]]
                    )

    def test_rust_build_stamps_the_server_and_stages_the_checkout_marker(self):
        for script in ("build.sh", "package-release.sh"):
            with self.subTest(script=script):
                result, calls = self.run_script(
                    script, compiled_architecture="arm64", inspect_resources=True, server="rust"
                )
                self.assertEqual(result.returncode, 98, result.stderr)
                self.assertTrue(any(call[0] == "staged-resources" for call in calls))

    def test_installer_refuses_without_exactly_one_team_identity_before_compiling(self):
        for listing in (
            "     0 valid identities found",
            "\n".join((SELF_SIGNED_LINE, "     1 valid identities found")),
            "\n".join(
                (DEVELOPER_ID_LINE, DEVELOPER_ID_LINE.replace(DEVELOPER_ID, "D" * 40), "     2 valid identities found")
            ),
        ):
            with self.subTest(listing=listing):
                result, calls = self.run_script("build.sh", identities=listing)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn(
                    "Developer ID Application or Apple Development signing identity is required", result.stderr
                )
                self.assertFalse(any(call[0] == "xcrun" for call in calls), calls)

    def test_installer_refuses_malformed_explicit_identity(self):
        result, calls = self.run_script("build.sh", explicit_identity="-")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("exact 40-character certificate SHA-1", result.stderr)
        self.assertFalse(any(call[0] in ("security", "xcrun") for call in calls), calls)

    def test_installer_signs_with_selected_team_identity(self):
        for listing, explicit, chosen in (
            (DEVELOPER_ID_LISTING, None, DEVELOPER_ID),
            ("\n".join((APPLE_DEVELOPMENT_LINE, "     1 valid identities found")), None, APPLE_DEVELOPMENT),
            (DEVELOPER_ID_LISTING, APPLE_DEVELOPMENT, APPLE_DEVELOPMENT),
        ):
            with self.subTest(chosen=chosen, explicit=explicit):
                result, calls = self.run_script(
                    "build.sh",
                    compiled_architecture="arm64",
                    identities=listing,
                    team="TEAM000001",
                    explicit_identity=explicit,
                    expected_sign_calls=7,
                )
                self.assertEqual(result.returncode, 99, result.stderr)
                signs = [call for call in calls if call[0] == "codesign" and "--sign" in call]
                self.assertEqual([call[call.index("--sign") + 1] for call in signs], [chosen, chosen, chosen])
                self.assertEqual(signs[0][signs[0].index("--identifier") + 1], "JevKeychain")
                self.assertTrue(signs[0][-1].endswith("/Contents/MacOS/JevKeychain"))
                self.assertEqual(signs[1][signs[1].index("--identifier") + 1], "agiw-orchestrator")
                self.assertTrue(signs[1][-1].endswith("/Contents/MacOS/agiw-orchestrator"))
                self.assertIn("--timestamp=none", signs[1])
                self.assertTrue(signs[2][-1].endswith(".app"))
                self.assertTrue(all("-" != call[call.index("--sign") + 1] for call in signs))
                self.assertEqual(any(call[0] == "security" for call in calls), explicit is None)
                self.assertIn("Team ID TEAM000001", result.stdout)

    def test_installer_refuses_signature_without_team_id(self):
        for team in ("not set", "short"):
            with self.subTest(team=team):
                result, calls = self.run_script(
                    "build.sh", compiled_architecture="arm64", team=team, expected_sign_calls=4
                )
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn("no Apple Team ID", result.stderr)


if __name__ == "__main__":
    unittest.main()
