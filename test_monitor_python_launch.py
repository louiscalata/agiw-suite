"""Source contract for the isolated host-Python launch used by Monitor."""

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
            r"var environment\s*=\s*ProcessInfo\.processInfo\.environment\s*\n"
            r'\s*for key in environment\.keys\.filter\(\{\s*\$0\.hasPrefix\("PYTHON"\)\s*\}\)\s*\{\s*\n'
            r"\s*environment\.removeValue\(forKey: key\)\s*\n\s*\}",
        )
        self.assertIn('environment["PYTHONUNBUFFERED"] = "1"', source)
        self.assertIn('environment["PYTHONDONTWRITEBYTECODE"] = "1"', source)

    def test_only_the_python_branch_resolves_an_interpreter(self):
        source = Path(__file__).with_name("Monitor.swift").read_text(encoding="utf-8")
        launch = source.split("private func launchObserver()", 1)[1].split("let output = Pipe()", 1)[0]
        before, branches = launch.split('switch Bundle.main.infoDictionary?["AGIWMonitorServer"]', 1)
        rust, python = branches.split('case "rust":', 1)[1].split('case "python":', 1)
        python, invalid = python.split("default:", 1)
        self.assertNotIn("python", (before + rust).lower())
        self.assertIn('appendingPathComponent("bin/agiw-monitor")', rust)
        self.assertIn("file.isRegularFile == true, file.isSymbolicLink == false", rust)
        self.assertIn("process.executableURL = server", rust)
        self.assertIn("MonitorPythonPolicy.chosenPath(", python)
        self.assertIn("MonitorPythonPolicy.activeDeveloperDirectory()", python)
        self.assertIn('appendingPathComponent("server.py")', python)
        self.assertIn("process.executableURL = URL(fileURLWithPath: python)", python)
        self.assertIn("failService(", invalid)
        self.assertIn("return", invalid)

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
