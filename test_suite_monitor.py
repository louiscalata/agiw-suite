import json
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

import server
import suite_monitor


class SuiteMonitorTests(unittest.TestCase):
    def test_record_ignores_429_inside_unrelated_number_on_success(self):
        with tempfile.TemporaryDirectory() as tmp:
            stderr = Path(tmp) / "stderr.txt"
            stderr.write_text("tokens used: 14290")
            ledger = Path(tmp) / "ledger.jsonl"
            with (
                mock.patch.object(
                    suite_monitor, "load_config", return_value={"ledgers": {"codex-free-pool": str(ledger)}}
                ),
                mock.patch.object(suite_monitor.Path, "home", return_value=Path(tmp)),
            ):
                suite_monitor.main(
                    ["record", "--lane", "codex-free-pool", "--exit-code", "0", "--stderr-file", str(stderr)]
                )
            row = json.loads(ledger.read_text())
        self.assertEqual(row["outcome"], "ok")
        self.assertIsNone(row["http_status"])

    def test_invalid_utf8_route_row_does_not_break_collection(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "routes.jsonl"
            path.write_bytes(b'{"lane":"jev","at":"2026-11-30T19:00:00Z","task":"ok","outcome":"ok"}\n\xff\n')
            with (
                mock.patch.object(suite_monitor.suite_lanes_local, "collect_local_lanes", return_value=[]),
                mock.patch.object(suite_monitor, "collect_tool_lanes", return_value=([], [], [])),
                mock.patch.object(suite_monitor, "collect_frontier_lanes", return_value=([], [], [])),
            ):
                result = suite_monitor.collect_suite("2026-11-30T20:00:00Z", {"routes_ledger": str(path)})
        self.assertEqual([row["task"] for row in result["pipeline"]["routes"]], ["ok"])
        self.assertTrue(any(error["lane"] == "routes" for error in result["errors"]))

    def test_retry_duration_humanization(self):
        expected = {
            0: "429 retry 0s",
            59: "429 retry 59s",
            3599: "429 retry 59m",
            3600: "429 retry 1h 0m",
            90000: "429 retry 1d 1h",
        }
        for seconds, label in expected.items():
            with self.subTest(seconds=seconds):
                self.assertEqual(suite_monitor._format_retry({"limited": True, "retry_after_s": seconds}), label)

    def test_rate_limit_without_retry_is_displayed(self):
        rate = {"limited": True, "retry_after_s": None, "used_percent": 100}
        self.assertEqual(suite_monitor._format_retry(rate), "429")

    def test_lane_tiers_are_pinned_and_sorted_in_pipeline_order(self):
        expected = {
            "agiw-suite": 0,
            "nisi": 0,
            "jev": 0,
            "linux-5080": 1,
            "mini-ollama": 1,
            "mbp-muse": 1,
            "winpc-gptoss": 1,
            "macpro-router": 1,
            "codex-cli": 2,
            "codex-free-pool": 2,
            "gemini-neon": 2,
            "claude-code": 2,
            "mythos": 3,
            "astra": 3,
        }
        self.assertEqual(suite_monitor.LANE_TIERS, expected)
        rows = [{"id": lane, "tier": 99} for lane in reversed(list(expected))]
        with (
            mock.patch.object(suite_monitor.suite_lanes_local, "collect_local_lanes", return_value=[]),
            mock.patch.object(suite_monitor, "collect_tool_lanes", return_value=(rows[:3], [], [])),
            mock.patch.object(suite_monitor, "collect_frontier_lanes", return_value=(rows[3:], [], [])),
        ):
            result = suite_monitor.collect_suite("2026-11-30T20:00:00Z", {"routes_ledger": "/nonexistent"})
        actual = result["lanes"]
        expected_order = [item for group in suite_monitor.DEFAULT_ORDER for item in group]
        expected_order.insert(expected_order.index("mythos"), "claude-code")
        self.assertEqual([r["id"] for r in actual], expected_order)
        self.assertEqual([r["tier"] for r in actual], [expected[i] for i in expected_order])

    def test_schema_and_redaction(self):
        local = [
            {
                "id": "linux-5080",
                "kind": "local",
                "tier": 1,
                "label": "test",
                "machine": "linux",
                "model": "Bearer abc123",
                "state": "unknown",
                "reason": "email user@example.com",
                "observed_at": "now",
                "age_s": 0,
                "metrics": {},
                "rate_limit": {},
                "usage": None,
                "recent": [],
            }
        ]
        with (
            mock.patch.object(suite_monitor.suite_lanes_local, "collect_local_lanes", return_value=local),
            mock.patch.object(suite_monitor, "collect_tool_lanes", return_value=([], [], [])),
            mock.patch.object(suite_monitor, "collect_frontier_lanes", return_value=([], [], [])),
        ):
            result = suite_monitor.collect_suite("2026-11-30T20:00:00Z", {})
        self.assertEqual(result["schema"], "agiw-suite-monitor/1")
        self.assertNotIn("abc123", json.dumps(result))
        self.assertNotIn("user@example.com", json.dumps(result))
        self.assertEqual(result["pipeline"]["order"], suite_monitor.DEFAULT_ORDER)

    def test_malformed_pipeline_order_falls_back_without_failing_collection(self):
        with (
            mock.patch.object(suite_monitor.suite_lanes_local, "collect_local_lanes", return_value=[]),
            mock.patch.object(suite_monitor, "collect_tool_lanes", return_value=([], [], [])),
            mock.patch.object(suite_monitor, "collect_frontier_lanes", return_value=([], [], [])),
        ):
            result = suite_monitor.collect_suite(
                "2026-11-30T20:00:00Z",
                {"pipeline": {"order": [1]}, "routes_ledger": "/nonexistent"},
            )
        self.assertEqual(result["pipeline"]["order"], suite_monitor.DEFAULT_ORDER)

    def test_server_route_schema(self):
        class Request:
            path = "/api/suite"
            headers = {"Host": "127.0.0.1:8765"}
            request = None
            server = type(
                "Server",
                (),
                {
                    "server_address": ("127.0.0.1", 8765),
                    "extend_deadline": lambda self, request, seconds: None,
                },
            )()

            def same_origin(self):
                return True

            def reply(self, status, payload, mime):
                return status, payload, mime

        payload = {"schema": "agiw-suite-monitor/1", "lanes": [], "pipeline": {}, "errors": []}
        with mock.patch("suite_monitor.cached_suite", return_value=payload):
            status, body, mime = server.Handler.do_GET(Request())
        self.assertEqual(status, 200)
        self.assertEqual(mime, "application/json")
        self.assertEqual(json.loads(body)["schema"], "agiw-suite-monitor/1")

    def test_server_suite_route_survives_malformed_pipeline_order(self):
        class Request:
            path = "/api/suite"
            headers = {"Host": "127.0.0.1:8765"}
            request = None
            server = type(
                "Server",
                (),
                {
                    "server_address": ("127.0.0.1", 8765),
                    "extend_deadline": lambda self, request, seconds: None,
                },
            )()

            def same_origin(self):
                return True

            def reply(self, status, payload, mime):
                return status, payload, mime

        with (
            mock.patch.object(suite_monitor.suite_lanes_local, "collect_local_lanes", return_value=[]),
            mock.patch.object(suite_monitor, "collect_tool_lanes", return_value=([], [], [])),
            mock.patch.object(suite_monitor, "collect_frontier_lanes", return_value=([], [], [])),
            mock.patch.object(suite_monitor, "load_config", return_value={"pipeline": {"order": [1]}}),
            mock.patch.dict(suite_monitor._CACHE, {"at": 0.0, "value": None}),
        ):
            status, body, mime = server.Handler.do_GET(Request())
        self.assertEqual(status, 200)
        self.assertEqual(mime, "application/json")
        self.assertEqual(json.loads(body)["pipeline"]["order"], suite_monitor.DEFAULT_ORDER)

    def test_route_cli_and_collector_merge_explicit_codex_and_jev(self):
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            session = home / ".codex/sessions/2026/11/session.jsonl"
            session.parent.mkdir(parents=True)
            session.write_text(
                "\n".join(
                    [
                        json.dumps(
                            {
                                "timestamp": "2026-11-30T19:00:00Z",
                                "type": "session_meta",
                                "payload": {"cwd": "/work/task-one"},
                            }
                        ),
                        json.dumps({"timestamp": "2026-11-30T19:02:00Z", "type": "response.completed"}),
                        json.dumps(
                            {
                                "timestamp": "2026-11-30T19:03:00Z",
                                "type": "event_msg",
                                "payload": {"type": "turn_failed"},
                            }
                        ),
                    ]
                )
            )
            jev = home / ".local/state/agiw/lanes/jev.jsonl"
            jev.parent.mkdir(parents=True)
            jev.write_text(json.dumps({"at": "2026-11-30T19:04:00Z", "kind": "task-pre", "id": "task-jev"}) + "\n")
            ledger = home / "routes.jsonl"
            with mock.patch.object(
                suite_monitor, "load_config", return_value={"home": str(home), "routes_ledger": str(ledger)}
            ):
                self.assertEqual(
                    suite_monitor.main(["route", "--task", "manual", "--lane", "mythos", "--from", "codex-cli"]), 0
                )
            config = {
                "home": str(home),
                "codex_dir": str(home / ".codex"),
                "jev_ledger": str(jev),
                "routes_ledger": str(ledger),
                "path": "",
                "nisi_reports": str(home / "missing"),
                "claude_projects": str(home / "missing"),
            }
            with (
                mock.patch.object(suite_monitor.suite_lanes_local, "collect_local_lanes", return_value=[]),
                mock.patch.object(suite_monitor, "collect_tool_lanes", return_value=([], [], [])),
                mock.patch.object(
                    suite_monitor,
                    "collect_frontier_lanes",
                    return_value=(
                        [],
                        [
                            {
                                "at": "2026-11-30T19:03:00Z",
                                "task": "task-one",
                                "lane": "codex-cli",
                                "tier": 2,
                                "outcome": "error",
                                "escalated_from": None,
                            },
                            {
                                "at": "2026-11-30T19:04:00Z",
                                "task": "task-jev",
                                "lane": "jev",
                                "tier": 0,
                                "outcome": "unknown",
                                "escalated_from": None,
                            },
                        ],
                        [],
                    ),
                ),
            ):
                result = suite_monitor.collect_suite("2026-11-30T20:00:00Z", config)
            routes = result["pipeline"]["routes"]
            self.assertLessEqual(len(routes), 50)
            self.assertEqual(routes[0]["task"], "manual")
            self.assertTrue(
                any(r["lane"] == "codex-cli" and r["task"] == "task-one" and r["outcome"] == "error" for r in routes)
            )
            self.assertTrue(any(r["lane"] == "jev" and r["task"] == "task-jev" for r in routes))

    def test_routes_jsonl_newest_first_capped_and_tier_label_deduplicated(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "routes.jsonl"
            path.write_text(
                "\n".join(
                    json.dumps(
                        {
                            "at": f"2026-11-30T19:{i:02d}:00Z",
                            "task": f"suite-monitor-{i}",
                            "lane": "jev",
                            "outcome": "ok",
                        }
                    )
                    for i in range(60)
                )
                + "\n"
            )
            with (
                mock.patch.object(suite_monitor.suite_lanes_local, "collect_local_lanes", return_value=[]),
                mock.patch.object(suite_monitor, "collect_tool_lanes", return_value=([], [], [])),
                mock.patch.object(suite_monitor, "collect_frontier_lanes", return_value=([], [], [])),
            ):
                result = suite_monitor.collect_suite(
                    "2026-11-30T20:00:00Z",
                    {
                        "routes_ledger": str(path),
                        "pipeline": {
                            "tier_labels": [*suite_monitor.DEFAULT_TIERS[:3], "Mythos / Astra (only if needed)"]
                        },
                    },
                )
        routes = result["pipeline"]["routes"]
        self.assertEqual(len(routes), 50)
        self.assertEqual(routes[0]["task"], "suite-monitor-59")
        self.assertEqual(routes[-1]["task"], "suite-monitor-10")
        self.assertEqual(result["pipeline"]["tier_labels"][3], "Mythos / Astra")

    def test_malformed_route_rows_are_skipped_and_counted(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "routes.jsonl"
            path.write_text(
                "\n".join(
                    [
                        json.dumps({"lane": "unknown"}),
                        json.dumps({"lane": "jev", "at": "99", "task": "x" * 65536, "outcome": "ok"}),
                        json.dumps({"lane": "jev", "at": "01", "task": "after", "outcome": "ok"}),
                        json.dumps({"lane": "jev", "at": 3, "task": "t", "outcome": "ok"}),
                        "[]",
                    ]
                )
                + "\n",
                encoding="utf-8",
            )
            with (
                mock.patch.object(suite_monitor.suite_lanes_local, "collect_local_lanes", return_value=[]),
                mock.patch.object(suite_monitor, "collect_tool_lanes", return_value=([], [], [])),
                mock.patch.object(suite_monitor, "collect_frontier_lanes", return_value=([], [], [])),
            ):
                result = suite_monitor.collect_suite("2026-11-30T20:00:00Z", {"routes_ledger": str(path)})
        self.assertEqual(len(result["errors"]), 1)
        self.assertEqual(result["errors"][0]["count"], 4)
        self.assertEqual([row["task"] for row in result["pipeline"]["routes"]], ["after"])

    def test_cache_is_stamped_when_collection_finishes(self):
        clock = {"now": 100.0}
        calls = []

        def collect():
            calls.append(clock["now"])
            clock["now"] += 2.5
            return {"lanes": []}

        with (
            mock.patch.object(suite_monitor.time, "monotonic", lambda: clock["now"]),
            mock.patch.object(suite_monitor, "collect_suite", side_effect=collect),
            mock.patch.dict(suite_monitor._CACHE, {"at": 0.0, "value": None}),
        ):
            suite_monitor.cached_suite()
            suite_monitor.cached_suite()
        self.assertEqual(calls, [100.0])

    def test_waiter_rejects_result_ready_just_after_its_deadline(self):
        value = {"lanes": []}
        deadline = suite_monitor.suite_request_deadline_seconds() - 0.5
        # The remaining wait is positive, but the waiter resumes 1 ms late.
        with (
            mock.patch.object(suite_monitor, "_CACHE", {"at": 0.0, "value": None}),
            mock.patch.object(suite_monitor, "collect_suite", return_value=value) as collect,
            mock.patch.object(suite_monitor.time, "monotonic", return_value=100.0),
        ):
            with (
                mock.patch.object(suite_monitor, "_wait_clock", side_effect=[0.0, 0.0, deadline + 0.001]),
                self.assertRaises(TimeoutError),
            ):
                suite_monitor.cached_suite()
            self.assertEqual(suite_monitor._CACHE["value"], value)
            self.assertEqual(suite_monitor.cached_suite(), value)
            collect.assert_called_once_with()

    def test_timed_out_group_keeps_a_placeholder_for_each_lane(self):
        gate = threading.Event()

        def hang(*_args, **_kwargs):
            gate.wait(5)

        try:
            with (
                mock.patch.object(suite_monitor.suite_lanes_local, "collect_local_lanes", return_value=[]),
                mock.patch.object(suite_monitor, "collect_tool_lanes", side_effect=hang),
                mock.patch.object(suite_monitor, "collect_frontier_lanes", side_effect=hang),
                mock.patch.object(suite_monitor, "_COLLECT_TIMEOUT_SECONDS", 0.05),
            ):
                result = suite_monitor.collect_suite("2026-11-30T20:00:00Z", {"routes_ledger": "/nonexistent"})
        finally:
            gate.set()
        expected = [item for group in suite_monitor.DEFAULT_ORDER for item in group]
        expected.insert(expected.index("mythos"), "claude-code")
        local = {"linux-5080", "mini-ollama", "mbp-muse", "winpc-gptoss", "macpro-router"}
        expected = [lane for lane in expected if lane not in local]
        self.assertEqual([lane["id"] for lane in result["lanes"]], expected)
        self.assertTrue(
            all(lane["state"] == "unknown" and lane["reason"] == "collector timed out" for lane in result["lanes"])
        )
        self.assertEqual({item["lane"] for item in result["errors"]}, {"claude-code", "frontier"})

    def test_cancelled_collector_releases_its_slot(self):
        import suite_lanes_frontier

        calls = []

        def cooperative(*_args, **_kwargs):
            calls.append(1)
            while not suite_lanes_frontier.collect_cancelled():
                threading.Event().wait(0.01)
            return [], [], []

        with (
            mock.patch.object(suite_monitor.suite_lanes_local, "collect_local_lanes", return_value=[]),
            mock.patch.object(suite_monitor, "collect_tool_lanes", side_effect=cooperative),
            mock.patch.object(suite_monitor, "collect_frontier_lanes", side_effect=cooperative),
            mock.patch.object(suite_monitor, "_COLLECT_TIMEOUT_SECONDS", 0.05),
        ):
            first = suite_monitor.collect_suite("2026-11-30T20:00:00Z", {"routes_ledger": "/nonexistent"})
            self.assertEqual({item["lane"] for item in first["errors"]}, {"claude-code", "frontier"})
            deadline = time.monotonic() + 1.0
            while any(lock.locked() for lock in suite_monitor._COLLECTING) and time.monotonic() < deadline:
                threading.Event().wait(0.01)
            self.assertFalse(any(lock.locked() for lock in suite_monitor._COLLECTING))
            suite_monitor.collect_suite("2026-11-30T20:00:00Z", {"routes_ledger": "/nonexistent"})
            deadline = time.monotonic() + 1.0
            while any(lock.locked() for lock in suite_monitor._COLLECTING) and time.monotonic() < deadline:
                threading.Event().wait(0.01)
            self.assertFalse(any(lock.locked() for lock in suite_monitor._COLLECTING))
        self.assertGreaterEqual(len(calls), 4)

    def test_route_write_oserror_returns_one_and_mentions_exception_class(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "routes.jsonl"
            cfg = {"home": tmp, "routes_ledger": str(path)}
            with (
                mock.patch.object(suite_monitor, "load_config", return_value=cfg),
                mock.patch.object(Path, "mkdir", side_effect=OSError("disk denied")),
                mock.patch("sys.stderr") as stderr,
            ):
                result = suite_monitor.main(["route", "--task", "private", "--lane", "jev"])
        self.assertEqual(result, 1)
        self.assertIn("OSError", "".join(call.args[0] for call in stderr.write.call_args_list))


if __name__ == "__main__":
    unittest.main()
