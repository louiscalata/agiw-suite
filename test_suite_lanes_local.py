import io
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from unittest import mock

import suite_lanes_local as local


class LocalLaneTests(unittest.TestCase):
    def test_shutdown_during_response(self):
        def check(wire, fire, error, message):
            fired = []

            class Reply(io.BytesIO):
                def readinto(self, buffer):
                    count = super().readinto(buffer)
                    if not count:
                        # A Timer fires once, but some Python builds read past the end twice.
                        if fire and not fired:
                            fired.append(True)
                            _, expire, args = timer.call_args.args
                            expire(*args)
                        if isinstance(wire, Exception):
                            raise wire
                    return count

            sock = mock.Mock()
            sock.makefile.return_value = io.BufferedReader(Reply(wire if isinstance(wire, bytes) else b""))
            with (
                self.subTest(wire=wire, fire=fire),
                mock.patch.object(local.socket, "create_connection", return_value=sock),
                mock.patch.object(local.threading, "Timer") as timer,
            ):
                with self.assertRaises(OSError) as raised:
                    local._get("http://127.0.0.1/stats")
                self.assertIs(type(raised.exception), error)
                self.assertEqual(str(raised.exception), message)
                timer.return_value.cancel.assert_called_once()
                if fire:
                    sock.shutdown.assert_called_once_with(local.socket.SHUT_RDWR)

        chunk = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\ntr"
        for wire, early_error, message in (
            (b"", OSError, "bad_response"),
            (b"HTTP/1.", OSError, "bad_response"),
            (chunk, OSError, "bad_response"),
            (ConnectionResetError("reset"), ConnectionResetError, "reset"),
            (TimeoutError("timed out"), TimeoutError, "timed out"),
        ):
            check(wire, False, early_error, message)
            check(wire, True, TimeoutError, "probe_timeout")
        check(b"broken\r\n", False, OSError, "bad_response")
        check(b"HTTP/1.1 503 Busy\r\n\r\n", False, OSError, "http_error")

    def test_get_does_not_follow_loopback_redirect(self):
        hits = []

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                hits.append(self.path)
                if self.path == "/start":
                    self.send_response(302)
                    self.send_header("Location", f"http://127.0.0.1:{self.server.server_port}/target")
                    self.end_headers()
                else:
                    self.send_response(200)
                    self.end_headers()
                    self.wfile.write(b'{"followed":true}')

            def log_message(self, *_args):
                pass

        server = HTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            with self.assertRaises(OSError):
                local._get(f"http://127.0.0.1:{server.server_port}/start")
            self.assertEqual(hits, ["/start"])
        finally:
            server.shutdown()
            thread.join()
            server.server_close()

    def test_a_trickling_response_is_cut_off_at_the_timeout(self):
        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                self.send_response(200)
                self.end_headers()
                try:
                    for _ in range(40):
                        self.wfile.write(b" ")
                        self.wfile.flush()
                        time.sleep(0.05)
                except OSError:
                    pass

            def log_message(self, *_args):
                pass

        server = HTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            started = time.monotonic()
            with self.assertRaises(TimeoutError):
                local._get(f"http://127.0.0.1:{server.server_port}/stats", timeout=0.3)
            self.assertLess(time.monotonic() - started, 1.5)
        finally:
            server.shutdown()
            thread.join()
            server.server_close()

    def test_port_1234_is_hard_blocked(self):
        with self.assertRaises(ValueError):
            local._get("http://127.0.0.1:1234/v1/models")

    def test_hung_probe_does_not_hold_collection_past_the_timeout(self):
        def slow(*args, **kwargs):
            time.sleep(4)

        started = time.monotonic()
        with mock.patch.object(local, "_get", return_value=({}, 200)):
            with mock.patch.object(local, "_llama", side_effect=slow):
                with mock.patch.object(local, "_ollama", side_effect=slow):
                    rows = local.collect_local_lanes("2026-12-01T00:00:00Z", {})
        self.assertLess(time.monotonic() - started, 3.0)
        self.assertEqual(len(rows), 5)

    def test_redacts_sensitive_strings(self):
        self.assertNotIn("secret-token", local._clean("Bearer secret-token"))
        self.assertNotIn("127.0.0.1", local._clean("at 127.0.0.1"))

    def test_router_stats_map_and_missing_mac_backend(self):
        replies = {
            "http://127.0.0.1:18950/stats": (
                {
                    "winpc": {
                        "requests": 42,
                        "mean_latency_s": 1.82,
                        "p95_latency_s": 3.1,
                        "gen_tok_s": 210.2,
                        "up": True,
                        "coherent": True,
                    }
                },
                200,
            ),
        }

        def fake(url, timeout=local.TIMEOUT):
            if url in replies:
                return replies[url]
            if url.endswith("/health"):
                return ({"status": "ok"}, 200)
            if url.endswith("/props"):
                return ({"model_alias": "alias"}, 200)
            if url.endswith("/slots"):
                return (None, 501)
            if url.endswith("/metrics"):
                return (None, 501)
            if url.endswith("/api/ps"):
                return ({"models": []}, 200)
            if url.endswith("/api/version"):
                return ({"version": "x"}, 200)
            raise AssertionError(url)

        with mock.patch.object(local, "_get", side_effect=fake):
            lanes = {row["id"]: row for row in local.collect_local_lanes("2026-11-30T20:00:00Z", {})}
        self.assertEqual(lanes["linux-5080"]["metrics"]["slots_busy"], None)
        self.assertEqual(lanes["linux-5080"]["state"], "up")
        self.assertEqual(lanes["mini-ollama"]["state"], "idle")
        self.assertEqual(lanes["mini-ollama"]["model"], None)
        self.assertEqual(lanes["winpc-gptoss"]["metrics"]["tok_s"], 210.2)
        self.assertEqual(lanes["macpro-router"]["reason"], "router active; no macpro backend")

    def test_router_unusable_stats_are_unknown(self):
        for payload, status, mac_state in (
            ({"winpc": {"up": False, "coherent": False, "gen_tok_s": 42}}, 200, "up"),
            ({"winpc": {"up": True, "coherent": False, "gen_tok_s": 42}}, 200, "up"),
            ({"macpro": {"up": False, "gen_tok_s": 42}}, 200, "unknown"),
            (None, 501, "unknown"),
            ([], 200, "unknown"),
            ({"error": "stats unavailable"}, 200, "unknown"),
            ({"macpro": {}}, 200, "unknown"),
            ({"macpro": {"up": True}, "winpc": {"up": None, "gen_tok_s": 42}}, 200, "up"),
            ({"macpro": {"up": True}, "winpc": {"coherent": "false", "gen_tok_s": 42}}, 200, "up"),
        ):
            with self.subTest(payload=payload, status=status):

                def fetch(url, payload=payload, status=status):
                    return (payload, status) if url.endswith("/stats") else (None, 501)

                with mock.patch.object(local, "_get", side_effect=fetch):
                    lanes = {row["id"]: row for row in local.collect_local_lanes("2026-11-30T20:00:00Z", {})}
                for lane_id, expected in (("macpro-router", mac_state), ("winpc-gptoss", "unknown")):
                    self.assertEqual(lanes[lane_id]["state"], expected)
                    self.assertTrue(all(value is None for value in lanes[lane_id]["metrics"].values()))

    def test_timeout_is_unknown_with_reason(self):
        def fail(*_args, **_kwargs):
            raise TimeoutError()

        with mock.patch.object(local, "_get", side_effect=fail):
            lane = local._llama("linux-5080", "http://127.0.0.1:18888", "now", None)
        self.assertEqual(lane["state"], "unknown")
        self.assertIn("timed out", lane["reason"])
        self.assertIsNone(lane["metrics"]["tok_s"])

    def test_llama_slots_timing_fallback_when_metrics_missing(self):
        def fake(url, timeout=local.TIMEOUT):
            if url.endswith("/health"):
                return ({"status": "ok"}, 200)
            if url.endswith("/props"):
                return ({"model_alias": "local-model"}, 200)
            if url.endswith("/slots"):
                return ([{"is_processing": True, "n_decoded": 120, "t_token_generation": 6.0}], 200)
            if url.endswith("/metrics"):
                raise OSError("missing")
            raise AssertionError(url)

        with mock.patch.object(local, "_get", side_effect=fake) as get:
            lane = local._llama("linux-5080", "http://127.0.0.1:18888", "now", None)
        self.assertEqual(lane["metrics"]["tok_s"], 20)
        self.assertTrue(all(call.args[0].startswith("http://127.0.0.1:") for call in get.call_args_list))

    def test_llama_metrics_tok_s_when_available(self):
        def fake(url, timeout=local.TIMEOUT):
            if url.endswith("/health"):
                return ({"status": "ok"}, 200)
            if url.endswith("/props"):
                return ({}, 200)
            if url.endswith("/slots"):
                return ([], 200)
            if url.endswith("/metrics"):
                return ("llamacpp:tokens_predicted_total 200\nllamacpp:tokens_predicted_seconds_total 10", 200)
            raise AssertionError(url)

        with mock.patch.object(local, "_get", side_effect=fake):
            lane = local._llama("linux-5080", "http://127.0.0.1:18888", "now", None)
        self.assertEqual(lane["metrics"]["tok_s"], 20)

    def test_contradictory_slot_evidence(self):
        slot = dict(id=0, is_processing=False, predicted_per_second=17)
        for slots in (
            [slot, slot],
            dict(busy=0, total=0),
            dict(busy=3, total=2),
            dict(busy=0.5, total=2),
            dict(busy=True, total=1),
            dict(complete=False, slots=[slot]),
            dict(truncated=True, slots=[slot]),
            dict(busy=0, total=2, slots=[slot]),
            [slot, {}],
        ):
            with (
                self.subTest(slots=slots),
                mock.patch.object(
                    local,
                    "_get",
                    side_effect=lambda url, slots=slots: (None, 501) if url.endswith("/metrics") else (slots, 200),
                ),
            ):
                metrics = local._llama("mbp-muse", "", "now", None)["metrics"]
                self.assertEqual([metrics[k] for k in ("slots_busy", "slots_total", "tok_s")], [None] * 3)

    def test_incomplete_slots_and_ollama_inventory(self):
        for slots in ([], {"complete": False, "busy": 0, "total": 2}, {"truncated": True, "busy": 0, "total": 2}):
            with mock.patch.object(local, "_get", return_value=(slots, 200)):
                lane = local._llama("mbp-muse", "", "now", None)
            self.assertEqual(lane["reason"], "health ok")
            self.assertIsNone(lane["metrics"]["slots_busy"])
            self.assertIsNone(lane["metrics"]["slots_total"])
        for models, state, model in (
            ([], "idle", None),
            ([{"model": "m"}], "up", "m"),
            ([{"name": " ", "model": "m"}], "up", "m"),
            ([{"name": "n", "model": "m"}], "up", "n"),
            ([{"name": ""}, None], "unknown", None),
        ):
            with mock.patch.object(local, "_get", return_value=({"models": models}, 200)):
                lane = local._ollama("", "now")
            self.assertEqual((lane["state"], lane["model"]), (state, model))

    def test_llama_queue_uses_deferred_requests(self):
        def fake(url, timeout=local.TIMEOUT):
            if url.endswith("/health"):
                return ({"status": "ok"}, 200)
            if url.endswith("/props"):
                return ({"model": "x"}, 200)
            if url.endswith("/slots"):
                return ([{"is_processing": True}, {"is_processing": True}], 200)
            if url.endswith("/metrics"):
                return ("llamacpp:requests_processing 2\nllamacpp:requests_deferred 5", 200)
            raise AssertionError(url)

        with mock.patch.object(local, "_get", side_effect=fake):
            lane = local._llama("linux-5080", "http://127.0.0.1:18888", "now", None)
        self.assertEqual(lane["metrics"]["queue"], 5)
        self.assertEqual(lane["metrics"]["slots_busy"], 2)

        def missing(url, timeout=local.TIMEOUT):
            if url.endswith("/metrics"):
                return ("llamacpp:requests_processing 2", 200)
            return fake(url, timeout)

        with mock.patch.object(local, "_get", side_effect=missing):
            absent = local._llama("linux-5080", "http://127.0.0.1:18888", "now", None)
        self.assertIsNone(absent["metrics"]["queue"])

    def test_llama_health_501_and_unflagged_slots_are_unknown(self):
        def fake(url, timeout=local.TIMEOUT):
            if url.endswith("/health"):
                return (None, 501)
            if url.endswith("/props"):
                return ({"model": "x"}, 200)
            if url.endswith("/slots"):
                return ([{}, {}], 200)
            if url.endswith("/metrics"):
                return (None, 501)
            raise AssertionError(url)

        with mock.patch.object(local, "_get", side_effect=fake):
            lane = local._llama("linux-5080", "http://127.0.0.1:18888", "now", None)
        self.assertEqual(lane["state"], "unknown")
        self.assertIsNone(lane["metrics"]["slots_busy"])
        self.assertIsNone(lane["metrics"]["slots_total"])
        self.assertNotIn("health ok", lane["reason"] or "")
        self.assertNotIn("slots busy", lane["reason"] or "")

        def unflagged(url, timeout=local.TIMEOUT):
            if url.endswith("/health"):
                return ({"status": "ok"}, 200)
            return fake(url, timeout)

        with mock.patch.object(local, "_get", side_effect=unflagged):
            flagged = local._llama("linux-5080", "http://127.0.0.1:18888", "now", None)
        self.assertEqual(flagged["state"], "up")
        self.assertIsNone(flagged["metrics"]["slots_busy"])
        self.assertIsNone(flagged["metrics"]["slots_total"])
        self.assertEqual(flagged["reason"], "health ok")

    def test_non_ascii_path_is_a_failed_probe(self):
        class Socket:
            def sendall(self, data):
                raise AssertionError(data)

            def makefile(self, mode):
                raise AssertionError(mode)

            def shutdown(self, how):
                pass

            def close(self):
                pass

        def connect(connection):
            connection.sock = Socket()

        with mock.patch.object(local.http.client.HTTPConnection, "connect", connect):
            with self.assertRaises(OSError):
                local._get("http://127.0.0.1:18888/\u00e9")
            lane = local._llama("linux-5080", "http://127.0.0.1:18888/\u00e9", "now", None)
        self.assertEqual(lane["state"], "unknown")
        self.assertEqual(lane["reason"], "probe failed or timed out")


if __name__ == "__main__":
    unittest.main()
