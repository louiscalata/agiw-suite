import datetime as dt
import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import suite_lanes_frontier as lanes


class FrontierTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.home = Path(self.tmp.name)
        self.now = dt.datetime(2026, 11, 30, 20, tzinfo=dt.timezone.utc)

    def tearDown(self):
        self.tmp.cleanup()

    def config(self):
        return {"home": str(self.home), "path": ""}

    def test_nisi_reads_version_from_package_json(self):
        pkg_dir = self.home / "prefix" / "lib" / "node_modules" / "nisi"
        bin_dir = pkg_dir / "bin"
        bin_dir.mkdir(parents=True)
        entry = bin_dir / "nisi.mjs"
        entry.write_text("#!/usr/bin/env node\n", encoding="utf-8")
        entry.chmod(0o755)
        pkg_json = pkg_dir / "package.json"
        pkg_json.write_text('{"version": "0.4.1"}', encoding="utf-8")
        shim_dir = self.home / "bin"
        shim_dir.mkdir()
        (shim_dir / "nisi").symlink_to(entry)

        config = {"home": str(self.home), "path": str(self.home / "bin")}
        lane = lanes._nisi(config, self.now, [])
        self.assertEqual(lane["usage"]["version"], "0.4.1")

        pkg_json.write_text('{"version": "x"}', encoding="utf-8")
        lane = lanes._nisi(config, self.now, [])
        self.assertIsNone(lane["usage"]["version"])

    def test_codex_rate_limit_and_content_is_not_emitted(self):
        path = self.home / ".codex/sessions/2026/11"
        path.mkdir(parents=True)
        (path / "session.jsonl").write_text(
            "\n".join(
                [
                    json.dumps({"timestamp": "2026-11-30T19:00:00Z", "type": "session_meta"}),
                    json.dumps(
                        {"timestamp": "2026-11-30T19:00:30Z", "type": "event_msg", "payload": {"type": "task_started"}}
                    ),
                    json.dumps(
                        {
                            "timestamp": "2026-11-30T19:01:00Z",
                            "type": "response.completed",
                            "text": "PRIVATE PROMPT DO NOT LEAK",
                        }
                    ),
                    json.dumps(
                        {
                            "timestamp": "2026-11-30T19:59:00Z",
                            "type": "event_msg",
                            "payload": {
                                "type": "token_count",
                                "rate_limits": {"primary": {"used_percent": 100, "resets_in_seconds": 120}},
                            },
                        }
                    ),
                ]
            )
        )
        found, _, _ = lanes.collect_frontier_lanes(self.now, self.config())
        codex = next(row for row in found if row["id"] == "codex-cli")
        self.assertEqual(codex["rate_limit"]["retry_after_s"], 120)
        self.assertEqual(codex["rate_limit"]["resets_at"], "2026-11-30T20:01:00Z")
        self.assertEqual(codex["usage"]["runs_started_24h"], 1)
        self.assertEqual(codex["usage"]["primary_used_percent"], 100)
        self.assertEqual(codex["state"], "rate_limited")
        self.assertTrue(codex["recent"])
        self.assertNotIn("PRIVATE PROMPT", json.dumps(found))

    def test_codex_exhausted_window_uses_its_own_reset(self):
        session = self.home / ".codex/sessions/current.jsonl"
        session.parent.mkdir(parents=True)
        for primary_used in (20, 100):
            session.write_text(
                json.dumps(
                    {
                        "type": "event_msg",
                        "timestamp": self.now.isoformat(),
                        "payload": {
                            "rate_limits": {
                                "primary": {"used_percent": primary_used, "resets_at": "2026-11-30T20:01:00Z"},
                                "secondary": {"used_percent": 100, "resets_in_seconds": 3600},
                            }
                        },
                    }
                )
            )
            for elapsed, expected in ((0, "rate_limited"), (90, "rate_limited"), (3600, "up")):
                with self.subTest(primary_used=primary_used, elapsed=elapsed):
                    lane, _ = lanes._codex(self.config(), self.now + dt.timedelta(seconds=elapsed), [])
                    self.assertEqual(lane["state"], expected)
                    if expected == "rate_limited":
                        self.assertEqual(lane["rate_limit"]["resets_at"], "2026-11-30T21:00:00Z")

    def test_overflowing_retry_after_is_treated_as_missing(self):
        now = dt.datetime(2026, 12, 1, tzinfo=dt.timezone.utc)
        for huge in (10**400, 10**300, float("inf")):
            row = {"at": "2026-12-01T00:00:00Z", "outcome": "429", "retry_after_s": huge}
            limited, seconds, reset = lanes._rate_fields(row, now)
            self.assertTrue(limited)
            self.assertIsNone(seconds)
            self.assertIsNone(reset)

    def collect_codex_windows(self, primary, secondary, elapsed=0):
        session = self.home / ".codex/sessions/current.jsonl"
        session.parent.mkdir(parents=True)
        session.write_text(
            json.dumps(
                {
                    "type": "session_meta",
                    "timestamp": self.now.isoformat(),
                    "rate_limits": {"primary": primary, "secondary": secondary},
                }
            )
        )
        return lanes.collect_frontier_lanes(self.now + dt.timedelta(seconds=elapsed), self.config())

    def test_codex_exhausted_window_with_unknown_reset(self):
        rows, _, _ = self.collect_codex_windows({"used_percent": 100}, {"used_percent": 20, "resets_in_seconds": 3600})
        rate = rows[0]["rate_limit"]
        self.assertEqual(rows[0]["state"], "rate_limited")
        self.assertIs(rate["limited"], True)
        self.assertIsNone(rate["resets_at"])
        self.assertIsNone(rate["retry_after_s"])

    def test_codex_overflowing_other_reset_preserves_lane(self):
        rows, routes, errors = self.collect_codex_windows(
            {"used_percent": 100, "resets_at": "2026-11-30T21:00:00Z"},
            {"used_percent": 20, "resets_in_seconds": 10**12},
        )
        self.assertEqual(rows[0]["state"], "rate_limited")
        self.assertEqual(rows[0]["rate_limit"]["resets_at"], "2026-11-30T21:00:00Z")
        self.assertEqual(rows[0]["usage"]["secondary_used_percent"], 20)
        self.assertTrue(any(route["lane"] == "codex-cli" for route in routes))
        self.assertFalse(errors)

    def test_codex_mixed_resets_report_time_remaining(self):
        rows, _, _ = self.collect_codex_windows(
            {"used_percent": 100, "resets_in_seconds": 3600},
            {"used_percent": 20, "resets_at": "2026-11-30T21:00:00Z"},
            elapsed=1800,
        )
        self.assertEqual(rows[0]["state"], "rate_limited")
        self.assertEqual(rows[0]["rate_limit"]["retry_after_s"], 1800)

    def test_codex_large_mixed_reset_counts_only_whole_seconds(self):
        self.now = dt.datetime(2025, 1, 1, tzinfo=dt.timezone.utc)
        rows, _, _ = self.collect_codex_windows(
            {"used_percent": 100, "resets_in_seconds": 34_560_001_800},
            {"used_percent": 20, "resets_at": "2025-01-01T01:00:00Z"},
            elapsed=1800.000001,
        )
        self.assertEqual(rows[0]["rate_limit"]["retry_after_s"], 34_559_999_999)

    def test_429_without_retry_after_recovers_after_later_ok(self):
        now = dt.datetime(2026, 12, 1, 2, tzinfo=dt.timezone.utc)
        rows = [
            {"at": "2026-12-01T00:00:00Z", "http_status": 429},
            {"at": "2026-12-01T01:00:00Z", "outcome": "ok"},
        ]
        self.assertEqual(lanes._shared_ledger_state(rows, now)[0], "up")

    def test_agiw_suite_lane_reads_its_own_project_file(self):
        found, _, errors = lanes.collect_tool_lanes(self.now, self.config())
        suite = next(row for row in found if row["id"] == "agiw-suite")
        self.assertFalse(any(error["lane"] == "agiw-suite" for error in errors))
        self.assertEqual(suite["usage"]["version"], "1.1.0")

    def test_missing_ledger_is_unknown_and_null_not_zero(self):
        found, _, _ = lanes.collect_frontier_lanes(self.now, self.config())
        pool = next(row for row in found if row["id"] == "codex-free-pool")
        self.assertEqual(pool["state"], "unavailable")
        self.assertEqual(pool["reason"], "no caller on this machine")
        self.assertIsNone(pool["usage"])
        self.assertIsNone(pool["rate_limit"]["retry_after_s"])

    def test_default_ledger_names_and_absent_mythos_reason(self):
        found, _, _ = lanes.collect_frontier_lanes(self.now, self.config())
        mythos = next(row for row in found if row["id"] == "mythos")
        self.assertEqual(mythos["state"], "unknown")
        self.assertIn("reached via Claude Code/Codex model selection", mythos["reason"])
        self.assertEqual(
            lanes._lane_ledger(self.config(), "gemini-neon"), self.home / ".local/state/agiw/lanes/gemini-neon.jsonl"
        )

    def test_retry_limited_then_success_after_expiry_is_up(self):
        rows = [
            {"at": "2026-11-30T19:00:00Z", "outcome": "429", "http_status": 429, "retry_after_s": 30},
            {"at": "2026-11-30T19:01:00Z", "outcome": "ok"},
        ]
        state, _, _, _ = lanes._shared_ledger_state(rows, self.now)
        self.assertEqual(state, "up")

    def test_record_command_writes_redacted_shared_metadata(self):
        import contextlib
        import io

        import suite_monitor

        root = self.home / "ledger-dir"
        root.mkdir()
        stderr = self.home / "stderr.txt"
        stderr.write_text('RESOURCE_EXHAUSTED {"retryDelay": "3600s"} secret prompt')
        config = self.home / "config.json"
        config.write_text(
            json.dumps({"home": str(self.home), "ledgers": {"gemini-neon": str(root / "gemini-neon.jsonl")}})
        )
        old = os.environ.get("AGIW_SUITE_CONFIG")
        os.environ["AGIW_SUITE_CONFIG"] = str(config)
        try:
            with contextlib.redirect_stderr(io.StringIO()):
                code = suite_monitor.main(
                    [
                        "record",
                        "--lane",
                        "gemini-neon",
                        "--model",
                        "gemini-4-neon-high",
                        "--exit-code",
                        "1",
                        "--stderr-file",
                        str(stderr),
                        "--duration",
                        "2.5",
                        "--task",
                        "review",
                    ]
                )
        finally:
            if old is None:
                os.environ.pop("AGIW_SUITE_CONFIG", None)
            else:
                os.environ["AGIW_SUITE_CONFIG"] = old
        row = json.loads((root / "gemini-neon.jsonl").read_text())
        self.assertEqual(code, 0)
        self.assertEqual(row["outcome"], "429")
        self.assertEqual(row["retry_after_s"], 3600)
        self.assertNotIn("secret", json.dumps(row))
        self.assertEqual(row["lane"], "gemini-neon")

    def test_record_unreadable_stderr_fails_without_writing(self):
        import contextlib
        import io

        import suite_monitor

        config = self.home / "config.json"
        ledger = self.home / "gemini.jsonl"
        config.write_text(json.dumps({"ledgers": {"gemini-neon": str(ledger)}}))
        with mock.patch.dict(os.environ, {"AGIW_SUITE_CONFIG": str(config)}):
            for stderr_path in (str(self.home / "missing"), str(self.home), ""):
                output = io.StringIO()
                with contextlib.redirect_stderr(output):
                    code = suite_monitor.main(
                        ["record", "--lane", "gemini-neon", "--exit-code", "0", "--stderr-file", stderr_path]
                    )
                self.assertEqual(code, 1)
                self.assertIn("stderr file unreadable", output.getvalue())
                self.assertFalse(ledger.exists())

    def test_record_unknown_lane_and_write_failure_return_nonzero(self):
        import contextlib
        import io

        import suite_monitor

        config = {"ledgers": {"gemini-neon": str(self.home)}}
        with mock.patch.object(suite_monitor, "load_config", return_value=config):
            for lane, error in (("unknown", "unknown lane"), ("gemini-neon", "write failed")):
                output = io.StringIO()
                with contextlib.redirect_stderr(output):
                    code = suite_monitor.main(["record", "--lane", lane])
                self.assertEqual(code, 1)
                self.assertIn(error, output.getvalue())
        self.assertEqual(list(self.home.iterdir()), [])

    def test_record_non_utf8_stderr_is_replaced(self):
        import contextlib
        import io

        import suite_monitor

        config = self.home / "config.json"
        ledger = self.home / "gemini.jsonl"
        stderr = self.home / "stderr.bin"
        config.write_text(json.dumps({"ledgers": {"gemini-neon": str(ledger)}}))
        stderr.write_bytes(b"error \xff")
        old = os.environ.get("AGIW_SUITE_CONFIG")
        os.environ["AGIW_SUITE_CONFIG"] = str(config)
        try:
            with contextlib.redirect_stderr(io.StringIO()):
                code = suite_monitor.main(
                    ["record", "--lane", "gemini-neon", "--exit-code", "1", "--stderr-file", str(stderr)]
                )
            self.assertEqual(code, 0)
            self.assertEqual(json.loads(ledger.read_text())["outcome"], "error")
        finally:
            if old is None:
                os.environ.pop("AGIW_SUITE_CONFIG", None)
            else:
                os.environ["AGIW_SUITE_CONFIG"] = old

    def test_invalid_timestamp_rows_are_ignored_and_reported(self):
        path = self.home / "gemini.jsonl"
        path.write_text('{"lane":"gemini-neon"}\n{}\nnot-json\n')
        config = self.config()
        config["ledgers"] = {"gemini-neon": str(path)}
        found, _, errors = lanes.collect_frontier_lanes(self.now, config)
        neon = next(row for row in found if row["id"] == "gemini-neon")
        self.assertEqual(neon["state"], "unknown")
        self.assertEqual(neon["reason"], "no valid ledger rows")
        self.assertEqual(len(errors), 3)

    def test_conflicting_rate_status(self):
        for key in ("status", "http_status", "status_code", "outcome"):
            row = dict(at=self.now.isoformat(), status="error", http_status=500, outcome="ok")
            row[key] = "429" if key == "outcome" else 429
            self.assertEqual(lanes._shared_ledger_state([row], self.now)[0], "rate_limited")
            self.assertTrue(lanes._rate_fields(row, self.now)[0])

    def test_pool_status_aliases(self):
        path = self.home / "pool.jsonl"
        for key in ("status", "http_status", "status_code", "outcome"):
            row = {"at": self.now.isoformat(), key: "429" if key == "outcome" else 429}
            path.write_text(json.dumps(row))
            config = dict(self.config(), ledgers={"codex-free-pool": str(path)})
            found, routes, _ = lanes.collect_frontier_lanes(self.now, config)
            pool = next(lane for lane in found if lane["id"] == "codex-free-pool")
            self.assertEqual(pool["usage"]["calls_24h"], 1)
            self.assertEqual(next(r for r in routes if r["lane"] == pool["id"])["outcome"], "429")

    def test_shared_ledger_uses_all_rate_status_fields(self):
        for field in ("status", "status_code", "http_status"):
            row = {"at": self.now.isoformat(), field: 429, "retry_after_s": 60}
            reset = self.now + dt.timedelta(seconds=60)
            recovered = {"at": reset.isoformat(), "outcome": "ok"}
            state, _, retry, stamp = lanes._shared_ledger_state([row], self.now)
            self.assertEqual((state, retry, lanes._iso(stamp)), ("rate_limited", 60, reset))
            self.assertEqual(lanes._shared_ledger_state([row, recovered], reset)[0], "up")

    def test_429_retry_after_math(self):
        row = {"at": "2026-11-30T19:00:00Z", "status": 429, "retry_after_s": 45}
        limited, seconds, resets = lanes._rate_fields(row, self.now)
        self.assertTrue(limited)
        self.assertEqual(seconds, 45)
        self.assertEqual(resets, "2026-11-30T19:00:45Z")

    def test_redaction(self):
        value = "sk-abcdefghijk Bearer abcdefgh someone@example.test 192.168.1.1"
        safe = lanes._safe(value)
        self.assertNotIn("sk-", safe)
        self.assertNotIn("Bearer", safe)
        self.assertNotIn("@", safe)
        self.assertNotIn("192.168.1.1", safe)

    def test_configured_frontier_ledgers_use_generic_fields_and_429_routes(self):
        path = self.home / "neon.jsonl"
        path.write_text(
            json.dumps(
                {
                    "at": "2026-11-30T19:00:00Z",
                    "http_status": 429,
                    "retry_after": 55,
                    "model": "safe-model",
                    "task": "compile",
                    "outcome": "429",
                }
            )
            + "\n"
        )
        config = self.config()
        config["ledgers"] = {"gemini-neon": str(path)}
        found, routes, _ = lanes.collect_frontier_lanes(self.now, config)
        neon = next(row for row in found if row["id"] == "gemini-neon")
        self.assertEqual(neon["state"], "rate_limited")
        self.assertEqual(neon["rate_limit"]["retry_after_s"], 55)
        self.assertEqual(neon["recent"][0]["task"], "compile")
        self.assertTrue(any(r["lane"] == "gemini-neon" and r["task"] == "compile" for r in routes))

    def test_jev_pre_post_records_become_task_routes(self):
        path = self.home / "jev.jsonl"
        path.write_text(
            "\n".join(
                [
                    json.dumps({"at": "2026-11-30T19:00:00Z", "kind": "task-pre", "id": "build-one"}),
                    json.dumps({"at": "2026-11-30T19:01:00Z", "kind": "task-post", "id": "build-one", "outcome": "ok"}),
                ]
            )
            + "\n"
        )
        config = self.config()
        config["jev_ledger"] = str(path)
        _, routes = lanes._jev(config, self.now, [])
        self.assertEqual([(r["task"], r["lane"]) for r in routes], [("build-one", "jev"), ("build-one", "jev")])

    def test_jev_task_ids_and_flag_counts_set_route_outcome(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            ledger = root / "jev.jsonl"
            ledger.write_text(
                "\n".join(
                    json.dumps(row)
                    for row in [
                        {"at": "2026-11-30T19:00:00Z", "kind": "task-pre", "id": "suite-mon-A", "flagged": 0, "ok": 3},
                        {"at": "2026-11-30T19:01:00Z", "kind": "task-post", "id": "suite-mon-B", "flagged": 2, "ok": 0},
                    ]
                )
                + "\n"
            )
            _, routes = lanes._jev({"jev_ledger": str(ledger), "jev_executable": str(root / "missing")}, self.now, [])
        self.assertEqual([(r["task"], r["outcome"]) for r in routes], [("suite-mon-A", "ok"), ("suite-mon-B", "error")])

    def test_live_codex_schema_snapshot_extracts_usage_and_recent(self):
        path = self.home / ".codex/sessions/2026/11/live-shaped.jsonl"
        path.parent.mkdir(parents=True)
        path.write_text(
            "\n".join(
                [
                    json.dumps(
                        {
                            "timestamp": "2026-11-30T18:00:00Z",
                            "type": "session_meta",
                            "payload": {"cwd": "/repo/sample"},
                        }
                    ),
                    json.dumps(
                        {"timestamp": "2026-11-30T18:00:30Z", "type": "event_msg", "payload": {"type": "task_started"}}
                    ),
                    json.dumps(
                        {"timestamp": "2026-11-30T18:00:45Z", "type": "event_msg", "payload": {"type": "task_started"}}
                    ),
                    json.dumps(
                        {
                            "timestamp": "2026-11-30T18:01:00Z",
                            "type": "event_msg",
                            "payload": {
                                "type": "token_count",
                                "info": {
                                    "rate_limits": {
                                        "primary": {"used_percent": 21, "resets_in_seconds": 900},
                                        "secondary": {"used_percent": 7},
                                    }
                                },
                            },
                        }
                    ),
                    json.dumps({"timestamp": "2026-11-30T18:02:00Z", "type": "response.completed"}),
                ]
            )
        )
        found, routes, _ = lanes.collect_frontier_lanes(self.now, self.config())
        codex = next(row for row in found if row["id"] == "codex-cli")
        self.assertEqual(codex["usage"]["runs_started_24h"], 2)
        self.assertEqual(codex["usage"]["primary_used_percent"], 21)
        self.assertEqual(codex["usage"]["secondary_used_percent"], 7)
        self.assertEqual(codex["recent"][0]["task"], "Codex run")
        self.assertTrue(any(row["lane"] == "codex-cli" and row["task"] == "Codex run" for row in routes))
        for setting, expected in ((False, "Codex run"), ("true", "Codex run"), (True, "sample")):
            with self.subTest(setting=setting):
                found, routes, _ = lanes.collect_frontier_lanes(
                    self.now, {**self.config(), "codex_show_project_names": setting}
                )
                codex = next(row for row in found if row["id"] == "codex-cli")
                self.assertEqual(codex["recent"][0]["task"], expected)
                self.assertTrue(any(row["lane"] == "codex-cli" and row["task"] == expected for row in routes))

    def test_day_counts_are_unknown_when_the_tail_starts_inside_the_day(self):
        old, recent = "2026-11-29T19:00:00Z", "2026-11-30T19:00:00Z"
        session = self.home / ".codex/sessions/2026/11/session.jsonl"
        session.parent.mkdir(parents=True)
        pool, neon = self.home / "pool.jsonl", self.home / "neon.jsonl"
        config = self.config()
        config["ledgers"] = {"codex-free-pool": str(pool), "gemini-neon": str(neon)}
        # The tail holds about 300 of these rows: a whole day in the first case only.
        for days, expected in (
            ([old] * 400 + [recent] * 100, 100),
            ([recent] * 500, None),
            ([recent] * 499 + [old], None),
        ):
            with self.subTest(expected=expected):
                rows = [{"at": at, "timestamp": at, "type": "event_msg", "outcome": "ok"} for at in days]
                for row in rows:
                    row.update(payload={"type": "task_started"}, pad="y" * 700)
                for path in (session, pool, neon):
                    path.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
                self.assertGreater(session.stat().st_size, lanes._TAIL)
                found = {row["id"]: row for row in lanes.collect_frontier_lanes(self.now, config)[0]}
                self.assertEqual(found["codex-cli"]["usage"]["runs_started_24h"], expected)
                self.assertEqual(found["codex-cli"]["state"], "up")
                self.assertEqual(found["codex-free-pool"]["usage"]["calls_24h"], expected)
                self.assertEqual(found["gemini-neon"]["usage"]["calls_24h"], expected)

    def test_damaged_ledger_record_makes_call_count_unknown(self):
        path = self.home / "neon.jsonl"
        config = dict(self.config(), ledgers={"gemini-neon": str(path)})
        old = '{"at":"2026-11-29T19:00:00Z","outcome":"ok"}\n'
        recent = '{"at":"2026-11-30T19:00:00Z","outcome":"ok"}'
        clipped = json.dumps({"at": "2026-11-29T18:00:00Z", "pad": "x" * lanes._TAIL}) + "\n"
        boundary = "prefix\n" + "x" * (lanes._TAIL - len(old + recent) - 1) + "\n"
        for data, expected in (
            (old + recent, 1),
            (old + recent[:-1], None),
            (old + recent + '\n{"at":"0001-01-01T00:00:00+05:00"}', None),
            (clipped + old + recent, 1),
            (clipped + old + recent[:-1], None),
            (boundary + old + recent, None),
        ):
            with self.subTest(size=len(data), expected=expected):
                path.write_text(data)
                found, _, errors = lanes.collect_frontier_lanes(self.now, config)
                lane = next(row for row in found if row["id"] == "gemini-neon")
                self.assertEqual(lane["state"], "up")
                self.assertEqual(lane["usage"]["calls_24h"], expected)
                self.assertEqual(len(errors), int(expected is None))

    def test_damaged_session_record_makes_count_unknown(self):
        session = self.home / ".codex/sessions/current.jsonl"
        session.parent.mkdir(parents=True)
        old = '{"timestamp":"2020-01-01T00:00:00Z"}\n'
        recent = json.dumps({"timestamp": self.now.isoformat(), "type": "session_meta"})
        for suffix, state in (('{"type":"session_meta","timestamp":"', "unknown"), ("broken\n" + recent, "up")):
            with self.subTest(state=state):
                session.write_text(old + suffix, encoding="utf-8")
                lane, _ = lanes._codex(self.config(), self.now, [])
                self.assertIsNone(lane["usage"]["runs_started_24h"])
                self.assertEqual(lane["state"], state)

    def test_undated_starts_make_session_coverage_incomplete(self):
        session = self.home / ".codex/sessions/current.jsonl"
        session.parent.mkdir(parents=True)
        old = '{"type":"session_meta","timestamp":"2020-01-01T00:00:00Z"}\n'
        for event in (
            {"type": "session_meta", "timestamp": "bad"},
            {"type": "event_msg", "payload": {"type": "task_started"}},
        ):
            session.write_text(old + json.dumps(event), encoding="utf-8")
            lane, _ = lanes._codex(self.config(), self.now, [])
            self.assertEqual((lane["state"], lane["usage"]["runs_started_24h"]), ("unknown", None))

    def test_truncated_current_session_is_unknown(self):
        path = self.home / ".codex/sessions/current.jsonl"
        path.parent.mkdir(parents=True)
        row = {"timestamp": self.now.isoformat(), "type": "task_started", "pad": "x" * lanes._TAIL}
        path.write_text(json.dumps(row) + "\n", encoding="utf-8")
        lane, _ = lanes._codex(self.config(), self.now, [])
        self.assertIsNone(lane["usage"]["runs_started_24h"])
        self.assertEqual(lane["state"], "unknown")

    def test_missing_session_ledgers_have_unknown_counts(self):
        codex, _ = lanes._codex(self.config(), self.now, [])
        claude = lanes._claude(self.config(), self.now, [])
        for lane, counter in ((codex, "runs_started_24h"), (claude, "active_sessions")):
            with self.subTest(counter=counter):
                self.assertEqual(lane["state"], "unknown")
                self.assertIsNone(lane["usage"][counter])

    def test_long_codex_session_with_new_events_is_up(self):
        session = self.home / ".codex/sessions/2026/11/session.jsonl"
        session.parent.mkdir(parents=True)
        rows = [{"timestamp": "2026-11-28T19:00:00Z", "type": "session_meta"}, {"timestamp": "2026-11-30T19:00:00Z"}]
        session.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
        found, _, _ = lanes.collect_frontier_lanes(self.now, self.config())
        self.assertEqual(next(row for row in found if row["id"] == "codex-cli")["state"], "up")

    def test_old_claude_session_is_idle_and_recent_uses_the_newest_tail_time(self):
        base = self.home / ".claude/projects/demo"
        base.mkdir(parents=True)
        path = base / "session.jsonl"
        path.write_text(
            "\n".join(
                [
                    json.dumps({"timestamp": "2026-11-30T18:00:00Z"}),
                    json.dumps({"timestamp": "2026-11-30T19:30:00Z"}),
                ]
            )
            + "\n",
            encoding="utf-8",
        )
        old = (self.now - dt.timedelta(minutes=30)).timestamp()
        os.utime(path, (old, old))
        lane = lanes._claude(self.config(), self.now, [])
        self.assertEqual(lane["usage"]["active_sessions"], 0)
        self.assertEqual(lane["state"], "idle")
        self.assertEqual(lane["reason"], "No recent session activity")
        self.assertEqual(lane["observed_at"], "2026-11-30T18:00:00Z")
        self.assertEqual(lane["recent"][0]["at"], "2026-11-30T19:30:00Z")
        os.utime(path, (self.now.timestamp(), self.now.timestamp()))
        fresh = lanes._claude(self.config(), self.now, [])
        self.assertEqual(fresh["state"], "up")
        self.assertEqual(fresh["usage"]["active_sessions"], 1)
        self.assertEqual(fresh["reason"], "active session files observed")
        missing = lanes._claude({**self.config(), "claude_projects": str(self.home / "missing-claude")}, self.now, [])
        self.assertEqual((missing["state"], missing["reason"]), ("unknown", "no session ledger found"))

    def test_an_old_file_date_does_not_hide_todays_records(self):
        path = self.home / "ledger.jsonl"
        path.write_text("{}\n" * (lanes._TAIL // 3 + 10), encoding="utf-8")
        old = (self.now - dt.timedelta(hours=25)).timestamp()
        os.utime(path, (old, old))
        cutoff = self.now - dt.timedelta(hours=24)
        self.assertTrue(lanes._tail_covers(path, [], cutoff))
        self.assertFalse(lanes._tail_covers(path, [self.now - dt.timedelta(minutes=5)], cutoff))

    def test_claude_observed_at_stays_empty_without_a_first_record_timestamp(self):
        base = self.home / ".claude/projects/demo"
        base.mkdir(parents=True)
        path = base / "session.jsonl"
        path.write_text(
            "\n".join(
                [
                    json.dumps({"type": "note"}),
                    json.dumps({"timestamp": "2026-11-30T19:30:00Z"}),
                ]
            )
            + "\n",
            encoding="utf-8",
        )
        os.utime(path, (self.now.timestamp(), self.now.timestamp()))
        lane = lanes._claude(self.config(), self.now, [])
        self.assertIsNone(lane["observed_at"])
        self.assertEqual(lane["recent"][0]["at"], "2026-11-30T19:30:00Z")

    def test_codex_scan_still_reads_the_newest_sessions(self):
        sessions = self.home / ".codex/sessions"
        sessions.mkdir(parents=True)
        for index in range(3):
            path = sessions / f"{index}.jsonl"
            path.write_text(
                json.dumps({"timestamp": "2026-11-30T19:00:00Z", "type": "session_meta"}) + "\n",
                encoding="utf-8",
            )
            os.utime(path, (self.now.timestamp() - 10 + index, self.now.timestamp() - 10 + index))
        lane, _ = lanes._codex(self.config(), self.now, [])
        self.assertEqual(lane["state"], "up")
        self.assertEqual(lane["usage"]["runs_started_24h"], 3)


if __name__ == "__main__":
    unittest.main()
