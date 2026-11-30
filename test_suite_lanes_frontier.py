import datetime as dt
import json
import tempfile
import unittest
from pathlib import Path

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

    def test_codex_rate_limit_and_content_is_not_emitted(self):
        path = self.home / ".codex/sessions/2026/11"
        path.mkdir(parents=True)
        (path / "session.jsonl").write_text("\n".join([
            json.dumps({"timestamp": "2026-11-30T19:00:00Z", "type": "session_meta"}),
            json.dumps({"timestamp": "2026-11-30T19:00:30Z", "type": "event_msg", "payload": {"type": "task_started"}}),
            json.dumps({"timestamp": "2026-11-30T19:01:00Z", "type": "response.completed", "text": "PRIVATE PROMPT DO NOT LEAK"}),
            json.dumps({"timestamp": "2026-11-30T19:59:00Z", "type": "event_msg", "payload": {"type": "token_count", "rate_limits": {"primary": {"used_percent": 100, "resets_in_seconds": 120}}}}),
        ]))
        found, _, _ = lanes.collect_frontier_lanes(self.now, self.config())
        codex = next(row for row in found if row["id"] == "codex-cli")
        self.assertEqual(codex["rate_limit"]["retry_after_s"], 120)
        self.assertEqual(codex["rate_limit"]["resets_at"], "2026-11-30T20:01:00Z")
        self.assertEqual(codex["usage"]["runs_started_24h"], 1)
        self.assertEqual(codex["usage"]["primary_used_percent"], 100)
        self.assertEqual(codex["state"], "rate_limited")
        self.assertTrue(codex["recent"])
        self.assertNotIn("PRIVATE PROMPT", json.dumps(found))

    def test_missing_ledger_is_unknown_and_null_not_zero(self):
        found, _, _ = lanes.collect_frontier_lanes(self.now, self.config())
        pool = next(row for row in found if row["id"] == "codex-free-pool")
        self.assertEqual(pool["state"], "unknown")
        self.assertEqual(pool["reason"], "no ledger found")
        self.assertIsNone(pool["usage"])
        self.assertIsNone(pool["rate_limit"]["retry_after_s"])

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
        path.write_text(json.dumps({"at": "2026-11-30T19:00:00Z", "http_status": 429, "retry_after": 55,
                                   "model": "safe-model", "task": "compile", "outcome": "429"}) + "\n")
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
        path.write_text("\n".join([
            json.dumps({"at": "2026-11-30T19:00:00Z", "kind": "task-pre", "id": "build-one"}),
            json.dumps({"at": "2026-11-30T19:01:00Z", "kind": "task-post", "id": "build-one", "outcome": "ok"}),
        ]) + "\n")
        config = self.config()
        config["jev_ledger"] = str(path)
        _, routes = lanes._jev(config, self.now, [])
        self.assertEqual([(r["task"], r["lane"]) for r in routes], [("build-one", "jev"), ("build-one", "jev")])

    def test_jev_task_ids_and_flag_counts_set_route_outcome(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp); ledger = root / "jev.jsonl"
            ledger.write_text("\n".join(json.dumps(row) for row in [
                {"at":"2026-11-30T19:00:00Z","kind":"task-pre","id":"suite-mon-A","flagged":0,"ok":3},
                {"at":"2026-11-30T19:01:00Z","kind":"task-post","id":"suite-mon-B","flagged":2,"ok":0},
            ])+"\n")
            _, routes = lanes._jev({"jev_ledger":str(ledger),"jev_executable":str(root / "missing")}, self.now, [])
        self.assertEqual([(r["task"],r["outcome"]) for r in routes], [("suite-mon-A","ok"),("suite-mon-B","error")])

    def test_live_codex_schema_snapshot_extracts_usage_and_recent(self):
        path = self.home / ".codex/sessions/2026/11/live-shaped.jsonl"
        path.parent.mkdir(parents=True)
        path.write_text("\n".join([
            json.dumps({"timestamp": "2026-11-30T18:00:00Z", "type": "session_meta", "payload": {"cwd": "/repo/sample"}}),
            json.dumps({"timestamp": "2026-11-30T18:00:30Z", "type": "event_msg", "payload": {"type": "task_started"}}),
            json.dumps({"timestamp": "2026-11-30T18:00:45Z", "type": "event_msg", "payload": {"type": "task_started"}}),
            json.dumps({"timestamp": "2026-11-30T18:01:00Z", "type": "event_msg", "payload": {"type": "token_count", "info": {"rate_limits": {"primary": {"used_percent": 21, "resets_in_seconds": 900}, "secondary": {"used_percent": 7}}}}}),
            json.dumps({"timestamp": "2026-11-30T18:02:00Z", "type": "response.completed"}),
        ]))
        found, routes, _ = lanes.collect_frontier_lanes(self.now, self.config())
        codex = next(row for row in found if row["id"] == "codex-cli")
        self.assertEqual(codex["usage"]["runs_started_24h"], 2)
        self.assertEqual(codex["usage"]["primary_used_percent"], 21)
        self.assertEqual(codex["usage"]["secondary_used_percent"], 7)
        self.assertEqual(codex["recent"][0]["task"], "sample")
        self.assertTrue(any(row["lane"] == "codex-cli" and row["task"] == "sample" for row in routes))


if __name__ == "__main__":
    unittest.main()
