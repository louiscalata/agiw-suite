"""Telemetry imports and degrades safely when fcntl is unavailable."""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from contextlib import ExitStack
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

_HERE = Path(__file__).resolve().parent

# Runs in a fresh interpreter so this module's own telemetry import is untouched.
_SCRIPT = """
import json, sys
from pathlib import Path
sys.modules["fcntl"] = None  # importing fcntl now raises ImportError, as on Windows
try:
    import fcntl
except ImportError:
    pass
else:
    raise SystemExit("fcntl import did not fail")
import telemetry
lock = Path(sys.argv[1])
print(json.dumps({
    "fcntl": telemetry.fcntl is None,
    "probe": telemetry._probe_lock(lock),
    "drain": telemetry._router_drain_probe(lock),
}))
"""


class TelemetryWithoutFcntlTests(unittest.TestCase):
    def test_bounded_command_without_posix_process_groups(self):
        import bounded_child
        import telemetry

        def run(body, timeout=3):
            return telemetry._bounded_command([sys.executable, "-B", "-c", body], timeout=timeout, limit=2)

        with ExitStack() as stack:
            if os.name != "nt":
                import select

                def peek(fd, size):
                    return (int(bool(select.select([fd], [], [], 0)[0])), 0)

                modules = {"_winapi": SimpleNamespace(PeekNamedPipe=peek), "msvcrt": SimpleNamespace(get_osfhandle=int)}
                stack.enter_context(mock.patch.dict(sys.modules, modules))
                stack.enter_context(
                    mock.patch.object(telemetry.selectors, "DefaultSelector", side_effect=OSError("pipe"))
                )
                windows = SimpleNamespace(name="nt", read=os.read)
                for module in (bounded_child, telemetry):
                    stack.enter_context(mock.patch.object(module, "os", windows))
            self.assertEqual(run("import os; os.write(1, b'ok')"), "ok")
            for body, error in (
                ("raise SystemExit(7)", OSError),
                (r"import os; os.write(1, b'\xff')", UnicodeDecodeError),
                ("print('abc')", ValueError),
                ("import time; time.sleep(10)", TimeoutError),
            ):
                with self.subTest(body=body), self.assertRaises(error):
                    run(body, 0.2 if error is TimeoutError else 3)

    def test_import_succeeds_and_lock_probes_report_unknown(self):
        with tempfile.TemporaryDirectory() as tmp:
            lock = Path(tmp) / "owner.lock"
            lock.write_text("")
            lock.chmod(0o600)
            result = subprocess.run(
                [sys.executable, "-B", "-c", _SCRIPT, str(lock)],
                cwd=_HERE,
                capture_output=True,
                text=True,
                timeout=60,
                check=False,
            )
        self.assertEqual(result.returncode, 0, result.stderr)
        observed = json.loads(result.stdout.strip().splitlines()[-1])
        self.assertEqual(observed, {"fcntl": True, "probe": "unknown", "drain": "unknown"})


if __name__ == "__main__":
    unittest.main()
