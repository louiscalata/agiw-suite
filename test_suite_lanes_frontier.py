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
            json.dumps({"timestamp": "2026-11-30T19:01:00Z", "type": "response.completed", "text": "PRIVATE PROMPT DO NOT LEAK"}),
            json.dumps({"timestamp": "2026-11-30T19:02:00Z", "type": "event_msg", "payload": {"type": "token_count", "rate_limits": {"primary": {"used_percent": 100, "resets_in_seconds": 120}}}}),
        ]))
        found, _, _ = lanes.collect_frontier_lanes(self.now, self.config())
        codex = next(row for row in found if row["id"] == "codex-cli")
        self.assertEqual(codex["rate_limit"]["retry_after_s"], 120)
        self.assertEqual(codex["rate_limit"]["resets_at"], "2026-11-30T19:04:00Z")
        self.assertEqual(codex["usage"]["calls_24h"], 1)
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


if __name__ == "__main__":
    unittest.main()
