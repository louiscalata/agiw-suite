"""Native Monitor Python policy checks require macOS and Swift."""

import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

MONITOR = Path(__file__).resolve().parent / "Monitor.swift"
BEGIN = "// BEGIN MONITOR PYTHON POLICY\n"
END = "// END MONITOR PYTHON POLICY\n"
FAIL_MESSAGE = 'failService("Python 3 is unavailable. Install Python 3, then reopen Inference Monitor.")'


@unittest.skipUnless(sys.platform == "darwin", "native Monitor Python policy requires macOS and Swift")
class MonitorPythonPolicyTests(unittest.TestCase):
    def test_chosen_path_and_launch_observer_source(self):
        source = MONITOR.read_text()
        begin = source.index(BEGIN)
        end = source.index(END)
        self.assertLess(begin, end)
        block = source[begin:end]
        self.assertIn("enum MonitorPythonPolicy", block)
        self.assertIn('"/usr/bin/xcode-select"', block)
        self.assertIn('"-p"', block)
        self.assertIn("FileHandle.nullDevice", block)
        observer_at = source.index("private func launchObserver()")
        observer = source[observer_at : source.index("let script = resources.appendingPathComponent", observer_at)]
        self.assertIn("MonitorPythonPolicy.chosenPath(", observer)
        self.assertIn("MonitorPythonPolicy.activeDeveloperDirectory", observer)
        self.assertIn(FAIL_MESSAGE, observer)
        self.assertNotIn("candidates.first(where:", observer)
        environment = os.environ
        xcode_developer_dir = "/Applications/Xcode.app/Contents/Developer"
        if "DEVELOPER_DIR" not in environment and os.path.isdir(xcode_developer_dir):
            environment = dict(environment, DEVELOPER_DIR=xcode_developer_dir)
        harness = """
func check(_ condition: Bool, _ message: String) {
    if !condition {
        fatalError(message)
    }
}

let candidates = ["/opt/homebrew/bin/python3", "/usr/local/bin/python3", "/usr/bin/python3"]

final class Tally {
    var count = 0
}

let early = Tally()
let homebrew = MonitorPythonPolicy.chosenPath(
    candidates,
    isExecutable: { $0 == "/opt/homebrew/bin/python3" },
    developerDirectory: {
        early.count += 1
        return "/Library/Developer/CommandLineTools"
    }
)
check(homebrew == "/opt/homebrew/bin/python3", "Homebrew first")
check(early.count == 0, "directory closure is not called when an earlier candidate wins")

let local = MonitorPythonPolicy.chosenPath(
    candidates,
    isExecutable: { $0 == "/usr/local/bin/python3" },
    developerDirectory: {
        early.count += 1
        return "/Library/Developer/CommandLineTools"
    }
)
check(local == "/usr/local/bin/python3", "/usr/local second")
check(early.count == 0, "directory closure is not called when /usr/local wins")

let developerRoot = "/Library/Developer/CommandLineTools"
let developerPython = developerRoot + "/usr/bin/python3"
let working = MonitorPythonPolicy.chosenPath(
    candidates,
    isExecutable: { $0 == "/usr/bin/python3" || $0 == developerPython },
    developerDirectory: {
        early.count += 1
        return developerRoot
    }
)
check(working == "/usr/bin/python3", "/usr/bin with a working developer directory")
check(early.count == 1, "directory closure runs for the stub")

let nilDirectory = MonitorPythonPolicy.chosenPath(
    candidates,
    isExecutable: { $0 == "/usr/bin/python3" },
    developerDirectory: {
        early.count += 1
        return nil
    }
)
check(nilDirectory == nil, "stub with nil directory")
check(early.count == 2, "nil directory still consulted the closure")

let emptyDirectory = MonitorPythonPolicy.chosenPath(
    ["/usr/bin/python3"],
    isExecutable: { $0 == "/usr/bin/python3" },
    developerDirectory: { "" }
)
check(emptyDirectory == nil, "stub with empty directory")

let lacking = MonitorPythonPolicy.chosenPath(
    ["/usr/bin/python3"],
    isExecutable: { $0 == "/usr/bin/python3" },
    developerDirectory: { developerRoot }
)
check(lacking == nil, "stub with a directory lacking python3")

let untouched = Tally()
let none = MonitorPythonPolicy.chosenPath(
    candidates,
    isExecutable: { _ in false },
    developerDirectory: {
        untouched.count += 1
        return developerRoot
    }
)
check(none == nil, "nothing executable")
check(untouched.count == 0, "directory closure is not called when nothing is executable")
print("PASS")
"""
        with tempfile.TemporaryDirectory(prefix="agiw-monitor-python-") as directory:
            stage = Path(directory)
            swift = stage / "main.swift"
            swift.write_text("import Foundation\n" + block + "\n" + harness)
            binary = stage / "policy-tests"
            subprocess.run(
                [
                    "xcrun",
                    "swiftc",
                    "-warnings-as-errors",
                    "-target",
                    "arm64-apple-macosx13.0",
                    "-framework",
                    "Foundation",
                    str(swift),
                    "-o",
                    str(binary),
                ],
                env=environment,
                check=True,
            )
            subprocess.run([str(binary)], env=environment, check=True)


if __name__ == "__main__":
    unittest.main()
