"""Regression tests for the memory guard entry point."""

import test_support.posix_only  # noqa: F401  (skips this module on Windows)

# isort: split
import errno
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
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

    def test_consumer_group_uses_replacement_labels(self):
        with mock.patch.object(mem_guard, "GROUP_LABELS", {"browser": "Web browsers"}):
            rows = mem_guard.group_consumers([(100, mem_guard.GiB, "Safari")])
        self.assertEqual([(row["group"], row["label"]) for row in rows], [("browser", "Web browsers")])

    def test_pressure_probe_uses_patched_pressure_labels(self):
        probes = mem_guard.Probes(
            sysctl=lambda _name, _size: (2).to_bytes(4, sys.byteorder),
            runner=mock.Mock(side_effect=AssertionError("unexpected command")),
        )
        with mock.patch.object(mem_guard, "PRESSURE_LABEL", {1: "normal"}):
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
        script = Path(mem_guard.__file__).resolve()
        result = subprocess.run(
            [sys.executable, "-I", "-B", "-W", "error", str(script), "--help"],
            cwd=script.parent.parent,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr, "")
        self.assertIn("usage: mem-guard", result.stdout)
