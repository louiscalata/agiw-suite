"""Loopback-only worker tests. All 'execution' is an injected fake; no inference runs."""

import io
import json
import os
import stat
import subprocess
import tempfile
import threading
import time
import unittest
import uuid
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import Mock, patch
from urllib.error import HTTPError
from urllib.request import ProxyHandler, Request, build_opener

from agiw import fleet_jev
from agiw import windows_worker as ww
from agiw.fleet_local_pilot import NoRedirect, apply_preview_post_verdict, preview_post_text, preview_run_failed
from agiw.windows_worker_receipt_check import validate_job_receipt

ENDPOINT = "http://127.0.0.1:9/v1/chat/completions"
TOKEN = b"k" * 40
COMMIT = "ab01234567" * 4


class WorkerTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.token_file = self.root / "token"
        self.token_file.write_bytes(TOKEN)
        os.chmod(str(self.token_file), 0o600)
        self.receipt_dir = self.root / "receipts"
        self.token = ww.load_token(str(self.token_file))

    def start_server(self, worker):
        server = ww.create_server(worker, self.token, "127.0.0.1", 0)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(lambda: (server.shutdown(), server.server_close(), thread.join()))
        return f"http://127.0.0.1:{server.server_address[1]}"

    def call(self, base, path, data=None, token=None):
        headers = {}
        if token is not None:
            headers["Authorization"] = "Bearer " + token
        body = json.dumps(data).encode() if data is not None else None
        if body is not None:
            headers["Content-Type"] = "application/json"
        req = Request(base + path, data=body, headers=headers, method="POST" if body is not None else "GET")
        opener = build_opener(ProxyHandler({}), NoRedirect())
        try:
            with opener.open(req, timeout=3) as response:
                return response.status, json.loads(response.read())
        except HTTPError as exc:
            return exc.code, json.loads(exc.read())

    def worker(self, execute=None, probe=None, commit=lambda: COMMIT):
        return ww.Worker(
            "m5-macbook-pro",
            "fixture-model",
            ENDPOINT,
            str(self.receipt_dir),
            execute=execute,
            probe=probe,
            commit=commit,
        )

    def job(self, worker="m5-macbook-pro", program="nisi-smoke.mjs"):
        return {
            "job_id": "job-1",
            "route": {"worker": worker, "preanalysis": "local", "reason": "strict-local"},
            "program": program,
        }

    def fake_success(self, **overrides):
        def execute(mode, url, model, source, program="nisi-smoke.mjs", report_store=None, worker_id=None, **_):
            result = {
                "reportStored": True,
                "reportPath": str(self.root / "report.json"),
                "report": {
                    "outcome": "COMPLETED",
                    "reportStored": True,
                    "runId": str(uuid.uuid4()),
                    "storedReportSha256": "a" * 64,
                },
            }
            result.update(overrides)
            return result

        return execute

    def test_401_without_and_wrong_token(self):
        base = self.start_server(self.worker())
        self.assertEqual(self.call(base, "/v1/ready")[0], 401)
        self.assertEqual(self.call(base, "/v1/ready", token="w" * 40)[0], 401)
        self.assertEqual(self.call(base, "/v1/jobs", self.job(), token="w" * 40)[0], 401)
        self.assertEqual(self.call(base, "/v1/jobs", self.job())[0], 401)

    def test_rejected_post_drains_body_and_closes(self):
        # Early refusals must still deliver their response; on Windows an unread body resets the socket.
        import socket
        from urllib.parse import urlsplit

        base = self.start_server(self.worker())
        port = urlsplit(base).port
        body = json.dumps(self.job()).encode() + b" " * 12000
        for _ in range(5):
            with socket.create_connection(("127.0.0.1", port), timeout=3) as s:
                s.sendall(
                    b"POST /v1/jobs HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer "
                    + b"w" * 40
                    + b"\r\nContent-Type: application/json\r\nContent-Length: "
                    + str(len(body)).encode()
                    + b"\r\n\r\n"
                    + body
                )
                data = b""
                while True:
                    chunk = s.recv(4096)
                    if not chunk:
                        break
                    data += chunk
            self.assertTrue(data.startswith(b"HTTP/1.1 401"), data[:40])
            self.assertIn(b"Connection: close", data)

    def test_expected_model_checked_before_execution(self):
        execute = Mock(side_effect=self.fake_success())
        worker = self.worker(execute=execute, probe=lambda: (["fixture-model", "other"], "local"))
        worker.validate_job(dict(self.job(), unknown_field=True))
        worker.validate_job(dict(self.job(), expected_model="fixture-model"))
        with self.assertRaisesRegex(ww.Refused, "MODEL_MISMATCH"):
            worker.run_job(dict(self.job(), expected_model="other"))
        execute.assert_not_called()
        self.assertEqual(worker.ready()["model"], "fixture-model")

    def test_ready_endpoint(self):
        worker = self.worker(probe=lambda: (["fixture-model", "other"], "llama-server"))
        base = self.start_server(worker)
        status, data = self.call(base, "/v1/ready", token=TOKEN.decode())
        self.assertEqual(status, 200)
        self.assertEqual(data["worker_id"], "m5-macbook-pro")
        self.assertEqual(data["commit"], COMMIT)
        self.assertEqual(data["commit_source"], "git")
        self.assertTrue(data["model_ready"])
        self.assertEqual(data["models"], ["fixture-model", "other"])
        self.assertFalse(data["busy"])
        self.assertLessEqual(abs(data["observed_at"] - time.time()), 5)

    def test_git_commit_looked_up_once_at_init(self):
        result = subprocess.CompletedProcess([], 0, stdout=COMMIT + "\n", stderr="")
        with patch.object(ww.subprocess, "run", return_value=result) as run:
            worker = self.worker(probe=lambda: ([], "fixture"), commit=None)
            run.assert_called_once()
            self.assertEqual(run.call_args.args[0], ["git", "-C", str(ww.pilot.ROOT), "rev-parse", "HEAD"])
            options = run.call_args.kwargs
            self.assertEqual(options["env"]["GIT_OPTIONAL_LOCKS"], "0")
            self.assertEqual(options["timeout"], 5)
            self.assertTrue(options["capture_output"])
            self.assertTrue(options["check"])
            for _ in range(2):
                ready = worker.ready()
                self.assertEqual((ready["commit"], ready["commit_source"]), (COMMIT, "git"))
            run.assert_called_once()

    def test_unavailable_commit_is_reported_without_details(self):
        for stdout in ("", COMMIT.upper(), " " + COMMIT, COMMIT + "\nextra"):
            with self.subTest(stdout=stdout):
                result = subprocess.CompletedProcess([], 0, stdout=stdout, stderr="")
                with patch.object(ww.subprocess, "run", return_value=result):
                    ready = self.worker(probe=lambda: ([], "fixture"), commit=None).ready()
                self.assertEqual((ready["commit"], ready["commit_source"]), (None, "unavailable"))
        for error in (
            FileNotFoundError(),
            subprocess.TimeoutExpired("git", 5),
            subprocess.CalledProcessError(1, "git"),
        ):
            with self.subTest(error=type(error)), patch.object(ww.subprocess, "run", side_effect=error):
                ready = self.worker(probe=lambda: ([], "fixture"), commit=None).ready()
                self.assertEqual((ready["commit"], ready["commit_source"]), (None, "unavailable"))
        lookup = Mock(side_effect=RuntimeError("fixture error"))
        ready = self.worker(probe=lambda: ([], "fixture"), commit=lookup).ready()
        self.assertEqual((ready["commit"], ready["commit_source"]), (None, "unavailable"))
        lookup.assert_called_once_with()

    def test_malformed_routes_refused(self):
        worker = self.worker()
        job = self.job()
        route = job["route"]
        invalid = [None, [], {"worker": route["worker"]}]
        invalid += [dict(route, preanalysis=value) for value in (None, 1, "", "Upper", "-local", "local\n", "a" * 65)]
        invalid += [dict(route, reason=value) for value in (None, "two words", "a" * 65)]
        invalid += [dict(route, jev=value) for value in (None, [], {"bad": object()}, {"bad": float("nan")})]
        for bad_route in invalid:
            with self.subTest(route=bad_route), self.assertRaisesRegex(ww.Refused, "^ROUTE_REFUSED$"):
                worker.validate_job(dict(job, route=bad_route))

    def test_jev_limit_is_encoded_byte_count(self):
        worker = self.worker()
        job = self.judged_job()
        size = len(json.dumps(job["route"]["jev"]).encode())
        with patch.object(ww, "JEV_LIMIT", size):
            self.assertEqual(worker.validate_job(job), job["job_id"])
        with patch.object(ww, "JEV_LIMIT", size - 1), self.assertRaisesRegex(ww.Refused, "^ROUTE_REFUSED$"):
            worker.validate_job(job)

    def judged_job(self):
        job = self.job()
        answers = {"plan": {"choice": "reason"}, "underspecified": {"noul": 0}}
        evidence = fleet_jev.preanalyze(job["program"], Mock(return_value={"model": "jev-test", "answers": answers}))
        evidence.pop("status")
        job["route"].update(preanalysis="jev", reason="jev-preanalyzed", jev=evidence)
        return job

    def test_jev_must_match_job_and_questions(self):
        worker = self.worker()
        job = self.judged_job()
        with self.assertRaisesRegex(ww.Refused, "^ROUTE_REFUSED$"):
            worker.validate_job(dict(job, program="tiny-extraction.mjs"))
        job["route"]["jev"]["request"]["questions"]["plan"]["instructions"] = "Something else?"
        with self.assertRaisesRegex(ww.Refused, "^ROUTE_REFUSED$"):
            worker.validate_job(job)

    def test_wrong_worker_and_unknown_program_refused(self):
        base = self.start_server(self.worker(execute=self.fake_success()))
        status, data = self.call(base, "/v1/jobs", self.job(worker="dual-gpu-pc"), token=TOKEN.decode())
        self.assertEqual((status, data["error"]), (400, "ROUTE_REFUSED"))
        status, data = self.call(base, "/v1/jobs", self.job(program="evil.mjs"), token=TOKEN.decode())
        self.assertEqual((status, data["error"]), (400, "PROGRAM_REFUSED"))

    def test_busy_is_409(self):
        entered, release = threading.Event(), threading.Event()

        def blocking(mode, url, model, source, program="nisi-smoke.mjs", report_store=None, worker_id=None, **_):
            entered.set()
            release.wait(3)

        base = self.start_server(self.worker(execute=blocking))
        first = threading.Thread(target=lambda: self.call(base, "/v1/jobs", self.job(), token=TOKEN.decode()))
        first.start()
        self.assertTrue(entered.wait(2))
        status, data = self.call(base, "/v1/jobs", self.job(), token=TOKEN.decode())
        self.assertEqual((status, data["error"]), (409, "BUSY"))
        release.set()
        first.join(3)
        self.assertFalse(first.is_alive())

    def test_success_writes_valid_receipt(self):
        base = self.start_server(self.worker(execute=self.fake_success()))
        status, receipt = self.call(base, "/v1/jobs", self.job(), token=TOKEN.decode())
        self.assertEqual(status, 200)
        self.assertEqual(receipt["outcome"], "COMPLETED")
        self.assertEqual(receipt["schema_version"], 2)
        self.assertEqual(receipt["route"], self.job()["route"])
        self.assertIsNone(receipt["jevPlan"])
        self.assertEqual(receipt["workerCommit"], COMMIT)
        verdict = validate_job_receipt(
            receipt, expected_worker="m5-macbook-pro", expected_model="fixture-model", job_id="job-1", now=time.time()
        )
        self.assertTrue(verdict["valid"], verdict)
        files = list(self.receipt_dir.glob("*.json"))
        self.assertEqual(len(files), 1)
        if os.name == "posix":  # NTFS has no POSIX mode bits; the worker only chmods on POSIX
            self.assertEqual(stat.S_IMODE(files[0].stat().st_mode), 0o600)
        saved = json.loads(files[0].read_text())
        self.assertEqual(saved, receipt)
        self.assertTrue(validate_job_receipt(saved, expected_worker="m5-macbook-pro")["valid"])

    def test_receipt_write_failure_releases_slot(self):
        worker = self.worker(execute=self.fake_success(), probe=lambda: ([], "fixture"))
        error = OSError("receipt write failed")

        def fail_replace(src, dst):
            self.assertTrue(worker.ready()["busy"])
            with self.assertRaises(ww.Busy):
                worker.run_job(self.job())
            raise error

        with patch.object(ww.os, "replace", side_effect=fail_replace) as replace:
            blocked = worker.run_job(self.job())
        replace.assert_called_once()
        self.assertEqual((blocked["outcome"], blocked["reason"]), ("BLOCKED", "RECEIPT_WRITE_FAILED"))
        self.assertNotIn("receiptPath", blocked)
        self.assertIs(blocked["reportStored"], True)
        self.assertFalse(worker.ready()["busy"])
        self.assertEqual(list(self.receipt_dir.iterdir()), [])

        receipt = worker.run_job(dict(self.job(), job_id="job-2"))
        self.assertEqual(receipt["job_id"], "job-2")
        self.assertEqual(receipt["outcome"], "COMPLETED")
        self.assertEqual(json.loads(Path(receipt["receiptPath"]).read_text()), receipt)
        self.assertFalse(worker.ready()["busy"])

    def test_receipt_encoding_failure_releases_slot(self):
        evidence = [object()]
        worker = self.worker(execute=self.fake_success(authorEvidence=evidence))
        with self.assertRaises(TypeError):
            worker.run_job(self.job())
        self.assertFalse(worker.busy)
        self.assertEqual(list(self.receipt_dir.iterdir()), [])
        evidence.clear()
        self.assertEqual(worker.run_job(self.job())["outcome"], "COMPLETED")

    def test_job_setup_failure_releases_slot(self):
        worker = self.worker(execute=self.fake_success())
        with patch.object(ww.pilot, "model_timeout_s", side_effect=ww.pilot.Refused("MODEL_TIMEOUT_INVALID")):
            with self.assertRaises(ww.pilot.Refused):
                worker.run_job(self.job())
        self.assertFalse(worker.busy)
        self.assertFalse(self.receipt_dir.exists())
        self.assertEqual(worker.run_job(self.job())["outcome"], "COMPLETED")

    def test_receipt_copies_only_validated_route_fields_and_jev(self):
        job = self.judged_job()
        expected = self.judged_job()["route"]
        execute = Mock(side_effect=self.fake_success())
        worker = self.worker(execute=execute, commit=lambda: None)
        receipt = worker.run_job(job)
        job["route"]["jev"]["request"].clear()
        self.assertEqual(execute.call_args.kwargs["route"], expected)
        self.assertEqual(receipt["route"], expected)
        self.assertIsNone(receipt["workerCommit"])
        saved = json.loads(Path(receipt["receiptPath"]).read_text())
        self.assertEqual(saved["route"], expected)

    def test_failed_job_receipt_is_not_completed(self):
        def failing(mode, url, model, source, program="nisi-smoke.mjs", report_store=None, worker_id=None, **_):
            raise RuntimeError("fixture failure")

        base = self.start_server(self.worker(execute=failing))
        status, receipt = self.call(base, "/v1/jobs", self.job(), token=TOKEN.decode())
        self.assertEqual(status, 200)
        self.assertEqual(receipt["outcome"], "BLOCKED")
        self.assertFalse(receipt["reportStored"])

    def test_body_cap(self):
        base = self.start_server(self.worker(execute=self.fake_success()))
        oversized = self.job()
        oversized["payload"] = {"data": "x" * (ww.BODY_LIMIT + 1)}
        self.assertEqual(self.call(base, "/v1/jobs", oversized, token=TOKEN.decode())[0], 413)

    def test_bind_validation(self):
        self.assertEqual(ww.validate_bind("127.0.0.1"), "127.0.0.1")
        with self.assertRaises(ww.Refused):
            ww.validate_bind("0.0.0.0")
        self.assertEqual(ww.validate_bind("0.0.0.0", True), "0.0.0.0")

    def test_weak_and_symlink_token_refused(self):
        if os.name == "posix":  # mode bits are only checked where they exist
            weak = self.root / "weak"
            weak.write_bytes(TOKEN)
            os.chmod(str(weak), 0o644)
            with self.assertRaises(ww.Refused):
                ww.load_token(str(weak))
        link = self.root / "link"
        try:
            link.symlink_to(self.token_file)
        except OSError:  # Windows without symlink privilege
            link = None
        if link is not None:
            with self.assertRaises(ww.Refused):
                ww.load_token(str(link))
        short = self.root / "short"
        short.write_bytes(b"short")
        os.chmod(str(short), 0o600)
        with self.assertRaises(ww.Refused):
            ww.load_token(str(short))
        self.assertEqual(ww.load_token(str(self.token_file)), TOKEN)

    def test_keychain_token_reads_security_cli(self):
        done = subprocess.CompletedProcess([], 0, stdout=TOKEN + b"\n", stderr=b"")
        with patch.object(ww.sys, "platform", "darwin"), patch.object(ww.subprocess, "run", return_value=done) as run:
            self.assertEqual(ww.load_token("keychain:agiw.m5-worker"), TOKEN)
        argv = run.call_args.args[0]
        self.assertEqual(argv[:2], ["/usr/bin/security", "find-generic-password"])
        self.assertEqual(argv[-3:], ["-s", "agiw.m5-worker", "-w"])
        self.assertTrue(run.call_args.kwargs["check"])

    def test_keychain_token_refusals(self):
        with patch.object(ww.sys, "platform", "win32"), self.assertRaises(ww.Refused):
            ww.load_token("keychain:agiw.m5-worker")
        with patch.object(ww.sys, "platform", "darwin"):
            for bad in ("", "a b", "x;id", "../x", "s" * 129):
                with self.assertRaises(ww.Refused):
                    ww.load_token("keychain:" + bad)
            short = subprocess.CompletedProcess([], 0, stdout=b"short\n", stderr=b"")
            with patch.object(ww.subprocess, "run", return_value=short), self.assertRaises(ww.Refused):
                ww.load_token("keychain:agiw.m5-worker")
            missing = subprocess.CalledProcessError(44, ["/usr/bin/security"])
            with (
                patch.object(ww.subprocess, "run", side_effect=missing),
                self.assertRaises(subprocess.CalledProcessError),
            ):
                ww.load_token("keychain:agiw.m5-worker")

    def test_keychain_startup_failure_is_blocked_json(self):
        argv = [
            "--worker-id",
            "m5-macbook-pro",
            "--token-file",
            "keychain:agiw.m5-worker",
            "--model-endpoint",
            ENDPOINT,
            "--model",
            "fixture-model",
            "--receipt-dir",
            str(self.receipt_dir),
        ]
        failures = (
            subprocess.CalledProcessError(44, ["/usr/bin/security"]),
            subprocess.TimeoutExpired(["/usr/bin/security"], 15),
        )
        for exc in failures:
            with self.subTest(exc=type(exc).__name__):
                out, err = io.StringIO(), io.StringIO()
                with (
                    patch.object(ww.sys, "platform", "darwin"),
                    patch.object(ww.subprocess, "run", side_effect=exc),
                    redirect_stdout(out),
                    redirect_stderr(err),
                ):
                    code = ww.main(argv)
                self.assertEqual(code, 2)
                self.assertEqual(json.loads(out.getvalue()), {"outcome": "BLOCKED", "reason": "KEYCHAIN_READ_FAILED"})
                self.assertNotIn("Traceback", err.getvalue())

    def test_receipt_write_failure_releases_the_slot(self):
        worker = self.worker(execute=self.fake_success())
        base = self.start_server(worker)
        real = ww.write_receipt
        state = {"n": 0}

        def fail_once(directory, receipt):
            state["n"] += 1
            if state["n"] == 1:
                raise OSError("disk full")
            return real(directory, receipt)

        with patch.object(ww, "write_receipt", side_effect=fail_once):
            status, body = self.call(base, "/v1/jobs", self.job(), token=TOKEN.decode())
        self.assertEqual((status, body["outcome"], body["reason"]), (200, "BLOCKED", "RECEIPT_WRITE_FAILED"))
        checked = validate_job_receipt(
            body,
            expected_worker="m5-macbook-pro",
            expected_model="fixture-model",
            job_id="job-1",
            now=body["finished_unix"],
        )
        self.assertTrue(checked["valid"], checked)
        self.assertFalse(worker.busy)
        self.assertFalse(worker._lock.locked())
        status, body = self.call(base, "/v1/jobs", self.job(), token=TOKEN.decode())
        self.assertEqual((status, body["outcome"]), (200, "COMPLETED"))

    def test_receipt_path_cleared_when_persist_fails(self):
        worker = self.worker(execute=self.fake_success())
        steps = ["fsync", "replace"]
        if os.name == "posix":
            steps.append("fchmod")
        for name in steps:
            with self.subTest(name=name):
                with patch.object(ww.os, name, side_effect=OSError("disk full")):
                    receipt = worker.run_job(self.job())
                self.assertEqual((receipt["outcome"], receipt.get("reason")), ("BLOCKED", "RECEIPT_WRITE_FAILED"))
                self.assertNotIn("receiptPath", receipt)
                self.assertEqual(list(self.receipt_dir.glob("*.json")), [])

    def test_authorized_uses_constant_time_compare(self):
        self.assertTrue(ww.authorized("Bearer " + TOKEN.decode(), TOKEN))
        self.assertFalse(ww.authorized("bearer " + TOKEN.decode(), TOKEN))
        self.assertFalse(ww.authorized("Bearer " + "k" * 39, TOKEN))

    def test_preview_job_without_jev_task_omits_jev_post(self):
        receipt = self.worker(execute=self.fake_success()).run_job(self.job())
        self.assertEqual(receipt["outcome"], "COMPLETED")
        self.assertNotIn("jevPost", receipt)
        self.assertEqual(receipt["modelTimeoutS"], 30)

    def test_preview_jev_post_uses_jev_task_cli(self):
        script = self.root / "fake_jev_task.py"
        script.write_text(
            "\n".join(
                [
                    "import json, sys",
                    "argv = sys.argv[1:]",
                    "open(__file__ + '.calls', 'a', encoding='utf-8').write(json.dumps(argv) + chr(10))",
                    "phase = argv[0] if argv else ''",
                    "if phase == 'post':",
                    "    print(json.dumps({'status': 'ok', 'verdict': 'READY'}))",
                    "    raise SystemExit(0)",
                    "raise SystemExit('unexpected ' + phase)",
                    "",
                ]
            ),
            encoding="utf-8",
        )
        for program in ("nisi-smoke.mjs", "tiny-arithmetic.mjs", "tiny-extraction.mjs"):
            with self.subTest(program=program):
                calls = Path(str(script) + ".calls")
                if calls.exists():
                    calls.unlink()
                worker = ww.Worker(
                    "m5-macbook-pro",
                    "fixture-model",
                    ENDPOINT,
                    str(self.receipt_dir),
                    execute=self.fake_success(
                        authorEvidence=[{"status": "RESPONSE_VALIDATED", "finishReason": "stop"}]
                    ),
                    commit=lambda: COMMIT,
                    jev_task=str(script),
                    jev_task_timeout=5,
                )
                receipt = worker.run_job(self.job(program=program))
                self.assertEqual(receipt["outcome"], "COMPLETED")
                self.assertEqual(receipt["jevPost"]["status"], "ok")
                self.assertEqual(receipt["jevPost"]["verdict"], "READY")
                self.assertIn("inputSha256", receipt["jevPost"])
                self.assertIn("inputChars", receipt["jevPost"])
                self.assertIsInstance(receipt["jevPost"]["truncated"], bool)
                argv = json.loads(calls.read_text(encoding="utf-8").splitlines()[-1])
                self.assertEqual(argv[0], "post")
                self.assertIn("--text", argv)
                self.assertIn("--driver", argv)
                self.assertEqual(argv[argv.index("--driver") + 1], "never")
                self.assertIn("--kind", argv)
                self.assertEqual(argv[argv.index("--kind") + 1], "review")
                saved = json.loads(Path(receipt["receiptPath"]).read_text())
                self.assertEqual(saved["jevPost"], receipt["jevPost"])

    def test_preview_jev_post_failure_stays_advisory(self):
        def boom(_text):
            raise RuntimeError("analyzer exploded")

        worker = self.worker(execute=self.fake_success())
        worker._jev_analyzers = lambda: (lambda _t: {"status": "ok", "plan": "direct"}, boom)
        receipt = worker.run_job(self.job(program="tiny-arithmetic.mjs"))
        self.assertEqual(receipt["outcome"], "COMPLETED")
        self.assertEqual(receipt["jevPost"]["status"], "unavailable")
        self.assertEqual(receipt["jevPost"]["errorCode"], "JEV_ANALYZER_ERROR")
        self.assertEqual(receipt["jevPost"]["stage"], "post")

    def test_preview_jev_post_timeout_is_unavailable(self):
        def timeout(_text):
            raise TimeoutError("jev-task post timed out")

        worker = self.worker(execute=self.fake_success())
        worker._jev_analyzers = lambda: (lambda _t: {"status": "ok", "plan": "direct"}, timeout)
        receipt = worker.run_job(self.job(program="tiny-extraction.mjs"))
        self.assertEqual(receipt["outcome"], "COMPLETED")
        self.assertEqual(receipt["jevPost"]["status"], "unavailable")
        self.assertEqual(receipt["jevPost"]["errorCode"], "JEV_TIMEOUT")

    def test_preview_execute_failure_records_post_not_run(self):
        def failing(mode, url, model, source, program="nisi-smoke.mjs", report_store=None, worker_id=None, **_):
            raise RuntimeError("fixture failure")

        worker = self.worker(execute=failing)
        worker._jev_analyzers = lambda: (
            lambda _t: {"status": "ok", "plan": "direct"},
            lambda _t: {"status": "ok", "verdict": "READY"},
        )
        receipt = worker.run_job(self.job())
        self.assertEqual(receipt["outcome"], "BLOCKED")
        self.assertEqual(receipt["jevPost"], {"status": "not_run", "reason": "job blocked before post-analysis"})

    def test_preview_jev_post_flags_failed_run_even_when_analyzer_says_ok(self):
        worker = self.worker(
            execute=self.fake_success(
                childExitCode=1,
                report={
                    "outcome": "FAILED",
                    "reportStored": True,
                    "runId": "fail-run",
                    "storedReportSha256": "b" * 64,
                    "candidate": {"files": [{"path": "answer.json", "content": '{"answer": 41}'}]},
                    "stages": [
                        {
                            "stage": "tests",
                            "status": "FAIL",
                            "evidence": {
                                "assertionsExecuted": 1,
                                "assertionsPassed": 0,
                                "failures": ["answer was 41, expected 42"],
                            },
                        }
                    ],
                },
            )
        )
        worker._jev_analyzers = lambda: (
            lambda _t: {"status": "ok", "plan": "direct"},
            lambda _t: {"status": "ok", "verdict": "OK"},
        )
        receipt = worker.run_job(self.job(program="tiny-arithmetic.mjs"))
        self.assertEqual(receipt["outcome"], "FAILED")
        self.assertEqual(receipt["jevPost"]["status"], "ok")
        self.assertEqual(receipt["jevPost"]["verdict"], "FLAGGED")


class RepoPatchJobTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.directory = temp.name
        self.route = {"worker": "m5-macbook-pro", "preanalysis": "local", "reason": "strict-local"}
        self.job = {
            "job_id": "patch",
            "route": self.route,
            "program": "repo-patch",
            "payload": {
                "repo": "github.com/example/project",
                "commit": COMMIT,
                "allowlist": ["README.md"],
                "task": "Fix typo",
                "max_diff_bytes": 1024,
            },
        }

    def worker(self, **kwargs):
        return ww.Worker("m5-macbook-pro", "fixture", ENDPOINT, self.directory, commit=lambda: COMMIT, **kwargs)

    def test_model_timeout_matches_patcher_and_receipt(self):
        mac = "m5-macbook-pro"
        lane = "monterey-mac-pro"
        for worker_id, override, job_timeout, payload_timeout, timeout in (
            (mac, None, None, None, 600),
            ("dual-gpu-pc", None, None, 120, 120),
            (lane, None, None, 120, 840),
            (lane, 30, None, 120, 30),
            (mac, 20, None, None, 20),
            (lane, 20, 10, 120, 10),
        ):
            worker = ww.Worker(
                worker_id, "fixture", ENDPOINT, self.directory, model_timeout_s=override, commit=lambda: COMMIT
            )
            payload = self.job["payload"].copy()
            if payload_timeout is not None:
                payload["timeout_seconds"] = payload_timeout
            job = dict(self.job, route=dict(self.route, worker=worker_id), payload=payload)
            if job_timeout is not None:
                job["model_timeout_s"] = job_timeout
            with (
                self.subTest(worker=worker_id, timeout=timeout),
                patch.object(ww.fleet_repo_patch, "chat_patcher") as patcher,
                patch.object(ww.fleet_repo_patch, "run", side_effect=RuntimeError("stop before checkout")),
            ):
                receipt = worker.run_job(job)
                self.assertEqual(receipt["modelTimeoutS"], timeout)
                self.assertEqual(patcher.call_args.args[2], timeout)

    @patch.object(ww.fleet_repo_patch, "run", side_effect=AssertionError("unexpected checkout"))
    def test_direct_patch_timeout_is_bounded(self, _run):
        for timeout in (True, 0, 901):
            with self.subTest(timeout=timeout), self.assertRaisesRegex(ww.fleet_repo_patch.Refused, "TIMEOUT_REFUSED"):
                ww.fleet_repo_patch.execute_job(
                    self.job["payload"], model_endpoint=ENDPOINT, model="fixture", model_timeout_s=timeout
                )

    def test_preview_post_links_to_itself_after_repo_patch(self):
        def repo_patch(payload, *, jev_pre, jev_post, **kwargs):
            jev_pre("plan")
            jev_post("review")
            return {}

        worker = self.worker(jev_task=__file__, repo_patch=repo_patch, execute=lambda *a, **kw: {})
        with patch.object(
            ww.fleet_jev_task.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "", "")
        ) as run:
            worker.run_job(self.job)
            worker.run_job({"job_id": "preview", "route": self.route, "program": "nisi-smoke.mjs"})
        pre, post, preview = [c.args[0] for c in run.call_args_list]
        self.assertEqual(post[post.index("--pre-id") + 1], pre[pre.index("--id") + 1])
        self.assertEqual(preview[preview.index("--pre-id") + 1], preview[preview.index("--id") + 1])


class PreviewPostTextTests(unittest.TestCase):
    def test_omits_paths_and_includes_allowlisted_fields(self):
        text = preview_post_text(
            "tiny-arithmetic.mjs",
            {
                "reportPath": "/secret/report.json",
                "reportStorePath": "/secret/store/run.json",
                "childExitCode": 0,
                "report": {
                    "outcome": "COMPLETED",
                    "code": None,
                    "reportStored": True,
                    "stages": [
                        {"stage": "author", "status": "PASS"},
                        {"stage": "tests", "status": "PASS"},
                        {"path": "/secret/skip-me"},
                    ],
                },
                "authorEvidence": [
                    {
                        "status": "RESPONSE_VALIDATED",
                        "finishReason": "stop",
                        "outputSample": '{"answer":42}',
                    }
                ],
            },
        )
        self.assertIn("program: tiny-arithmetic.mjs", text)
        self.assertIn(
            "acceptance: Exactly one integer answer field equal to six multiplied by seven.",
            text,
        )
        self.assertIn("outcome: COMPLETED", text)
        self.assertIn("childExitCode: 0", text)
        self.assertIn("stage author: PASS", text)
        self.assertIn("stage tests: PASS", text)
        self.assertIn("RESPONSE_VALIDATED", text)
        self.assertIn('\\"answer\\":42', text)
        self.assertNotIn("/secret/", text)
        self.assertTrue(text.endswith("\n"))

    def test_sanitizes_control_characters_and_ignores_non_dict_result(self):
        text = preview_post_text("nisi-smoke.mjs", "not-a-dict")
        self.assertIn("program: nisi-smoke.mjs", text)
        self.assertIn(
            "acceptance: Create retry-config.json with exactly backoff exponential, maxRetries 3 and retryDelayMs 250.",
            text,
        )
        self.assertIn("outcome:", text)
        self.assertIn("code:", text)
        self.assertNotIn("childExitCode", text)
        self.assertTrue(text.endswith("\n"))
        dirty = preview_post_text(
            "tiny-extraction.mjs",
            {"report": {"outcome": "FAILED", "code": "BAD\nPATH:/tmp/x"}, "childExitCode": False},
        )
        self.assertIn("outcome: FAILED", dirty)
        self.assertIn("code: BAD PATH:/tmp/x", dirty)
        self.assertNotIn("childExitCode", dirty)
        self.assertIn("acceptance:", dirty)

    def _clean_result(self):
        return {
            "childExitCode": 0,
            "report": {
                "outcome": "COMPLETED",
                "candidate": {"files": [{"path": "answer.json", "content": '{"answer": 42}'}]},
                "stages": [
                    {
                        "stage": "tests",
                        "status": "PASS",
                        "evidence": {
                            "assertionsExecuted": 1,
                            "assertionsPassed": 1,
                            "failures": [],
                        },
                    },
                    {
                        "stage": "review",
                        "status": "PASS",
                        "evidence": {
                            "findings": [],
                            "summary": "Deterministic arithmetic check, not independent LLM review.",
                        },
                    },
                ],
            },
        }

    def test_clean_run_projects_file_and_assertion_evidence(self):
        text = preview_post_text("tiny-arithmetic.mjs", self._clean_result())
        self.assertIn('file answer.json: {"answer": 42}', text)
        self.assertIn("stage tests: PASS assertionsExecuted=1 assertionsPassed=1 failures=0", text)
        self.assertIn("stage review: PASS findings=0", text)
        self.assertIn("summary: Deterministic arithmetic check, not independent LLM review.", text)
        self.assertNotIn("/secret/", text)
        self.assertFalse(preview_run_failed(self._clean_result()))

    def test_unbacked_run_omits_file_and_assertion_evidence(self):
        result = {
            "childExitCode": 0,
            "report": {
                "outcome": "COMPLETED",
                "stages": [{"stage": "tests", "status": "PASS"}],
            },
        }
        text = preview_post_text("tiny-arithmetic.mjs", result)
        self.assertIn("outcome: COMPLETED", text)
        self.assertIn("stage tests: PASS", text)
        self.assertNotIn("file ", text)
        self.assertNotIn("assertionsExecuted=", text)
        self.assertFalse(preview_run_failed(result))

    def test_failed_run_projects_failure_evidence(self):
        result = {
            "childExitCode": 1,
            "report": {
                "outcome": "FAILED",
                "candidate": {"files": [{"path": "answer.json", "content": '{"answer": 41}'}]},
                "stages": [
                    {
                        "stage": "tests",
                        "status": "FAIL",
                        "evidence": {
                            "assertionsExecuted": 1,
                            "assertionsPassed": 0,
                            "failures": ["answer was 41, expected 42"],
                        },
                    }
                ],
            },
        }
        text = preview_post_text("tiny-arithmetic.mjs", result)
        self.assertIn("outcome: FAILED", text)
        self.assertIn("childExitCode: 1", text)
        self.assertIn('file answer.json: {"answer": 41}', text)
        self.assertIn("stage tests: FAIL assertionsExecuted=1 assertionsPassed=0 failures=1", text)
        self.assertIn("failure: answer was 41, expected 42", text)
        self.assertTrue(preview_run_failed(result))

    def test_candidate_paths_must_be_a_single_component(self):
        text = preview_post_text(
            "tiny-arithmetic.mjs",
            {
                "report": {
                    "outcome": "COMPLETED",
                    "candidate": {
                        "files": [
                            {"path": "/secret/home/answer.json", "content": '{"answer": 42}'},
                            {"path": "..\\..\\keys.txt", "content": "secret"},
                        ]
                    },
                }
            },
        )
        self.assertNotIn("file answer.json:", text)
        self.assertNotIn("/secret/", text)
        self.assertNotIn("keys.txt", text)

    def test_apply_preview_post_verdict_flags_failures_only(self):
        ok = {"status": "ok", "verdict": "OK", "inputChars": 10}
        self.assertEqual(apply_preview_post_verdict(ok, self._clean_result())["verdict"], "OK")
        flagged = {"status": "ok", "verdict": "FLAGGED", "inputChars": 10}
        self.assertEqual(
            apply_preview_post_verdict(flagged, self._clean_result())["verdict"],
            "FLAGGED",
        )
        failed = {
            "report": {"outcome": "FAILED", "stages": [{"stage": "tests", "status": "FAIL"}]},
            "childExitCode": 1,
        }
        self.assertEqual(apply_preview_post_verdict(ok, failed)["verdict"], "FLAGGED")
        unavailable = {"status": "unavailable", "errorCode": "JEV_TIMEOUT"}
        self.assertIs(apply_preview_post_verdict(unavailable, failed), unavailable)


if __name__ == "__main__":
    unittest.main()
