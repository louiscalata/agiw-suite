"""Source contract for the isolated host-Python launch used by Monitor."""

import re
import subprocess
import sys
import unittest
from pathlib import Path


class MonitorPythonLaunchTests(unittest.TestCase):
    def test_launch_is_isolated_and_strips_inherited_python_variables(self):
        source = Path(__file__).with_name("Monitor.swift").read_text(encoding="utf-8")
        self.assertRegex(
            source,
            r'process\.arguments\s*=\s*\["-I",\s*"-B",\s*"-u",\s*script\.path',
        )
        self.assertRegex(
            source,
            r'var environment\s*=\s*ProcessInfo\.processInfo\.environment\s*\n'
            r'\s*for key in environment\.keys\.filter\(\{\s*\$0\.hasPrefix\("PYTHON"\)\s*\}\)\s*\{\s*\n'
            r'\s*environment\.removeValue\(forKey: key\)\s*\n\s*\}',
        )
        self.assertIn('environment["PYTHONUNBUFFERED"] = "1"', source)
        self.assertIn('environment["PYTHONDONTWRITEBYTECODE"] = "1"', source)

    def test_server_imports_sibling_modules_under_isolated_python(self):
        server = Path(__file__).with_name("server.py")
        result = subprocess.run(
            [sys.executable, "-I", "-B", str(server), "--help"],
            cwd=server.parent,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("usage: server.py", result.stdout)


if __name__ == "__main__":
    unittest.main()
