"""Exercise the Swift link plans and failure paths with no packaging or compiler invocation."""

import contextlib
import io
import os
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import check_app_link as checker

ROOT = Path(__file__).resolve().parent
TARGET = "arm64-apple-macosx13.0"


class AppLinkTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(prefix="monitor link ")
        self.addCleanup(folder.cleanup)
        self.work = Path(folder.name).resolve() / "work"
        environment = patch.dict(os.environ, TMPDIR=str(self.work.parent), RUNNER_TEMP="")
        environment.start()
        self.addCleanup(environment.stop)
        self.inputs = self.work / "inputs"
        self.text = (ROOT / "package-release.sh").read_text().replace("\\\n", "")
        for file in ("Core/Nested/Model View.swift", "App/InferenceMonitor.swift", "Screens/Screen.swift"):
            path = self.inputs / "monitor-app" / file
            path.parent.mkdir(parents=True)
            path.touch()
        (self.inputs / "JevKeychain.swift").touch()

    def test_real_plans_include_exactly_the_native_sources_and_separate_helper(self):
        destination = self.work / "link"
        with patch.object(checker, "link") as link:
            checker.check(ROOT, destination)
        calls = {output: argv for (output, argv, work), _ in link.call_args_list}
        self.assertEqual(len(calls), 4)
        for script in ("build.sh", "package-release.sh"):
            stage = destination / script
            inputs = stage / "inputs"
            sources = [
                str(inputs / p.relative_to(ROOT))
                for directory in ("Core", "App", "Screens")
                for p in sorted((ROOT / "monitor-app" / directory).rglob("*.swift"))
            ]
            prefix = ["xcrun", "swiftc", "-O", "-warnings-as-errors", "-target", TARGET]
            for name, frameworks, files in (
                ("InferenceMonitor", ["SwiftUI", "AppKit", "Metal", "Security", "Combine"], sources),
                ("JevKeychain", ["Cocoa", "Security"], [str(inputs / "JevKeychain.swift")]),
            ):
                output = stage / TARGET / name
                flags = [part for framework in frameworks for part in ("-framework", framework)]
                self.assertEqual(calls[output], [*prefix, *flags, *files, "-o", str(output)])
            self.assertEqual({str(p) for p in inputs.rglob("*.swift")}, {*sources, str(inputs / "JevKeychain.swift")})
        self.assertFalse(list(destination.rglob("*.app")))

    def test_swift_inventory_uses_byte_order_within_each_directory(self):
        core = self.inputs / "monitor-app/Core"
        for name in ("東京.swift", "alpha.swift", "Nested.swift", "Ω.swift", "Z.swift", "Nested/First.swift"):
            (core / name).touch()
        expected = [
            "Nested/First.swift",
            "Nested/Model View.swift",
            "Nested.swift",
            "Z.swift",
            "alpha.swift",
            "Ω.swift",
            "東京.swift",
        ]
        files = checker.swift_files(self.text, self.inputs)
        self.assertEqual([p.relative_to(core).as_posix() for p in files if core in p.parents], expected)

    def test_actual_target_and_framework_arguments_are_extracted(self):
        text = self.text.replace("arch=arm64", "arch=x86_64").replace("-framework Metal", "-framework Foundation")
        argv = checker.compile_plan(text, self.inputs)[self.work / "x86_64-apple-macosx13.0/InferenceMonitor"]
        self.assertIn("x86_64-apple-macosx13.0", argv)
        self.assertIn("Foundation", argv)
        self.assertNotIn("Metal", argv)
        self.assertIn(str(self.inputs / "monitor-app/Core/Nested/Model View.swift"), argv)

    def test_freeze_invocations_must_pass_the_whole_inventory(self):
        for name in ("build.sh", "package-release.sh"):
            text = (ROOT / name).read_text().replace("\\\n", "")
            for token in ('"${swift_sources[@]}"', "JevKeychain.swift"):
                with self.subTest(script=name, token=token), self.assertRaisesRegex(ValueError, "Freeze must include"):
                    checker.freeze_paths(text.replace(token, ""))

    def test_compiled_but_not_frozen(self):
        text = self.text.replace('"${swift_files[@]}"', '"${swift_files[@]}" "$input_dir/Extra.swift"')
        with self.assertRaisesRegex(ValueError, "compiled but not frozen.*Extra.swift"):
            checker.compile_plan(text, self.inputs)

    def test_frozen_but_not_compiled(self):
        text = self.text.replace('"${swift_files[@]}"', '"$input_dir/monitor-app/App/InferenceMonitor.swift"')
        with self.assertRaisesRegex(ValueError, "frozen but not compiled.*Model View.swift"):
            checker.compile_plan(text, self.inputs)

    def test_unexpected_frozen_swift_file(self):
        (self.inputs / "Fixture.swift").touch()
        with self.assertRaisesRegex(ValueError, "Fixture.swift"):
            checker.compile_plan(self.text, self.inputs)

    def test_unsupported_changes_fail_closed(self):
        for before, after in [
            ("LC_ALL=C find -s", "find -s"),
            ("-print0", "-print"),
            ("xcrun swiftc -O", "swift_files=()\nxcrun swiftc -O"),
            ('swift_files+=("$file")', 'swift_files=("$file")'),
            ('"${swift_files[@]}"', "'${swift_files[@]}'"),
            ('"${swift_files[@]}"', '"${swift_files[@]}" "${swift_files[@]}"'),
            ("-O ", "-typecheck "),
            ("-framework Metal", "-framework $(something)"),
            ("-target", "-target x86_64-apple-macosx13.0 -target"),
            ("xcrun swiftc -O", "swiftc -O"),
            ('"$input_dir/JevKeychain.swift"', '"$project_dir/JevKeychain.swift"'),
        ]:
            with self.subTest(change=after), self.assertRaises(ValueError):
                checker.compile_plan(self.text.replace(before, after), self.inputs)

    def test_helper_cannot_disappear(self):
        lines = [
            line for line in self.text.splitlines() if not line.endswith('/MacOS/JevKeychain"') or "swiftc" not in line
        ]
        with self.assertRaisesRegex(ValueError, "monitor and helper"):
            checker.compile_plan("\n".join(lines), self.inputs)

    def test_refuses_an_existing_directory_or_broken_link(self):
        broken = self.work / "link"
        broken.symlink_to(self.work / "missing")
        for path in (self.work, broken):
            with self.subTest(path=path), self.assertRaises(FileExistsError):
                checker.check(ROOT, path)

    def test_refuses_a_work_directory_inside_the_checkout_or_an_app(self):
        for path in (self.inputs / "check", self.work / "Fixture.app"):
            with self.subTest(path=path), self.assertRaises(ValueError):
                checker.check(self.inputs, path)
            self.assertFalse(path.exists())

    def test_accepts_a_resolved_runner_temp_even_with_another_tmpdir(self):
        alias = self.work.parent / "runner"
        alias.symlink_to(self.work, target_is_directory=True)
        with patch.dict(os.environ, TMPDIR=str(self.inputs), RUNNER_TEMP=str(alias)), patch.object(checker, "link"):
            checker.check(ROOT, self.work / "link")
        self.assertTrue((self.work / "link").is_dir())

    def test_refuses_siblings_traversal_and_symlink_escapes_before_writing(self):
        sibling = self.work.with_name("work-other")
        sibling.mkdir()
        alias = self.work / "outside"
        alias.symlink_to(sibling, target_is_directory=True)
        with patch.dict(os.environ, TMPDIR=str(self.work)):
            for parent in (sibling, self.work / ".." / sibling.name, alias):
                path = parent / "check"
                with self.subTest(path=path), self.assertRaisesRegex(ValueError, "TMPDIR or RUNNER_TEMP"):
                    checker.check(ROOT, path)
                self.assertFalse(path.exists())

    def test_refuses_missing_or_empty_temp_roots(self):
        path = self.work / "link"
        for env in ({}, {"TMPDIR": "", "RUNNER_TEMP": ""}):
            with self.subTest(env=env), patch.dict(os.environ, env, clear=True):
                with self.assertRaisesRegex(ValueError, "TMPDIR or RUNNER_TEMP"):
                    checker.check(ROOT, path)
                self.assertFalse(path.exists())

    def test_rejects_an_architecture_or_minimum_os_mismatch(self):
        output, argv = next(iter(checker.compile_plan(self.text, self.inputs).items()))
        output.parent.mkdir()
        output.touch(mode=0o700)
        for arch, minimum in (("x86_64", "13.0"), ("arm64", "14.0")):
            with self.subTest(arch=arch, minimum=minimum), patch.object(subprocess, "run"):
                with patch.object(subprocess, "check_output", side_effect=[arch, "    minos " + minimum]):
                    with contextlib.redirect_stdout(io.StringIO()), self.assertRaisesRegex(ValueError, "minimum macOS"):
                        checker.link(output, argv, self.work)

    def test_failed_link_propagates_and_never_executes_the_output(self):
        output, argv = next(iter(checker.compile_plan(self.text, self.inputs).items()))
        with patch.object(subprocess, "run", side_effect=subprocess.CalledProcessError(1, argv)) as run:
            with contextlib.redirect_stdout(io.StringIO()), self.assertRaises(subprocess.CalledProcessError):
                checker.link(output, argv, self.work)
        run.assert_called_once()
        self.assertEqual(run.call_args.args, (argv,))
        self.assertTrue(run.call_args.kwargs["check"])

    def test_success_without_an_executable_is_a_failure(self):
        output, argv = next(iter(checker.compile_plan(self.text, self.inputs).items()))
        with patch.object(subprocess, "run"), contextlib.redirect_stdout(io.StringIO()):
            with self.assertRaisesRegex(ValueError, "Missing linked executable"):
                checker.link(output, argv, self.work)


if __name__ == "__main__":
    unittest.main()
