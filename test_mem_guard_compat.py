"""Regression tests for the memory guard entry point."""

import test_support.posix_only  # noqa: F401  (skips this module on Windows)

# isort: split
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
