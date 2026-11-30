import json
import unittest
from unittest import mock

import suite_monitor
import server


class SuiteMonitorTests(unittest.TestCase):
    def test_schema_and_redaction(self):
        local = [{"id": "linux-5080", "kind": "local", "tier": 1, "label": "test",
                  "machine": "linux", "model": "Bearer abc123", "state": "unknown",
                  "reason": "email user@example.com", "observed_at": "now", "age_s": 0,
                  "metrics": {}, "rate_limit": {}, "usage": None, "recent": []}]
        with mock.patch.object(suite_monitor.suite_lanes_local, "collect_local_lanes", return_value=local), \
             mock.patch.object(suite_monitor, "collect_tool_lanes", return_value=([], [], [])), \
             mock.patch.object(suite_monitor, "collect_frontier_lanes", return_value=([], [], [])):
            result = suite_monitor.collect_suite("2026-11-30T20:00:00Z", {})
        self.assertEqual(result["schema"], "agiw-suite-monitor/1")
        self.assertNotIn("abc123", json.dumps(result))
        self.assertNotIn("user@example.com", json.dumps(result))
        self.assertEqual(result["pipeline"]["order"], suite_monitor.DEFAULT_ORDER)

    def test_server_route_schema(self):
        class Request:
            path = "/api/suite"
            headers = {"Host": "127.0.0.1:8765"}
            server = type("Server", (), {"server_address": ("127.0.0.1", 8765)})()
            def same_origin(self): return True
            def reply(self, status, payload, mime): return status, payload, mime
        payload = {"schema": "agiw-suite-monitor/1", "lanes": [], "pipeline": {}, "errors": []}
        with mock.patch("suite_monitor.cached_suite", return_value=payload):
            status, body, mime = server.Handler.do_GET(Request())
        self.assertEqual(status, 200)
        self.assertEqual(mime, "application/json")
        self.assertEqual(json.loads(body)["schema"], "agiw-suite-monitor/1")


if __name__ == "__main__":
    unittest.main()
