"""Regression tests for the memory guard entry point."""

import test_support.posix_only  # noqa: F401  (skips this module on Windows)

# isort: split
import argparse
import contextlib
import errno
import importlib
import inspect
import json
import pickle
import runpy
import shutil
import subprocess
import sys
import tempfile
import typing
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

import mem_guard


class MemGuardCompatibilityTests(unittest.TestCase):
    def test_admission_uses_patched_heavy_threshold(self):
        with mock.patch.object(mem_guard, "HEAVY_BYTES", 1):
            self.assertEqual(mem_guard.admit(2).kind, "heavy")
            self.assertEqual(mem_guard.admit(None).needBytes, 1)

    def test_admission_failure_uses_patched_heavy_threshold(self):
        with mock.patch.object(mem_guard, "HEAVY_BYTES", 1):
            decision = mem_guard.admit(10**400)
        self.assertEqual((decision.allowed, decision.kind, decision.needBytes), (False, "heavy", 1))

    def test_admission_uses_patched_request_kind(self):
        with mock.patch.object(mem_guard, "_kind_and_need", return_value=("heavy", 1)) as kind:
            decision = mem_guard.admit(1)
        kind.assert_called_once_with(1, None)
        self.assertEqual((decision.allowed, decision.kind, decision.needBytes), (False, "heavy", 1))

        with (
            mock.patch.object(mem_guard, "_admit", side_effect=ValueError("fixture policy failure")),
            mock.patch.object(mem_guard, "_kind_and_need", return_value=("heavy", 1)) as kind,
        ):
            decision = mem_guard.admit(1)
        kind.assert_called_once_with(1, None)
        self.assertEqual((decision.allowed, decision.kind, decision.needBytes), (False, "heavy", 1))

    def test_admission_failure_uses_classifier_replaced_during_configuration(self):
        def fail_config(_cfg):
            mem_guard._kind_and_need = replacement
            raise ValueError("fixture configuration failure")

        replacement = mock.Mock(return_value=("heavy", 1))
        with (
            mock.patch.object(mem_guard, "_kind_and_need", return_value=("light", 1)),
            mock.patch.object(mem_guard, "_cfg", side_effect=fail_config),
        ):
            decision = mem_guard.admit(1)
        replacement.assert_called_once_with(1, None)
        self.assertEqual((decision.allowed, decision.kind, decision.needBytes), (False, "heavy", 1))

    def test_classify_uses_patched_rules_and_source_reason(self):
        with contextlib.ExitStack() as patches:
            rules = [
                patches.enter_context(mock.patch.object(mem_guard, name))
                for name in (
                    "_rule_pressure",
                    "_rule_available",
                    "_rule_swap",
                    "_rule_compressor",
                    "_rule_vm_free",
                    "_source_reason",
                )
            ]
            self.assertEqual(mem_guard.classify({"pressure": 4, "availablePercent": 5}), ("ok", []))
            for rule in rules:
                rule.assert_called_once()

    def test_admission_uses_patched_swap_trend_thresholds(self):
        gib = mem_guard.GiB
        first = {
            "levelSource": "sysctl",
            "pressure": 1,
            "ramBytes": 64 * gib,
            "swapUsedBytes": 18 * gib,
            "availablePercent": 60,
            "vmFreeBytes": 24 * gib,
            "swapInBytes": 0,
            "swapOutBytes": 0,
            "vmStatSampledAt": 100.0,
        }
        second = dict(first, swapInBytes=1, vmStatSampledAt=105.1)
        evidence = mem_guard.SwapEvidence(first, second, windowSeconds=5.1, ageSeconds=0.2)
        decision = mem_guard.admit(8 * gib, state=second, swap_evidence=evidence)
        self.assertEqual((decision.allowed, decision.level), (True, "watch"))

        cfg = mem_guard.default_config()
        with mock.patch.object(mem_guard, "classify", return_value=("critical", [])) as classify:
            self.assertFalse(mem_guard._swap_only_tight(second, cfg))
        classify.assert_called_once_with(dict(second, swapUsedBytes=None), cfg)
        with mock.patch.object(mem_guard, "_quiet_swap_evidence", return_value=False) as quiet:
            self.assertEqual(mem_guard.classify(second, cfg, swap_evidence=evidence)[0], "tight")
        quiet.assert_called_once()

        for name, value in (
            ("SWAP_TREND_MIN_SECONDS", 10.0),
            ("SWAP_TREND_MAX_SECONDS", 5.0),
            ("SWAP_TREND_MAX_AGE_SECONDS", 0.1),
            ("SWAP_TREND_MAX_SWAPINS_BYTES", 0),
            ("SWAP_TREND_MIN_AVAILABLE_PERCENT", 65.0),
            ("SWAP_TREND_MIN_VM_FREE_GIB", 25.0),
        ):
            with self.subTest(threshold=name), mock.patch.object(mem_guard, name, value):
                decision = mem_guard.admit(8 * gib, state=second, swap_evidence=evidence)
                self.assertEqual((decision.allowed, decision.level), (False, "tight"))

    def test_registry_write_uses_patched_writer(self):
        with tempfile.TemporaryDirectory() as tmp:
            registry = mem_guard.Registry(Path(tmp), runner=mock.Mock(), kill=mock.Mock())
            registry._write_paused([{"pid": 100}])
            previous = registry.paused_path.read_bytes()
            with (
                mock.patch.object(mem_guard, "_write_all", side_effect=OSError(errno.ENOSPC, "disk full")) as write,
                mock.patch.object(mem_guard.os, "replace") as replace,
                self.assertRaises(OSError) as raised,
            ):
                registry._write_paused([{"pid": 200}])
            self.assertEqual(raised.exception.errno, errno.ENOSPC)
            write.assert_called_once()
            replace.assert_not_called()
            self.assertEqual(registry.paused_path.read_bytes(), previous)
            self.assertEqual(list(registry.root.iterdir()), [registry.paused_path])

    def test_registry_write_uses_patched_dumps_before_open(self):
        failure = ValueError("fixture serialization failure")
        with (
            mock.patch.object(mem_guard, "_dumps", side_effect=failure) as dumps,
            mock.patch.object(mem_guard.os, "open", side_effect=AssertionError("unexpected open")) as open_file,
            self.assertRaises(ValueError) as raised,
        ):
            mem_guard._write_file(Path("fixture"), "paused.json", {}, exclusive=False)
        self.assertIs(raised.exception, failure)
        dumps.assert_called_once_with({})
        open_file.assert_not_called()

    def test_consumer_group_uses_replacement_labels(self):
        with mock.patch.object(mem_guard, "GROUP_LABELS", {"browser": "Web browsers"}):
            rows = mem_guard.group_consumers([(100, mem_guard.GiB, "Safari")])
        self.assertEqual([(row["group"], row["label"]) for row in rows], [("browser", "Web browsers")])

    def test_consumer_decoration_and_suggestions_use_patched_helpers(self):
        rows = [{"group": "llm-server"}, {"group": "ios-simulator"}]
        model = {"id": "fixture", "loaded": True, "state": "idle"}
        with (
            mock.patch.object(mem_guard, "_loaded_model_ids", return_value=["patched"]) as loaded_ids,
            mock.patch.object(mem_guard, "_weight", side_effect=lambda row: row["group"] == "ios-simulator") as weight,
            mock.patch.object(mem_guard, "_route_candidates", return_value={"one", "two"}) as candidates,
            mock.patch.object(mem_guard, "_ROUTE_ROLES", {"author": "fixture role"}),
            mock.patch.object(mem_guard, "_ROUTE_SWITCH", "fixture switch"),
            mock.patch.object(mem_guard, "_ROUTE_STOP", "fixture stop"),
            mock.patch.object(mem_guard, "_ROUTE_LIVE_TAG", " (fixture live)"),
        ):
            decorated = mem_guard.decorate_consumers(rows, models=[model])
            self.assertEqual(decorated[0]["group"], "ios-simulator")
            self.assertEqual(decorated[1]["models"], ["patched"])
            loaded_ids.assert_called_once_with([model])
            weight.assert_any_call(decorated[0])

            route_pair = {"fixture": "author"}
            weight.reset_mock()
            self.assertTrue(
                mem_guard.suggestions(rows, [model], route_pair=route_pair)[-1].endswith(
                    " (fixture role: fixture switch)"
                )
            )
            candidates.assert_called_once()
            weight.assert_called_once_with(rows[1])
            candidates.return_value = set()
            self.assertTrue(
                mem_guard.suggestions(rows, [model], route_pair=route_pair)[-1].endswith(
                    " (fixture role: fixture stop)"
                )
            )
            self.assertTrue(mem_guard.suggestions(rows, [model], route_live=True)[-1].endswith(" (fixture live)"))

    def test_configuration_uses_patched_validation_helpers(self):
        with tempfile.TemporaryDirectory() as tmp:
            config = Path(tmp) / "config.json"
            config.write_text('{"floor_gib": 3}')
            with mock.patch.object(mem_guard, "_number_in", return_value=7.0) as validate:
                self.assertEqual(mem_guard.load_config(config)["floor_gib"], 7.0)
            validate.assert_called_once_with(3, 0, 1024)
            config.write_text("[]")
            with mock.patch.object(mem_guard, "_clean_text", return_value="fixture message") as clean:
                self.assertEqual(mem_guard.load_config(config)["notes"], ["config ignored: fixture message"])
            clean.assert_called_once_with("not a JSON object", 80)

    def test_replacement_modules_supply_probe_and_event_defaults(self):
        runner = mock.Mock()
        slots = mock.Mock()
        slots.acquire.return_value = True
        threads = SimpleNamespace(
            BoundedSemaphore=mock.Mock(return_value=slots),
            Lock=mock.Mock(return_value=contextlib.nullcontext()),
            Thread=mock.Mock(),
        )
        clock = SimpleNamespace(time=mock.Mock(return_value=100.0), monotonic=mock.Mock(return_value=20.0))
        with (
            mock.patch.object(mem_guard, "subprocess", SimpleNamespace(run=runner)),
            mock.patch.object(mem_guard, "threading", threads),
            mock.patch.object(mem_guard, "time", clock),
        ):
            probes = mem_guard.Probes(sysctl=mock.Mock(), statvfs=mock.Mock(), background=True)
            self.assertIs(probes._runner, runner)
            self.assertIs(probes._clock, clock.monotonic)
            self.assertIs(probes._wall, clock.time)
            probes._refresh("fixture", mock.Mock())
            threads.Lock.assert_called_once_with()
            self.assertTrue(mem_guard.OsascriptNotifier()("Title", "Body"))
            runner.assert_called_once()
            self.assertTrue(mem_guard.BackgroundNotifier(mock.Mock())("Title", "Body"))
            threads.BoundedSemaphore.assert_called_once_with(2)
            self.assertIs(mem_guard.Journal(Path("fixture"))._clock, clock.time)
            self.assertIs(mem_guard.LevelFile(Path("fixture"))._clock, clock.time)
        self.assertEqual(
            [call.kwargs["name"] for call in threads.Thread.call_args_list], ["mem-guard-fixture", "mem-guard-notify"]
        )

    def test_pressure_probe_uses_patched_pressure_labels(self):
        probes = mem_guard.Probes(
            sysctl=lambda _name, _size: (2).to_bytes(4, sys.byteorder),
            runner=mock.Mock(side_effect=AssertionError("unexpected command")),
        )
        with mock.patch.object(mem_guard, "PRESSURE_LABEL", {1: "normal"}):
            self.assertIsNone(probes.pressure())

    def test_pressure_probe_uses_labels_replaced_during_sysctl(self):
        def sysctl(_name, _size):
            mem_guard.PRESSURE_LABEL = {1: "normal"}
            return (2).to_bytes(4, sys.byteorder)

        probes = mem_guard.Probes(sysctl=sysctl, runner=mock.Mock(side_effect=AssertionError("unexpected command")))
        with mock.patch.object(mem_guard, "PRESSURE_LABEL", {2: "warning"}):
            self.assertIsNone(probes.pressure())

    def test_level_file_uses_patched_pressure_labels(self):
        with tempfile.TemporaryDirectory() as tmp:
            level = mem_guard.LevelFile(Path(tmp) / "level.json", clock=lambda: 100.0)
            state = {"levelSource": "sysctl", "pressure": 2}
            self.assertTrue(level.write(state))
            with mock.patch.object(mem_guard, "PRESSURE_LABEL", {1: "normal"}):
                self.assertIsNone(level.read())
                self.assertFalse(level.write(state))

    def test_direct_script_help_in_isolated_python(self):
        source = Path(mem_guard.__file__).resolve()
        with tempfile.TemporaryDirectory() as tmp:
            destination = Path(tmp)
            for name in (
                "mem_guard.py",
                "mem_guard_common.py",
                "mem_guard_consumers.py",
                "mem_guard_events.py",
                "mem_guard_policy.py",
                "mem_guard_probes.py",
            ):
                shutil.copyfile(source.with_name(name), destination / name)
            result = subprocess.run(
                [sys.executable, "-I", "-B", "-W", "error", str(destination / source.name), "--help"],
                cwd=source.parent,
                capture_output=True,
                text=True,
                check=False,
            )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr, "")
        self.assertIn("usage: mem-guard", result.stdout)

    def test_incomplete_hook_install_refuses_in_isolated_python(self):
        source = Path(mem_guard.__file__).resolve()
        with tempfile.TemporaryDirectory() as tmp:
            script = Path(tmp) / source.name
            shutil.copyfile(source, script)
            for sibling_present in (False, True):
                with self.subTest(sibling_present=sibling_present):
                    if sibling_present:
                        script.with_name("mem_guard_common.py").touch()
                    result = subprocess.run(
                        [sys.executable, "-I", "-B", "-W", "error", str(script), "hook"],
                        input="",
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    self.assertEqual(result.returncode, 2, result.stderr)
                    self.assertEqual(result.stdout, "")
                    self.assertIn("mem_guard_common", result.stderr)
                    self.assertNotIn("Traceback", result.stderr)

    def test_hook_refuses_when_source_resolution_fails(self):
        source = Path(mem_guard.__file__).resolve()
        fixture = """
import runpy
import sys
from pathlib import Path
from unittest.mock import patch

sys.argv = [sys.argv[1], "hook"]
with patch.object(Path, "resolve", side_effect=PermissionError("fixture source path denied")):
    runpy.run_path(sys.argv[0], run_name="__main__")
"""
        result = subprocess.run(
            [sys.executable, "-I", "-B", "-W", "error", "-c", fixture, str(source)],
            input="",
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertEqual(result.stdout, "")
        self.assertIn("source path", result.stderr)
        self.assertNotIn("Traceback", result.stderr)

    def test_siblings_import_and_run_in_fresh_python(self):
        source = Path(mem_guard.__file__).resolve()
        for module, check, export in (
            ("mem_guard_common", 'gb(1) == "0.0 GB"', "gb"),
            ("mem_guard_consumers", 'group_of("Safari") == "browser"', "group_of"),
            ("mem_guard_events", 'Journal("fixture").path.name == "fixture"', "Journal"),
            ("mem_guard_policy", "admit(1).allowed is True", "admit"),
            ("mem_guard_probes", 'parse_ps("1 2 Safari") == [(1, 2048, "Safari")]', "parse_ps"),
        ):
            with self.subTest(module=module):
                fixture = f"""
import sys

sys.path.insert(0, sys.argv[1])
import {module} as sibling

assert "mem_guard" not in sys.modules
assert sibling.{check}
import mem_guard

assert sibling.{export} is mem_guard.{export}
"""
                result = subprocess.run(
                    [sys.executable, "-I", "-B", "-W", "error", "-c", fixture, str(source.parent)],
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stderr, "")

    def test_overlapping_facade_and_sibling_imports(self):
        source = Path(mem_guard.__file__).resolve()
        fixture = """
import importlib
import sys
from concurrent.futures import ThreadPoolExecutor, wait
from importlib.machinery import SourceFileLoader
from threading import Event
from unittest.mock import patch

sys.path.insert(0, sys.argv[1])
first, second = sys.argv[2:]
policy_loading = Event()
competing = Event()
release_policy = Event()
exec_module = SourceFileLoader.exec_module

def hold_policy(loader, module):
    if module.__name__ == "mem_guard_policy":
        policy_loading.set()
        assert release_policy.wait(5)
    exec_module(loader, module)

def import_second():
    competing.set()
    return importlib.import_module(second)

with ThreadPoolExecutor(max_workers=2) as pool, patch.object(SourceFileLoader, "exec_module", hold_policy):
    first_import = pool.submit(importlib.import_module, first)
    try:
        assert policy_loading.wait(5)
        second_import = pool.submit(import_second)
        assert competing.wait(5)
        assert not wait([second_import], timeout=0.25).done
    finally:
        release_policy.set()
    first_import.result(timeout=5)
    second_import.result(timeout=5)

assert sys.modules["mem_guard"].Decision is sys.modules["mem_guard_policy"].Decision
"""
        for first, second in (("mem_guard", "mem_guard_policy"), ("mem_guard_policy", "mem_guard")):
            with self.subTest(first=first):
                result = subprocess.run(
                    [sys.executable, "-I", "-B", "-W", "error", "-c", fixture, str(source.parent), first, second],
                    capture_output=True,
                    text=True,
                    check=False,
                    timeout=15,
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stderr, "")

    def test_sibling_identity_survives_non_normalized_import_path(self):
        source = Path(mem_guard.__file__).resolve()
        fixture = """
import pickle
import sys

sys.path.insert(0, sys.argv[1])
import mem_guard_policy

decision = mem_guard_policy.Decision(True, "ok", "fixture", None)
import mem_guard

assert sys.modules["mem_guard_policy"] is mem_guard_policy
assert type(decision) is mem_guard.Decision
assert pickle.loads(pickle.dumps(decision)) == decision
"""
        result = subprocess.run(
            [sys.executable, "-I", "-B", "-W", "error", "-c", fixture, str(source.parent / "test_support" / "..")],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr, "")

    def test_import_by_file_path_in_isolated_python(self):
        script = Path(mem_guard.__file__).resolve()
        fixture = """
import importlib.util
import sys

original_path = sys.path[:]

def load(name):
    spec = importlib.util.spec_from_file_location(name, sys.argv[1])
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    assert sys.path == original_path
    return module

canonical = load("mem_guard") if sys.argv[2] == "with canonical" else None
guard = load("isolated_guard")
guard.HEAVY_BYTES = 1
assert guard.admit(2).kind == "heavy"
assert guard.admit(10**400).needBytes == 1
guard.PRESSURE_LABEL = {1: "normal"}
probe = guard.Probes(sysctl=lambda _name, _size: (2).to_bytes(4, sys.byteorder))
assert probe.pressure() is None
if canonical is None:
    assert "mem_guard" not in sys.modules
else:
    assert sys.modules["mem_guard"] is canonical
    assert canonical.admit(2).kind == "light"
    assert guard.admit(2).kind == "heavy"
"""
        for mode in ("without canonical", "with canonical"):
            with self.subTest(mode=mode):
                result = subprocess.run(
                    [sys.executable, "-I", "-B", "-W", "error", "-c", fixture, str(script), mode],
                    cwd=script.parent,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stderr, "")

    def test_import_by_file_path_with_canonical_name_and_import_path(self):
        script = Path(mem_guard.__file__).resolve()
        fixture = """
import importlib.util
import sys

sys.path.insert(0, sys.argv[1])
import mem_guard

spec = importlib.util.spec_from_file_location("mem_guard", mem_guard.__file__)
guard = importlib.util.module_from_spec(spec)
sys.modules["mem_guard"] = guard
try:
    spec.loader.exec_module(guard)
finally:
    sys.modules["mem_guard"] = mem_guard

guard.HEAVY_BYTES = 1
assert guard.admit(2).kind == "heavy"
assert type(guard.admit(2)) is guard.Decision
assert mem_guard.admit(2).kind == "light"
"""
        result = subprocess.run(
            [sys.executable, "-I", "-B", "-W", "error", "-c", fixture, str(script.parent)],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr, "")

    def test_facade_classes_report_their_source(self):
        for name in ("RegistryError", "Journal", "Decision", "SwapEvidence", "LevelFile", "Probes"):
            with self.subTest(name=name):
                self.assertIn(f"class {name}", inspect.getsource(getattr(mem_guard, name)))

    def test_facade_type_hints_follow_live_bindings(self):
        self.assertEqual(typing.get_type_hints(mem_guard)["DEFAULTS"], dict[str, typing.Any])
        self.assertIs(typing.get_type_hints(mem_guard.admit)["return"], mem_guard.Decision)
        with (
            mock.patch.object(mem_guard, "Decision", SimpleNamespace),
            mock.patch.object(mem_guard, "SwapEvidence", str),
        ):
            hints = typing.get_type_hints(mem_guard.admit)
            self.assertIs(hints["return"], SimpleNamespace)
            self.assertEqual(hints["swap_evidence"], typing.Optional[str])
            self.assertEqual(typing.get_type_hints(mem_guard.admit, vars(mem_guard)), hints)
        with mock.patch.object(mem_guard, "os", SimpleNamespace(PathLike=str)):
            self.assertIs(typing.get_type_hints(mem_guard.Journal.__init__)["path"], str)
            self.assertEqual(typing.get_type_hints(mem_guard.LevelFile.__init__)["path"], typing.Optional[str])
            self.assertEqual(typing.get_type_hints(mem_guard.load_config)["path"], typing.Optional[str])
        with mock.patch.object(mem_guard, "Path", str):
            self.assertIs(typing.get_type_hints(mem_guard._ensure_private_dir)["path"], str)
            self.assertIs(typing.get_type_hints(mem_guard._write_file)["directory"], str)

    def test_facade_reload_restores_mutable_constants(self):
        source = Path(mem_guard.__file__).resolve()
        fixture = """
import importlib
import sys

sys.path.insert(0, sys.argv[1])
import mem_guard
import mem_guard_policy

names = ("DEFAULTS", "GROUP_LABELS", "PRESSURE_LABEL", "_BOUNDS", "_RANK", "_ROUTE_ROLES", "_UNIT")
original = {name: getattr(mem_guard, name).copy() for name in names}
for name in names:
    getattr(mem_guard, name)["fixture"] = 1
mem_guard.DEFAULTS["floor_gib"] = 0
assert mem_guard.default_config()["floor_gib"] == 0
importlib.reload(mem_guard)
assert mem_guard.admit is mem_guard_policy.admit
assert {name: getattr(mem_guard, name) for name in names} == original
assert mem_guard.default_config()["floor_gib"] == original["DEFAULTS"]["floor_gib"]
"""
        result = subprocess.run(
            [sys.executable, "-I", "-B", "-W", "error", "-c", fixture, str(source.parent)],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr, "")

    def test_facade_objects_unpickle_in_fresh_python(self):
        script = Path(mem_guard.__file__).resolve()
        fixture = """
import pickle
import sys

sys.path.insert(0, sys.argv[1])
assert "mem_guard" not in sys.modules
decision, admit, pressure = pickle.load(sys.stdin.buffer)
import mem_guard

assert type(decision) is mem_guard.Decision
assert decision == mem_guard.admit(1)
assert admit is mem_guard.admit
assert pressure is mem_guard.Probes.pressure
assert pickle.loads(b"cmem_guard\\nDecision\\n.") is mem_guard.Decision
assert pickle.loads(b"cmem_guard\\nadmit\\n.") is mem_guard.admit
assert pickle.loads(b"cmem_guard\\nProbes\\n.") is mem_guard.Probes
"""
        result = subprocess.run(
            [sys.executable, "-I", "-B", "-W", "error", "-c", fixture, str(script.parent)],
            input=pickle.dumps((mem_guard.admit(1), mem_guard.admit, mem_guard.Probes.pressure)),
            capture_output=True,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr.decode())
        self.assertEqual(result.stderr, b"")

    def test_script_dispatch_preserves_canonical_import(self):
        def parse_with_fixture(_parser, _argv):
            guard = sys.modules["__main__"]
            self.assertIs(importlib.import_module("mem_guard"), mem_guard)
            self.assertIsNot(guard, mem_guard)
            guard.HEAVY_BYTES = 1
            self.assertEqual(guard.admit(2).kind, "heavy")
            self.assertEqual(mem_guard.admit(2).kind, "light")
            raise RuntimeError("fixture dispatch failure")

        with (
            mock.patch.object(sys, "argv", [mem_guard.__file__, "status"]),
            mock.patch.object(argparse.ArgumentParser, "parse_args", parse_with_fixture),
            self.assertRaisesRegex(RuntimeError, "fixture dispatch failure"),
        ):
            runpy.run_path(mem_guard.__file__, run_name="__main__")
        self.assertIs(sys.modules["mem_guard"], mem_guard)

    def test_isolated_status_keeps_the_optional_gpu_probe_unavailable(self):
        script = Path(mem_guard.__file__).resolve()
        fixture = """
import argparse
import importlib.util
import runpy
import subprocess
import sys
from types import SimpleNamespace
from unittest import mock

parse_args = argparse.ArgumentParser.parse_args
def parse_with_fixtures(parser, argv):
    assert "mem_guard" not in sys.modules
    guard = sys.modules["__main__"]
    guard.Context.cfg = guard.default_config()
    guard.Context.registry = SimpleNamespace(resume_overdue=lambda: [], paused=lambda: [])
    guard.Context.level_file = SimpleNamespace(write=mock.Mock())
    guard.Context.probes = SimpleNamespace(read=lambda gpu: {
        "pressure": 1, "availablePercent": 70, "gpuAllocBytes": gpu,
    })
    return parse_args(parser, argv)

runner = mock.Mock(return_value=subprocess.CompletedProcess(
    [], 0, '"PerformanceStatistics" = {"Alloc system memory"=1024}', "",
))
sys.argv = [sys.argv[1], "status", "--json"]
with mock.patch.object(argparse.ArgumentParser, "parse_args", parse_with_fixtures):
    with mock.patch.object(subprocess, "run", runner):
        try:
            runpy.run_path(sys.argv[0], run_name="__main__")
        except SystemExit as error:
            assert error.code == 0
        finally:
            runner.assert_not_called()
assert "mem_guard" not in sys.modules
assert importlib.util.find_spec("mem_guard") is None
"""
        result = subprocess.run(
            [sys.executable, "-I", "-B", "-W", "error", "-c", fixture, str(script)],
            cwd=script.parent.parent,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr, "")
        block = json.loads(result.stdout)
        self.assertEqual(block["level"], "ok")
        self.assertIsNone(block["gpuAllocBytes"])
