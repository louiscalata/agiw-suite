"""Exercise the one-shot scripts with fake processes, probes and pilot calls."""

import http.client
import inspect
import json
import os
import runpy
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch, sentinel

from agiw import fleet_local_pilot as pilot

PROGRAMS = {
    "tiny-live": "nisi-smoke.mjs",
    "tiny-arithmetic": "tiny-arithmetic.mjs",
    "tiny-extraction": "tiny-extraction.mjs",
}


class PreviewPilotOnceTests(unittest.TestCase):
    def run_case(self, tag, failure=None):
        script = pilot.PILOT / f"{tag}-once.py"
        proc = Mock(pid=42, returncode=None)
        proc.poll.side_effect = lambda: proc.returncode

        def wait(timeout):
            self.assertGreater(timeout, 0)
            if failure == "reap":
                raise subprocess.TimeoutExpired("fake-server", timeout)
            proc.returncode = -15
            return proc.returncode

        proc.wait.side_effect = wait
        port = Mock(return_value=sentinel.port)
        spawn = Mock(return_value=proc)
        rss = Mock(return_value="100")
        get = Mock(return_value={"status": "ok"})
        execute = Mock(return_value={"report": {"outcome": "COMPLETED"}})
        if failure == "port":
            port.side_effect = OSError("no port")
        elif failure == "spawn":
            spawn.side_effect = OSError("launch failed")
        elif failure == "startup":
            rss.side_effect = subprocess.TimeoutExpired("fake-probe", 5)
        elif failure == "health":
            get.side_effect = [{"status": "ok"}, http.client.BadStatusLine("bad response")]
        elif failure == "refused":
            execute.side_effect = pilot.Refused("IDLE_NOT_VERIFIED")

        with tempfile.TemporaryDirectory() as td, patch.dict(os.environ, {"HOME": td}, clear=True):
            evidence = Path(td) / "evidence"
            with patch.object(sys, "path", sys.path.copy()):
                module = runpy.run_path(str(script))
            common = module["c"]
            self.assertIs(common.execute, pilot.execute)
            argv = [script.name, "--model-path", "fake-model", "--llama-server", "fake-server"]
            with (
                patch.object(sys, "argv", argv),
                patch.object(subprocess, "Popen", spawn),
                patch.object(subprocess, "check_output", rss),
                patch.multiple(
                    common,
                    EVIDENCE=evidence,
                    model_metadata=Mock(return_value={"path": "fake-model"}),
                    resolve_server=Mock(return_value="fake-server"),
                    clean_env=Mock(return_value={"HOME": td}),
                    free_port=port,
                    get=get,
                    execute=execute,
                    emit=Mock(),
                ),
            ):
                self.assertEqual(module["main"](), 1 if failure else 0)
            (result,) = evidence.glob(f"{tag}-result-*.json")
            record = json.loads(result.read_text(encoding="utf-8"))
            self.assertTrue(record["finishedUTC"])
            if failure != "port":
                self.assertTrue(spawn.call_args.kwargs["stdout"].closed)
            if failure == "startup":
                self.assertGreater(rss.call_args.kwargs["timeout"], 0)
            if record["inferenceAttempted"]:
                self.assertEqual(Path(record["marker"]).read_text(encoding="utf-8"), record["startedUTC"])
        return record, proc, execute

    def test_success_and_failures_after_launch(self):
        for tag, program in PROGRAMS.items():
            for failure, error in (
                (None, None),
                ("refused", "RefusedError: IDLE_NOT_VERIFIED"),
                ("startup", "TimeoutExpired"),
                ("health", "BadStatusLine"),
            ):
                with self.subTest(tag=tag, failure=failure):
                    record, proc, execute = self.run_case(tag, failure)
                    proc.terminate.assert_called_once_with()
                    proc.wait.assert_called_once()
                    proc.kill.assert_not_called()
                    self.assertEqual(record["pid"], proc.pid)
                    self.assertIs(record["ownedProcessReaped"], True)
                    self.assertEqual(record["ownedProcessExitCode"], -15)
                    if error:
                        self.assertIn(error, record["error"])
                        self.assertNotIn("pilot", record)
                    else:
                        self.assertEqual(record["pilot"], execute.return_value)
                        self.assertNotIn("error", record)
                    if failure in ("startup", "health"):
                        self.assertIs(record["inferenceAttempted"], False)
                        execute.assert_not_called()
                    else:
                        self.assertIs(record["inferenceAttempted"], True)
                        self.assertIn(program, pilot.PROGRAMS)
                        execute.assert_called_once()
                        args, kwargs = execute.call_args
                        call = inspect.signature(pilot.execute).bind(*args, **kwargs)
                        call.apply_defaults()
                        self.assertEqual(call.arguments["mode"], "live")
                        self.assertEqual(call.arguments["url"], f"http://127.0.0.1:{sentinel.port}/v1/chat/completions")
                        self.assertEqual(call.arguments["model"], "agiw-owner-smoke")
                        self.assertEqual(call.arguments["program"], program)

    def test_failures_before_launch_write_result_without_a_process(self):
        for tag in PROGRAMS:
            for failure in ("port", "spawn"):
                with self.subTest(tag=tag, failure=failure):
                    record, proc, execute = self.run_case(tag, failure)
                    self.assertIn("OSError", record["error"])
                    self.assertIs(record["inferenceAttempted"], False)
                    self.assertNotIn("pid", record)
                    proc.terminate.assert_not_called()
                    proc.wait.assert_not_called()
                    execute.assert_not_called()

    def test_reap_timeout_keeps_evidence_and_fails_the_run(self):
        for tag in PROGRAMS:
            with self.subTest(tag=tag):
                record, proc, _ = self.run_case(tag, "reap")
                proc.terminate.assert_called_once_with()
                proc.kill.assert_called_once_with()
                self.assertEqual(proc.wait.call_count, 2)
                self.assertIs(record["ownedProcessReaped"], False)
                self.assertIn("TimeoutExpired", record["reapError"])
                self.assertEqual(record["pilot"]["report"]["outcome"], "COMPLETED")


if __name__ == "__main__":
    unittest.main()
