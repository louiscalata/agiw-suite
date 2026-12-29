"""Router client tests: all HTTP stays on loopback and every job execute is injected."""

import io
import json
import os
import subprocess
import tempfile
import threading
import time
import unittest
import uuid
from contextlib import redirect_stderr, redirect_stdout
from io import BytesIO
from pathlib import Path
from unittest.mock import Mock, call, patch
from urllib.error import HTTPError
from urllib.request import Request

from agiw import fleet_jev as jev
from agiw import fleet_router_client as rc
from agiw import windows_worker as ww

TOKEN = b"r" * 40


class RouterClientTests(unittest.TestCase):
    def setUp(self):
        td = tempfile.TemporaryDirectory()
        self.addCleanup(td.cleanup)
        self.root = Path(td.name)
        self.token_file = self.root / "token"
        self.token_file.write_bytes(TOKEN)
        os.chmod(str(self.token_file), 0o600)

    def fake_execute(self, stored=True):
        def execute(mode, url, model, source, program="nisi-smoke.mjs", report_store=None, worker_id=None, **_):
            rid = str(uuid.uuid4())
            path = self.root / (rid + ".json")
            return {
                "reportStored": stored,
                "reportPath": str(path),
                "report": {
                    "outcome": "COMPLETED" if stored else "BLOCKED",
                    "runId": rid,
                    "reportStored": stored,
                    "storedReportSha256": "b" * 64,
                },
            }

        return execute

    def start_worker(self, name="m5-macbook-pro", stored=True, execute=None):
        worker = ww.Worker(
            name,
            "fixture-model",
            "http://127.0.0.1:9/v1/chat/completions",
            str(self.root / "receipts"),
            execute=self.fake_execute(stored) if execute is None else execute,
            probe=lambda: (["fixture-model"], "llama-server"),
            commit=lambda: "a" * 40,
        )
        server = ww.create_server(worker, TOKEN)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(lambda: (server.shutdown(), server.server_close(), thread.join()))
        return server.server_address[1]

    def config(self, port, allow_lan=False, token_file=None, host="127.0.0.1"):
        row = {"url": f"http://{host}:{port}", "token_file": str(token_file or self.token_file)}
        if allow_lan:
            row["allow_lan"] = True
        path = self.root / f"config-{len(list(self.root.glob('config-*.json')))}.json"
        path.write_text(json.dumps({"workers": {"m5-macbook-pro": row}}))
        return str(path)

    def client(self, path):
        workers, _ = rc.load_workers(path)
        return rc.FleetRouterClient(workers, jev_preanalysis="off")

    def test_picks_forwarded_loopback_worker(self):
        port = self.start_worker()
        client = self.client(self.config(port))
        result = client.run("job-1")
        self.assertEqual(result["outcome"], "COMPLETED")
        self.assertEqual(result["worker"], "m5-macbook-pro")
        self.assertEqual(result["job_id"], "job-1")
        self.assertTrue(result["reportStored"])
        self.assertTrue(result["report_path"].endswith(".json"))
        receipt = json.loads(Path(result["receipt_path"]).read_text())
        self.assertEqual(
            receipt["route"], {"worker": "m5-macbook-pro", "preanalysis": "local", "reason": "strict-local"}
        )
        self.assertEqual(receipt["workerCommit"], "a" * 40)

    def test_router_requires_known_idle_state_before_jev_or_dispatch(self):
        worker = "m5-macbook-pro"
        for fields in ({}, {"busy": None}, {"busy": 0}, {"busy": "false"}, {"busy": True}):
            with self.subTest(fields=fields):
                judge = Mock()
                client = rc.FleetRouterClient({worker: {}}, judge=judge)
                client.request = Mock(return_value=(200, {"worker_id": worker, "model_ready": True, **fields}))
                self.assertEqual(
                    client.run("job"),
                    {"outcome": "BLOCKED", "reason": "no-verified-local-worker", "worker": None, "job_id": "job"},
                )
                client.request.assert_called_once_with(worker, "GET", "/v1/ready")
                judge.assert_not_called()

    def test_refresh_readiness_after_slow_preanalysis(self):
        worker = "m5-macbook-pro"
        ready = {"worker_id": worker, "busy": False, "model_ready": True}
        for delay, busy, methods in (
            (30, False, ["GET", "POST"]),
            (31, False, ["GET", "GET", "POST"]),
            (31, True, ["GET", "GET"]),
        ):
            with self.subTest(delay=delay, busy=busy):
                clock = Mock(side_effect=[100, 100 + delay, 100 + delay, 100 + delay])
                client = rc.FleetRouterClient({worker: {}}, now_fn=clock)
                replies = [(200, ready)]
                if delay > 30:
                    replies.append((200, dict(ready, busy=busy)))
                client.request = Mock(side_effect=[*replies, (409, {})])
                with patch.object(jev, "preanalyze", return_value={"status": "ok"}) as pre:
                    result = client.run("job")
                pre.assert_called_once()
                self.assertEqual([c.args[1] for c in client.request.call_args_list], methods)
                self.assertEqual(result["reason"], "no-verified-local-worker" if busy else "DISPATCH_REFUSED")

    def test_reroute_checks_worker_model(self):
        first, second = "m5-macbook-pro", "dual-gpu-pc"
        for fields, allowed in (
            ({"model": "B", "models": ["A", "B"]}, False),
            ({"models": ["B"]}, False),
            ({"models": ["A", "B"]}, False),
            ({}, False),
            ({"models": ["A"]}, True),
            ({"model": "A", "models": ["A", "B"]}, True),
        ):
            with self.subTest(fields=fields):
                client = rc.FleetRouterClient(
                    {first: {}, second: {"model": "A"}},
                    now_fn=iter([100, 131, 131, 131]).__next__,
                    jev_preanalysis="off",
                )
                ready = {"worker_id": first, "model_ready": True, "busy": False}
                other = dict(ready, worker_id=second, model="A")
                client.request = Mock(
                    side_effect=[
                        (200, ready),
                        (200, other),
                        (200, dict(ready, busy=True)),
                        (200, dict(ready, worker_id=second, **fields)),
                        (409, {}),
                    ]
                )
                result = client.run("job")
                if allowed:
                    self.assertEqual(client.request.call_args.args[3]["expected_model"], "A")
                else:
                    self.assertEqual(result["reason"], "no-verified-local-worker")
                    self.assertEqual(client.request.call_count, 4)

    def test_expired_route_uses_fresh_worker_settings(self):
        first, second = "m5-macbook-pro", "dual-gpu-pc"
        workers = {first: {"model_timeout_s": 10}, second: {"model_timeout_s": 20}}
        clock = Mock(side_effect=[100, 131, 131, 131])
        client = rc.FleetRouterClient(workers, now_fn=clock)
        ready = (200, {"worker_id": second, "busy": False, "model_ready": True})
        client.request = Mock(
            side_effect=[
                (200, {"worker_id": first, "busy": False, "model_ready": True}),
                ready,
                (503, {}),
                ready,
                (409, {}),
            ]
        )
        with patch.object(jev, "preanalyze", return_value={"status": "ok"}) as pre:
            client.run("job")
        pre.assert_called_once()
        name, method, _, body = client.request.call_args.args
        self.assertEqual((name, method, body["route"]["worker"], body["model_timeout_s"]), (second, "POST", second, 20))

    def test_required_jev_preanalysis_controls_dispatch_and_stored_receipt(self):
        worker = "m5-macbook-pro"
        program = "tiny-arithmetic.mjs"
        execute = Mock(wraps=self.fake_execute())
        judge = Mock(
            side_effect=[
                {"model": jev.JEV_MODEL, "answers": {"plan": {"choice": "direct"}, "underspecified": {"noul": value}}}
                for value in (0.5, 0.49)
            ]
        )
        workers, _ = rc.load_workers(self.config(self.start_worker(execute=execute)))
        client = rc.FleetRouterClient(workers, judge=judge)
        client.request = Mock(wraps=client.request)
        trace = Mock()
        trace.attach_mock(client.request, "request")
        trace.attach_mock(judge, "judge")
        state = jev.task_state(program)
        questions = jev.plan_questions()
        readiness = call.request(worker, "GET", "/v1/ready")
        preanalysis = call.judge(state, questions)

        self.assertEqual(
            client.run("blocked", program),
            {
                "outcome": "BLOCKED",
                "reason": "JEV_PREANALYSIS_FAILED:JEV_UNDERSPECIFIED",
                "worker": worker,
                "job_id": "blocked",
            },
        )
        self.assertEqual(trace.mock_calls, [readiness, preanalysis])
        execute.assert_not_called()
        self.assertEqual(list((self.root / "receipts").glob("*.json")), [])

        result = client.run("accepted", program)
        self.assertEqual((result["outcome"], result["worker"], result["job_id"]), ("COMPLETED", worker, "accepted"))
        self.assertIs(result["reportStored"], True)
        execute.assert_called_once()
        body = client.request.call_args.args[3]
        self.assertEqual(
            trace.mock_calls,
            [readiness, preanalysis, readiness, preanalysis, call.request(worker, "POST", "/v1/jobs", body)],
        )
        self.assertEqual((body["job_id"], body["program"]), ("accepted", program))
        self.assertEqual(body["route"]["jev"]["request"], {"state": state, "questions": questions})
        self.assertEqual(execute.call_args.kwargs["route"], body["route"])
        receipt_path = Path(result["receipt_path"])
        self.assertEqual(list((self.root / "receipts").glob("*.json")), [receipt_path])
        receipt = json.loads(receipt_path.read_text())
        self.assertEqual((receipt["job_id"], receipt["worker_id"], receipt["program"]), ("accepted", worker, program))
        self.assertEqual(receipt["route"], body["route"])
        self.assertEqual(receipt["route"]["preanalysis"], "jev")

    def test_unreachable_worker_not_selected(self):
        # Reserve then release a port so nothing is listening there.
        import socket

        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            closed_port = sock.getsockname()[1]
        client = self.client(self.config(closed_port))
        result = client.run("job-1")
        self.assertEqual(result["outcome"], "BLOCKED")
        self.assertEqual(result["reason"], "no-verified-local-worker")

    def test_401_worker_not_selected(self):
        port = self.start_worker()
        other = self.root / "other-token"
        other.write_bytes(b"z" * 40)
        os.chmod(str(other), 0o600)
        client = self.client(self.config(port, token_file=other))
        result = client.run("job-1")
        self.assertEqual(result["outcome"], "BLOCKED")
        self.assertEqual(result["reason"], "no-verified-local-worker")

    def test_closes_http_error_bodies_at_router_refusal_boundaries(self):
        worker = "m5-macbook-pro"
        ready = (200, {"worker_id": worker, "model_ready": True, "busy": False})
        for method, path, status, reason in (
            ("GET", "/v1/ready", 401, "no-verified-local-worker"),
            ("POST", "/v1/jobs", 503, "DISPATCH_FAILED"),
        ):
            with self.subTest(method=method):
                body = BytesIO(b"response")
                error = HTTPError("http://127.0.0.1:9" + path, status, "fixture", None, body)
                client = rc.FleetRouterClient({worker: {}}, jev_preanalysis="off")
                client.request = Mock(side_effect=[error] if method == "GET" else [ready, error])
                self.assertEqual(
                    client.run("job"),
                    {
                        "outcome": "BLOCKED",
                        "reason": reason,
                        "worker": None if method == "GET" else worker,
                        "job_id": "job",
                    },
                )
                self.assertTrue(body.closed)
                self.assertEqual(client.request.call_args_list[0], call(worker, "GET", "/v1/ready"))
                self.assertEqual(client.request.call_count, 1 if method == "GET" else 2)
                self.assertEqual(client.request.call_args.args[:3], (worker, method, path))

    def test_direct_request_caller_can_read_the_http_error_body(self):
        worker = "m5-macbook-pro"
        url = "http://127.0.0.1:9"
        body = BytesIO(b"response")
        error = HTTPError(url + "/v1/ready", 401, "fixture", None, body)
        client = rc.FleetRouterClient({worker: {"url": url, "token": TOKEN}}, opener=Mock(open=Mock(side_effect=error)))
        with error:
            with self.assertRaises(HTTPError) as raised:
                client.request(worker, "GET", "/v1/ready")
            self.assertIs(raised.exception, error)
            self.assertEqual(raised.exception.read(), b"response")
        self.assertTrue(body.closed)

    def test_redirect_refusal_closes_the_original_body(self):
        body = BytesIO(b"fixture")
        response = Mock(wraps=body)
        handler = rc.NoRedirect()
        parent = Mock()
        handler.add_parent(parent)
        request = Request("http://127.0.0.1:9/original")
        with self.assertRaisesRegex(rc.Refused, "^REDIRECT_REFUSED$"):
            handler.http_error_302(request, response, 302, "fixture", {"location": "/ignored"})
        response.close.assert_called_once_with()
        self.assertTrue(body.closed)
        response.read.assert_not_called()
        parent.open.assert_not_called()

    def test_lan_url_rejected_without_allow_lan(self):
        with self.assertRaises(rc.Refused):
            rc.load_workers(self.config(8080, host="203.0.113.5"))
        path = self.config(8080, allow_lan=True, host="203.0.113.5")
        workers, _ = rc.load_workers(path)
        self.assertIn("m5-macbook-pro", workers)

    def test_missing_token_refused(self):
        path = self.root / "config.json"
        path.write_text(json.dumps({"workers": {"m5-macbook-pro": {"url": "http://127.0.0.1:8080"}}}))
        with self.assertRaises(rc.Refused):
            rc.load_workers(str(path))

    def test_keychain_failure_is_blocked_json(self):
        config = self.config(9, token_file="keychain:fixture")
        expected = {"outcome": "BLOCKED", "reason": "ROUTER_INPUT_INVALID", "job_id": "job"}
        for error in (subprocess.CalledProcessError(44, "security"), subprocess.TimeoutExpired("security", 15)):
            out, err = io.StringIO(), io.StringIO()
            with self.subTest(error=type(error).__name__), patch.object(ww, "find_generic_password", side_effect=error):
                with redirect_stdout(out), redirect_stderr(err):
                    code = rc.main(["--config", config, "--job-id", "job"])
                self.assertEqual((code, err.getvalue()), (2, ""))
                self.assertEqual(json.loads(out.getvalue()), expected)

    def test_credential_query_fragment_urls_refused(self):
        for value in (
            "http://u:p@127.0.0.1:8080",
            "http://127.0.0.1:8080?x=1",
            "http://127.0.0.1:8080#x",
            "https://127.0.0.1:8080",
        ):
            with self.subTest(value=value), self.assertRaises(rc.Refused):
                rc.worker_url(value)

    def test_receipt_without_report_stored_is_blocked(self):
        port = self.start_worker(stored=False)
        client = self.client(self.config(port))
        result = client.run("job-1")
        self.assertEqual(result["outcome"], "BLOCKED")
        self.assertIn("RECEIPT_INVALID", result["reason"])

    def test_large_completed_receipt_is_not_a_failed_dispatch(self):
        worker = "m5-macbook-pro"
        now = 1_700_000_000.0
        marker = "x" * 70000

        class Body:
            def __init__(self, payload):
                self.payload = payload
                self.status = 200

            def read(self, amount=-1):
                if amount is None or amount < 0:
                    amount = len(self.payload)
                chunk = self.payload[:amount]
                self.payload = self.payload[amount:]
                return chunk

            def __enter__(self):
                return self

            def __exit__(self, *_exc):
                return False

        class Opener:
            def __init__(self, items):
                self.items = list(items)

            def open(self, _req, timeout=None):
                return self.items.pop(0)

        def client_for(*payloads):
            ready = json.dumps(
                {"worker_id": worker, "model_ready": True, "busy": False, "model": "fixture-model"}
            ).encode()
            return rc.FleetRouterClient(
                {worker: {"url": "http://127.0.0.1:9", "token": TOKEN, "model": "fixture-model"}},
                opener=Opener([Body(ready), *(Body(item) for item in payloads)]),
                now_fn=lambda: now + 1,
                jev_preanalysis="off",
            )

        receipt = {
            "kind": rc.receipts.JOB_KIND,
            "schema_version": rc.receipts.JOB_SCHEMA_VERSION,
            "job_id": "job-large",
            "worker_id": worker,
            "workerCommit": "a" * 40,
            "route": {"worker": worker, "preanalysis": "local", "reason": "strict-local"},
            "model": "fixture-model",
            "program": "nisi-smoke.mjs",
            "outcome": "COMPLETED",
            "reportStored": True,
            "runId": "12345678-1234-1234-1234-123456789abc",
            "reportPath": str(self.root / "report.json"),
            "reportSha256": "b" * 64,
            "started_unix": now - 1,
            "finished_unix": now,
            "artifact": {"name": "patch.diff", "content": marker},
        }
        raw = json.dumps(receipt).encode()
        self.assertGreater(len(raw), 65537)
        seen = []
        real_parse = rc.receipts.parse_receipt

        def spy(data):
            value = real_parse(data)
            if isinstance(value, dict) and isinstance(value.get("artifact"), dict):
                seen.append(value["artifact"].get("content"))
            return value

        with patch.object(rc.receipts, "parse_receipt", side_effect=spy):
            result = client_for(raw).run("job-large")
        self.assertEqual((result["outcome"], result.get("reason")), ("COMPLETED", None))
        self.assertEqual(seen, [marker])

        cut = client_for(raw[:-100]).run("job-cut")
        self.assertEqual((cut["outcome"], cut["reason"]), ("BLOCKED", "RECEIPT_INCOMPLETE"))
        split = client_for('{"a": "é'.encode()[:-1]).run("job-split")
        self.assertEqual((split["outcome"], split["reason"]), ("BLOCKED", "RECEIPT_INCOMPLETE"))
        repeated = client_for(b'{"a": 1, "a": 2}').run("job-repeated")
        self.assertEqual((repeated["outcome"], repeated["reason"]), ("BLOCKED", "DISPATCH_FAILED"))

        oversize = client_for(b"{" * (rc.RECEIPT_BODY_LIMIT + 1)).run("job-oversize")
        self.assertEqual(
            oversize,
            {
                "outcome": "BLOCKED",
                "reason": "RECEIPT_TOO_LARGE",
                "worker": worker,
                "job_id": "job-oversize",
            },
        )

    def test_a_receipt_cut_short_is_not_parsed(self):
        class CutShort(io.BytesIO):
            length = 100  # http.client leaves the bytes that never arrived here

        with self.assertRaisesRegex(rc._ReceiptUnreadError, "RECEIPT_INCOMPLETE"):
            rc._read_capped(CutShort(b"{}"))

        class Reset(io.BytesIO):
            def read(self, _amount=-1):
                raise ConnectionResetError

        with self.assertRaisesRegex(rc._ReceiptUnreadError, "RECEIPT_INCOMPLETE"):
            rc._read_capped(Reset())

    def test_ready_shutdown_during_status(self):
        worker = "m5-macbook-pro"
        client = rc.FleetRouterClient({worker: {"url": "http://fixture", "token": TOKEN}})
        for fire in (False, True):
            sock = Mock()

            def makefile(mode, fire=fire):
                if fire:
                    timer.call_args.args[1]()
                return BytesIO(b"HTTP/1.")

            sock.makefile.side_effect = makefile
            with (
                self.subTest(fire=fire),
                patch.object(rc.socket, "create_connection", return_value=sock),
                patch.object(rc, "monotonic", side_effect=[0, 2, 3 if fire else 2.5]),
                patch.object(rc.threading, "Timer") as timer,
            ):
                with self.assertRaises(TimeoutError if fire else rc.http.client.BadStatusLine) as raised:
                    client.request(worker, "GET", "/v1/ready")
                if fire:
                    sock.shutdown.assert_called_once_with(rc.socket.SHUT_RDWR)
                    self.assertEqual(str(raised.exception), "")
                timer.return_value.cancel.assert_called_once()

    def test_ready_deadline_includes_read(self):
        worker = "m5-macbook-pro"
        body = json.dumps({"worker_id": worker, "busy": False}).encode()
        client = rc.FleetRouterClient({worker: {"url": "http://fixture", "token": TOKEN}})

        def connect(conn):
            conn.sock = Mock()
            conn.sock.makefile.return_value = io.BytesIO(b"HTTP/1.1 200 OK\r\n\r\n" + body)

        for elapsed in (2.5, 3.5):
            with (
                patch.object(rc.http.client.HTTPConnection, "connect", connect),
                patch.object(rc, "monotonic", side_effect=[0, 2, elapsed]),
                patch.object(rc.threading, "Timer") as timer,
            ):
                evidence, _ = client.probe()
                self.assertEqual(worker in evidence, elapsed < rc.TIMEOUT)
                self.assertEqual(timer.call_args.args[0], rc.TIMEOUT - 2)
                timer.return_value.cancel.assert_called_once()

    def test_ready_probe_rejects_an_oversize_metadata_body(self):
        worker = "m5-macbook-pro"
        ready = json.dumps({"worker_id": worker, "model_ready": True, "busy": False, "pad": "y" * 70000}).encode()
        self.assertGreater(len(ready), 65537)

        class Body:
            def __init__(self, payload):
                self.payload = payload
                self.status = 200

            def read(self, amount=-1):
                if amount is None or amount < 0:
                    amount = len(self.payload)
                chunk = self.payload[:amount]
                self.payload = self.payload[amount:]
                return chunk

            def __enter__(self):
                return self

            def __exit__(self, *_exc):
                return False

        class Opener:
            def open(self, _req, timeout=None):
                return Body(ready)

        client = rc.FleetRouterClient(
            {worker: {"url": "http://127.0.0.1:9", "token": TOKEN, "model": "fixture-model"}},
            opener=Opener(),
            now_fn=lambda: 1_700_000_000.0,
            jev_preanalysis="off",
        )
        evidence, _now = client.probe()
        self.assertEqual(evidence, {})

    def test_receipt_write_failure_keeps_its_reason(self):
        worker = "m5-macbook-pro"
        now = 1_700_000_000.0

        class Body:
            def __init__(self, payload):
                self.payload = payload
                self.status = 200

            def read(self, amount=-1):
                if amount is None or amount < 0:
                    amount = len(self.payload)
                chunk = self.payload[:amount]
                self.payload = self.payload[amount:]
                return chunk

            def __enter__(self):
                return self

            def __exit__(self, *_exc):
                return False

        class Opener:
            def __init__(self, items):
                self.items = list(items)

            def open(self, _req, timeout=None):
                return self.items.pop(0)

        ready = json.dumps({"worker_id": worker, "model_ready": True, "busy": False, "model": "fixture-model"}).encode()
        receipt = {
            "kind": rc.receipts.JOB_KIND,
            "schema_version": rc.receipts.JOB_SCHEMA_VERSION,
            "job_id": "job-write",
            "worker_id": worker,
            "workerCommit": "a" * 40,
            "route": {"worker": worker, "preanalysis": "local", "reason": "strict-local"},
            "model": "fixture-model",
            "program": "nisi-smoke.mjs",
            "outcome": "BLOCKED",
            "reason": "RECEIPT_WRITE_FAILED",
            "reportStored": True,
            "runId": "12345678-1234-1234-1234-123456789abc",
            "reportPath": str(self.root / "report.json"),
            "reportSha256": "b" * 64,
            "started_unix": now,
            "finished_unix": now + 1,
        }
        client = rc.FleetRouterClient(
            {worker: {"url": "http://127.0.0.1:9", "token": TOKEN, "model": "fixture-model"}},
            opener=Opener([Body(ready), Body(json.dumps(receipt).encode())]),
            now_fn=lambda: now + 1,
            jev_preanalysis="off",
        )
        result = client.run("job-write")
        self.assertEqual(result["outcome"], "BLOCKED")
        self.assertEqual(result["reason"], "RECEIPT_WRITE_FAILED")
        self.assertIsNone(result["receipt_path"])
        self.assertEqual(result["report_path"], receipt["reportPath"])
        self.assertIs(result["reportStored"], True)

        receipt.update(outcome="COMPLETED", receiptPath="unpublished.json")
        client.opener = Opener([Body(ready), Body(json.dumps(receipt).encode())])
        self.assertEqual(client.run("job-write"), result)

    def test_no_hosted_route_ever(self):
        self.assertEqual(
            rc.routing.plan("local", "routine", {}, rc.routing.HostedEvidence(), now=time.time()).worker, None
        )


if __name__ == "__main__":
    unittest.main()
