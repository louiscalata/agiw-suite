"""Registry regressions; network cases use ephemeral loopback HTTP servers only."""

import test_support.posix_only  # noqa: F401  (skips this module on Windows)

# isort: split
import contextlib
import copy
import json
import logging
import os
from pathlib import Path
import stat
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from unittest import mock

import inference_collect
from inference_collect import ProbeError, attach, collect_map
from inference_stats import MAP_SCHEMA, expire_map, public_map
import remote_machines as remote

ROOT = Path(__file__).resolve().parent


def config(port=21001, **lane):
    return {
        "schemaVersion": 1,
        "machines": [
            {
                "id": "pc",
                "label": "Worker placeholder",
                "lanes": [{"id": "deep", "label": "Deep", "localPort": port, **lane}],
            }
        ],
    }


def fetch(url):
    return 200, '{"data":[{"id":"server/current-model"}]}', 12.5


@contextlib.contextmanager
def endpoint(delay=0, body=b'{"data":[{"id":"observed/model"}]}', status=200, tracker=None):
    state = {"delay": delay, "body": body, "status": status, "calls": [], "active": 0, "peak": 0}
    lock = threading.Lock()

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            with lock:
                state["calls"].append(self.path)
                state["active"] += 1
                state["peak"] = max(state["peak"], state["active"])
            if tracker is not None:
                with tracker["lock"]:
                    tracker["active"] += 1
                    tracker["peak"] = max(tracker["peak"], tracker["active"])
            try:
                time.sleep(state["delay"])
                raw = state["body"]
                self.send_response(state["status"])
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)
            except (BrokenPipeError, ConnectionResetError):
                pass
            finally:
                with lock:
                    state["active"] -= 1
                if tracker is not None:
                    with tracker["lock"]:
                        tracker["active"] -= 1

        def log_message(self, *args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.01}, daemon=True)
    thread.start()
    try:
        yield server.server_port, state
    finally:
        server.shutdown()
        server.server_close()
        thread.join(1)


def wait_for(predicate, timeout=3):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = predicate()
        if value:
            return value
        time.sleep(0.01)
    raise AssertionError("probe result was not published before deadline")


def registry_lane(document):
    return next(node for node in document["nodes"] if node["id"] == "registry:pc:deep")


class RegistryTests(unittest.TestCase):
    def test_machine_uses_oldest_lane_completion(self):
        cfg = config()
        cfg["machines"][0]["lanes"].append({"id": "fast", "label": "Fast", "localPort": 21002})
        targets = remote.lane_targets(cfg)
        results = {target["id"]: ("model", 1, None, at) for target, at in zip(targets, (1000, 1000.5))}
        nodes = remote._nodes(cfg, targets, results, 1006.25, 3)
        expire_map({"nodes": nodes}, 1006.25)
        self.assertEqual([node["ageSeconds"] for node in nodes], [6.25, 6.25, 5.75])

    def test_validation_errors_identify_machine_field_value_and_rule(self):
        def altered(where, key, value):
            document = config()
            item = document["machines"][0]
            if where == "lane":
                item = item["lanes"][0]
            item[key] = value
            return document

        cases = [
            (altered("machine", "id", "Bad id"), "Bad id", "id", "Bad id", "lowercase ASCII"),
            (
                altered("machine", "label", "Bad!"),
                "pc",
                "label",
                "Bad!",
                "ASCII letters, digits, spaces, periods, underscores or hyphens",
            ),
            (altered("machine", "lanes", []), "pc", "lanes", "[]", "1 to 8"),
            (altered("machine", "replaces", "other"), "pc", "replaces", "other", "legacy-pc"),
            (altered("lane", "id", "Bad id"), "pc", "id", "Bad id", "lowercase ASCII"),
            (
                altered("lane", "label", "Bad!"),
                "pc",
                "label",
                "Bad!",
                "ASCII letters, digits, spaces, periods, underscores or hyphens",
            ),
            (config(5), "pc", "localPort", "5", "1024 to 65535"),
            (config(1234), "pc", "localPort", "1234", "protected port"),
            (config(timeoutSeconds=7), "pc", "timeoutSeconds", "7", "at most 6"),
            (config(contextTokens=-1), "pc", "contextTokens", "-1", "nonnegative integer"),
            (config(thinking="maybe"), "pc", "thinking", "maybe", "'on', 'off' or 'unknown'"),
            (config(extra="invalid"), "pc", "extra", "invalid", "field is not allowed"),
        ]
        missing = config()
        del missing["machines"][0]["lanes"][0]["label"]
        cases.append((missing, "pc", "label", "<missing>", "required field"))
        malformed = config()
        malformed["machines"][0]["lanes"] = ["bad lane"]
        cases.append((malformed, "pc", "lane", "bad lane", "must be an object"))
        duplicate = config()
        duplicate["machines"][0]["lanes"].append({"id": "deep", "label": "Other", "localPort": 21002})
        cases.append((duplicate, "pc", "id", "deep", "unique within its machine"))
        duplicate_port = config()
        duplicate_port["machines"].append(
            {"id": "second", "label": "Second", "lanes": [{"id": "other", "label": "Other", "localPort": 21001}]}
        )
        cases.append((duplicate_port, "second", "localPort", "21001", "unique across the registry"))
        for document, machine, field, value, rule in cases:
            with self.subTest(field=field, value=value), self.assertRaises(ValueError) as caught:
                remote.validate_config(document)
            message = str(caught.exception)
            for part in ("machine", machine, "field", field, "value", value, rule):
                self.assertIn(part, message)

    def test_registry_level_errors_describe_unavailable_machine_and_rule(self):
        for document, field, value, rule in (
            (None, "registry", "None", "must be an object"),
            ({"schemaVersion": 2, "machines": []}, "schemaVersion", "2", "integer 1"),
            ({"schemaVersion": 1, "machines": []}, "machines", "[]", "1 to 32"),
        ):
            with self.subTest(field=field), self.assertRaises(ValueError) as caught:
                remote.validate_config(document)
            for part in ("machine", "<unavailable>", "field", field, "value", value, rule):
                self.assertIn(part, str(caught.exception))

    def test_protected_ports_rejected_by_name_before_any_probe(self):
        for port in (8081, 1234, 1235, 8080, 11434, 18082, 8768, 8769):
            with self.subTest(port=port), self.assertRaisesRegex(ValueError, str(port)):
                remote.validate_config(config(port))
            probe = mock.Mock(side_effect=AssertionError("protected service contacted"))
            with self.subTest(port=port), self.assertRaises(ValueError):
                remote.collect(config(port), fetch=probe, now=1000)
            probe.assert_not_called()

    def test_only_bounded_numeric_ports_and_no_connection_fields(self):
        for port in (0, 1, 1023, 65536, True, "21001", None):
            with self.subTest(port=port), self.assertRaises(ValueError):
                remote.validate_config(config(port))
        for port in (1024, 21001, 65535):
            remote.validate_config(config(port))
        for key, value in (("host", "127.0.0.2"), ("base", "http://remote.invalid"), ("expectedModel", "alias")):
            with self.subTest(key=key), self.assertRaises(ValueError):
                remote.validate_config(config(**{key: value}))

    def test_speculative_config_accepted_on_machine_and_lane(self):
        value = config(speculative={"enabled": False})
        remote.validate_config(value)
        value["machines"][0]["speculative"] = {"enabled": True, "backend": "llama.cpp", "modelKey": "draft"}
        remote.validate_config(value)

    def test_speculative_config_missing_is_valid(self):
        value = config()
        remote.validate_config(value)
        self.assertNotIn("speculative", value["machines"][0])
        self.assertNotIn("speculative", value["machines"][0]["lanes"][0])

    def test_speculative_config_enabled_requires_backend_and_model(self):
        value = config()
        value["machines"][0]["speculative"] = {"enabled": True}
        with self.assertRaises(ValueError) as caught:
            remote.validate_config(value)
        self.assertIn("backend", str(caught.exception))

        value["machines"][0]["speculative"] = {"enabled": True, "backend": "llama.cpp"}
        with self.assertRaises(ValueError) as caught:
            remote.validate_config(value)
        self.assertIn("modelKey", str(caught.exception))

    def test_speculative_config_unknown_field_rejected(self):
        value = config()
        value["machines"][0]["speculative"] = {"unknownField": "bad"}
        with self.assertRaises(ValueError) as caught:
            remote.validate_config(value)
        self.assertIn("unknownField", str(caught.exception))
        self.assertIn("not allowed", str(caught.exception))

    def test_speculative_config_bad_backend_rejected(self):
        value = config()
        value["machines"][0]["speculative"] = {"backend": "not-a-backend"}
        with self.assertRaises(ValueError) as caught:
            remote.validate_config(value)
        self.assertIn("backend", str(caught.exception))

    def test_speculative_config_on_lane_validates(self):
        value = config()
        value["machines"][0]["lanes"][0]["speculative"] = {"enabled": True, "backend": "llama.cpp"}
        with self.assertRaises(ValueError) as caught:
            remote.validate_config(value)
        self.assertIn("modelKey", str(caught.exception))
        self.assertIn("lane 'deep'", str(caught.exception))

    def test_timeout_and_capability_fields_validated_and_passed_untouched(self):
        for timeout in (0, -1, 6.01, True, "6", float("nan"), float("inf")):
            with self.subTest(timeout=timeout), self.assertRaises(ValueError):
                remote.validate_config(config(timeoutSeconds=timeout))
        for key, values in (
            ("contextTokens", (-1, True, 1.5, "4096", None)),
            ("thinking", (True, None, "configurable", "ON")),
        ):
            for value in values:
                with self.subTest(key=key, value=value), self.assertRaises(ValueError):
                    remote.validate_config(config(**{key: value}))
        for thinking in ("on", "off", "unknown"):
            value = config(timeoutSeconds=6, contextTokens=4096, thinking=thinking)
            original = copy.deepcopy(value)
            target = remote.lane_targets(value)[0]
            lane = remote.collect(value, fetch=fetch, now=1000)[1]
            for row in (target, lane):
                self.assertEqual((row["contextTokens"], row["thinking"]), (4096, thinking))
            self.assertEqual(value, original)
        self.assertEqual(remote.lane_targets(config())[0]["timeoutSeconds"], 1.5)

    def test_duplicate_keys_and_nonprintable_model_identity_rejected(self):
        bodies = [
            '{"data":[{"id":"first","id":"second"}]}',
            '{"data":[],"data":[{"id":"second"}]}',
            json.dumps({"data": [{"id": "a\u200bb"}]}),
            json.dumps({"data": [{"id": "a\ud800b"}]}),
            json.dumps({"data": [{"id": "x" * 1025}]}),
            "null",
            '{"data":[]}',
            '{"data":[{},{}]}',
        ]
        for body in bodies:
            with self.subTest(body=body):
                lane = remote.collect(config(), fetch=lambda url: (200, body, 1), now=1000)[1]
                self.assertEqual(lane["health"], "not_measured")
                self.assertIsNone(lane["modelId"])
                self.assertEqual(lane["reason"], "identity_unknown")

    def test_failure_reason_clears_previous_identity(self):
        self.assertEqual(remote.collect(config(), fetch=fetch, now=1000)[1]["health"], "ok")
        for failure in (ProbeError("timeout"), ProbeError("incomplete_body")):

            def failed(url):
                raise failure

            lane = remote.collect(config(), fetch=failed, now=1001)[1]
            self.assertIsNone(lane["modelId"])
            self.assertEqual(lane["reason"], failure.reason)

    @mock.patch.multiple(
        inference_collect,
        **{
            "PC_LANES": ({"id": "pc:router", "role": "router", "label": "Router", "port": 1234},),
            "_BY_ID": {"pc:router": {"id": "pc:router", "role": "router", "label": "Router", "port": 1234}},
        },
    )
    def test_namespace_keeps_legacy_rows_unless_explicit_replacement(self):
        # The collector has no built-in PC lanes; this isolated fixture stands in for a legacy lane.
        from inference_collect import closed_targets

        local = {
            "id": "mac:lmstudio",
            "machine": "mac",
            "role": "lmstudio",
            "label": "Local",
            "health": "not_measured",
            "reason": "not_observed",
        }
        with endpoint() as (port, _), remote.BackgroundProbes() as probes:
            for replacement in (False, True):
                value = config(port)
                if replacement:
                    value["machines"][0]["replaces"] = "legacy-pc"
                document = collect_map(
                    "mac",
                    remote_config=value,
                    remote_probes=probes,
                    fetch=fetch,
                    now=time.time(),
                    targets=closed_targets(),
                    lmstudio=local,
                    veritas_url="",
                )
                ids = [node["id"] for node in document["nodes"]]
                self.assertIn("registry:pc", ids)
                self.assertIn("registry:pc:deep", ids)
                self.assertEqual("pc:router" in ids, not replacement)
                self.assertEqual("pc" in ids, not replacement)
                self.assertEqual(len(ids), len(set(ids)))
                self.assertIn({"from": "registry:pc", "to": "registry:pc:deep", "kind": "hosts"}, document["edges"])
        for marker in (True, "pc", "legacy-mac"):
            value = config()
            value["machines"][0]["replaces"] = marker
            with self.assertRaises(ValueError):
                remote.validate_config(value)

    @mock.patch.multiple(
        inference_collect,
        **{
            "PC_LANES": ({"id": "pc:router", "role": "router", "label": "Router", "port": 1234},),
            "_BY_ID": {"pc:router": {"id": "pc:router", "role": "router", "label": "Router", "port": 1234}},
        },
    )
    def test_invalid_config_is_off_and_preserves_legacy_rows(self):
        from inference_collect import closed_targets

        doc = collect_map(
            "mac",
            remote_config={"error": "config_invalid"},
            fetch=fetch,
            targets=closed_targets(),
            veritas_url="",
            now=1000,
        )
        self.assertIn("pc:router", [node["id"] for node in doc["nodes"]])
        self.assertEqual(doc["remoteMachines"]["state"], "invalid")

    def test_maximum_registry_export_and_invalid_bounds(self):
        value = {
            "schemaVersion": 1,
            "machines": [
                {
                    "id": f"worker-{i}",
                    "label": f"Worker {i}",
                    "lanes": [
                        {"id": f"lane-{j}", "label": f"Lane {j}", "localPort": 22000 + i * 2 + j} for j in range(2)
                    ],
                }
                for i in range(32)
            ],
        }
        nodes = remote.collect(value, fetch=fetch, now=1000)
        self.assertEqual(len(nodes), 96)
        self.assertIsNotNone(public_map({"schema": MAP_SCHEMA, "nodes": nodes, "edges": []}))
        self.assertIsNone(public_map({"schema": MAP_SCHEMA, "nodes": nodes * 2, "edges": []}))
        value["machines"].append(value["machines"][0])
        with self.assertRaises(ValueError):
            remote.validate_config(value)


class SnapshotProjectionTests(unittest.TestCase):
    def setUp(self):
        self.value = config()
        self.value["machines"][0].update(label="PC", replaces="legacy-pc")
        self.value["machines"].append(
            {"id": "macpro", "label": "Mac Pro", "lanes": [{"id": "glimmer", "label": "Glimmer", "localPort": 21002}]}
        )
        self.local = {"host": "mac", "platform": "mac", "state": "unknown", "trust": "local"}
        self.legacy = {
            "host": "share-pc",
            "platform": "windows",
            "state": "down",
            "reasonCode": "reported_down",
            "trust": "share-reported",
        }

    def document(self, *, fetcher=fetch):
        nodes = remote.collect(self.value, fetch=fetcher, now=1000)
        return remote.extend_map({"schema": MAP_SCHEMA, "nodes": [], "edges": []}, self.value, nodes)

    def test_attach_projects_registry_without_claiming_unmatched_share_identity(self):
        document = self.document()
        snapshot = {"machines": [copy.deepcopy(self.local), copy.deepcopy(self.legacy)]}
        with mock.patch("inference_collect.collect_map", return_value=document):
            self.assertIs(attach(snapshot, "mac"), document)
        self.assertEqual(
            [row["host"] for row in snapshot["machines"]], ["mac", "share-pc", "registry:pc", "registry:macpro"]
        )
        self.assertEqual(snapshot["machines"][0], self.local)
        self.assertEqual(snapshot["machines"][1], self.legacy, "replacement does not attribute an unmatched peer")
        pc, macpro = snapshot["machines"][2:]
        self.assertEqual(
            (pc["state"], pc["health"], pc["reasonCode"], pc["replaces"]),
            ("unknown", "not_measured", "host_not_measured", "legacy-pc"),
            "an answering identity endpoint is not machine liveness",
        )
        self.assertEqual((pc["laneIdentity"], pc["lanesAnswering"], pc["laneCount"]), ("answering", 1, 1))
        self.assertEqual(macpro["label"], "Mac Pro")
        self.assertEqual(pc["lanes"][0]["modelId"], "server/current-model")
        self.assertEqual((pc["lanes"][0]["observedAt"], pc["lanes"][0]["ageSeconds"]), ("1970-01-01T00:16:40Z", 0))
        self.assertFalse(pc["modelsComplete"], "lane identity is not a machine model inventory")
        self.assertIsNone(pc["loadedCount"])
        remote.project_snapshot(snapshot)
        self.assertEqual(len(snapshot["machines"]), 4, "projection is idempotent")
        self.assertTrue(document["remoteMachines"]["replacesLegacyPc"])

    def test_replacement_hides_only_unobserved_synthetic_placeholder(self):
        placeholder = {
            "id": "windows",
            "host": "windows",
            "platform": "windows",
            "state": "unknown",
            "reasonCode": "not_observed",
            "trust": "unverified",
            "observedAt": None,
        }
        snapshot = {"machines": [self.local, placeholder, self.legacy], "inference": self.document()}
        remote.project_snapshot(snapshot)
        self.assertEqual(
            [row["host"] for row in snapshot["machines"]], ["mac", "share-pc", "registry:pc", "registry:macpro"]
        )

    def test_unknown_lane_stays_unknown_with_reason_and_no_previous_model_identity(self):
        def mixed(url):
            if ":21001/" in url:
                raise ProbeError("timeout")
            return 200, json.dumps({"data": [{"id": "/models/reviewer.gguf"}]}), 2

        snapshot = {"machines": [self.local, self.legacy], "inference": self.document(fetcher=mixed)}
        remote.project_snapshot(snapshot)
        pc, macpro = snapshot["machines"][2:]
        self.assertEqual(
            (pc["state"], pc["health"], pc["reasonCode"], pc["reason"]),
            ("unknown", "not_measured", "host_not_measured", "lane_unknown"),
        )
        self.assertEqual((pc["laneIdentity"], pc["lanesAnswering"], pc["laneCount"]), ("unknown", 0, 1))
        self.assertEqual((macpro["state"], macpro["laneIdentity"]), ("unknown", "answering"))
        self.assertEqual(pc["lanes"][0]["reason"], "timeout")
        self.assertIsNone(pc["lanes"][0]["modelId"])
        self.assertEqual(macpro["lanes"][0]["modelId"], "/models/reviewer.gguf", "API retains full model identity")

    def test_no_registry_and_invalid_registry_leave_legacy_snapshot_unchanged(self):
        for document in (None, {"nodes": []}, {"nodes": [], "remoteMachines": {"state": "invalid"}}):
            snapshot = {"machines": [self.local, self.legacy], "inference": document}
            original = copy.deepcopy(snapshot)
            remote.project_snapshot(snapshot)
            self.assertEqual(snapshot, original)

    def test_without_replacement_legacy_pc_is_preserved(self):
        del self.value["machines"][0]["replaces"]
        snapshot = {"machines": [self.local, self.legacy], "inference": self.document()}
        remote.project_snapshot(snapshot)
        self.assertEqual(snapshot["machines"][1], self.legacy)
        self.assertEqual(len(snapshot["machines"]), 4)
        self.assertFalse(snapshot["inference"]["remoteMachines"]["replacesLegacyPc"])

    def test_collector_failure_keeps_registry_unknown_instead_of_reviving_legacy_down(self):
        snapshot = {"machines": [self.local, self.legacy]}
        with mock.patch("inference_collect.collect_map", side_effect=RuntimeError("collector unavailable")):
            document = attach(snapshot, "mac", remote_config=self.value, now=1000)
        self.assertEqual(document["error"], "collector_failed")
        self.assertEqual(
            [row["host"] for row in snapshot["machines"]], ["mac", "share-pc", "registry:pc", "registry:macpro"]
        )
        self.assertEqual(snapshot["machines"][1], self.legacy)
        for row in snapshot["machines"][2:]:
            self.assertEqual(row["state"], "unknown")
            self.assertEqual(row["lanes"][0]["reason"], "collector_failed")
            self.assertIsNone(row["lanes"][0]["observedAt"])

    def test_read_boundary_expires_registry_machine_and_lanes_together(self):
        import server

        store = server.SnapshotStore()
        store.snapshot = {"sampledAt": 1000, "machines": [self.local, self.legacy], "inference": self.document()}
        original = copy.deepcopy(store.snapshot)
        with mock.patch.object(server.time, "time", return_value=1007):
            snapshot = store.read()
        self.assertEqual(store.snapshot, original, "read expiry must not mutate the stored sample")
        self.assertEqual(
            [row["host"] for row in snapshot["machines"]], ["mac", "share-pc", "registry:pc", "registry:macpro"]
        )
        for row in snapshot["machines"][2:]:
            self.assertEqual((row["state"], row["health"]), ("unknown", "not_measured"))
            self.assertEqual(row["ageSeconds"], 7)
            for lane in row["lanes"]:
                self.assertEqual((lane["health"], lane["reason"], lane["modelId"]), ("not_measured", "stale", None))
                self.assertEqual(lane["ageSeconds"], 7)
            self.assertEqual(snapshot["liveness"][row["host"]]["state"], "unknown")
        self.assertEqual(snapshot["liveness"]["windows"]["state"], "unknown")
        self.assertEqual(snapshot["liveness"]["pc"]["state"], "unknown")

    def test_liveness_uses_registry_state_without_validating_old_peer_model_rows(self):
        from server import host_liveness, row_is_live

        snapshot = {"machines": [self.local, self.legacy], "inference": self.document()}
        remote.project_snapshot(snapshot)
        table = host_liveness(snapshot["machines"])
        for key in ("registry:pc", "remote:registry:pc", "windows", "pc", "registry:macpro"):
            self.assertEqual(
                (table[key]["state"], table[key]["freshForSeconds"]),
                ("unknown", 6),
                "registry identity probes never mark a host up",
            )
            self.assertEqual(table[key]["reasonCode"], "host_not_measured")
            self.assertEqual(table[key]["inventoryScope"], "configured-lanes")
        for host in ("registry:pc", "windows", "pc", "share-pc"):
            self.assertFalse(row_is_live({"host": host, "ageSeconds": 0}, table), host)
        legacy_table = host_liveness([self.legacy])
        self.assertEqual(legacy_table["share-pc"]["state"], "down")
        self.assertNotIn("state", legacy_table["windows"], "legacy defaults are unchanged")

    def test_registry_machine_state_never_comes_from_endpoint_identity_health(self):
        # Every lane answering with an exact identity still establishes no
        # machine liveness; nor does any combination of failed lanes.
        def failing(url):
            raise ProbeError("refused")

        for fetcher, identity, answering in ((fetch, "answering", 1), (failing, "unknown", 0)):
            with self.subTest(identity=identity):
                snapshot = {"machines": [self.local], "inference": self.document(fetcher=fetcher)}
                remote.project_snapshot(snapshot)
                for row in snapshot["machines"][1:]:
                    self.assertEqual(
                        (row["state"], row["health"], row["reasonCode"]),
                        ("unknown", "not_measured", "host_not_measured"),
                    )
                    self.assertNotIn(row["state"], ("up", "down"))
                    self.assertEqual(
                        (row["laneIdentity"], row["lanesAnswering"], row["laneCount"]), (identity, answering, 1)
                    )
                    self.assertFalse(row["modelsComplete"])

    def test_registry_row_never_becomes_reported_host_fact(self):
        import fleet_state

        snapshot = {"machines": [self.local], "inference": self.document()}
        remote.project_snapshot(snapshot)
        fleet = fleet_state.build_fleet_state(snapshot, now=1000)
        for identity in ("registry:pc", "registry:macpro"):
            fact = next(item for item in fleet["facts"] if item["id"] == identity)
            self.assertEqual((fact["state"], fact["reason"]), ("unknown", "host_not_measured"))
            self.assertNotEqual(fact["evidence"].get("state"), "up")

    def test_aged_registry_row_stays_unknown_and_loses_lane_identity(self):
        import server

        store = server.SnapshotStore()
        store.snapshot = {"sampledAt": 1000, "machines": [self.local], "inference": self.document()}
        with mock.patch.object(server.time, "time", return_value=1001):
            fresh = store.read()
        with mock.patch.object(server.time, "time", return_value=1007):
            aged = store.read()
        for row in fresh["machines"][1:]:
            self.assertEqual((row["state"], row["laneIdentity"], row["lanesAnswering"]), ("unknown", "answering", 1))
        for row in aged["machines"][1:]:
            self.assertEqual((row["state"], row["laneIdentity"], row["lanesAnswering"]), ("unknown", "unknown", 0))

    def test_public_map_keeps_explicit_replacement_and_rejects_other_markers(self):
        document = self.document()
        projected = public_map(document)
        self.assertEqual(projected["nodes"][0]["replaces"], "legacy-pc")
        document["nodes"][0]["replaces"] = "legacy-mac"
        self.assertIsNone(public_map(document))


class ConfigSafetyTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(dir=ROOT)
        self.addCleanup(self.temp.cleanup)
        self.path = Path(self.temp.name) / "registry.json"
        self.path.write_text(json.dumps(config()))
        self.path.chmod(0o600)

    def test_regular_owned_private_file_and_optional_missing_default(self):
        self.assertEqual(remote.load_config(self.path, environ={}), config())
        with mock.patch.object(Path, "home", return_value=Path(self.temp.name)):
            self.assertIsNone(remote.load_config(environ={}))

    def test_symlink_and_fifo_fail_closed_without_stall(self):
        link = self.path.with_name("link.json")
        link.symlink_to(self.path)
        self.assertEqual(remote.load_config(link), {"error": "config_invalid"})
        if not hasattr(os, "mkfifo"):
            self.skipTest("POSIX FIFO check")
        fifo = self.path.with_name("pipe.json")
        os.mkfifo(fifo, 0o600)
        # A daemon bounds even the defective implementation's FIFO open.
        result = []
        thread = threading.Thread(target=lambda: result.append(remote.load_config(fifo)), daemon=True)
        thread.start()
        thread.join(0.3)
        if thread.is_alive():
            writer = os.open(fifo, os.O_RDWR | os.O_NONBLOCK)
            os.close(writer)
            self.fail("FIFO open stalled instead of disabling registry")
        self.assertEqual(result, [{"error": "config_invalid"}])

    def test_open_flags_descriptor_checks_and_size_before_read(self):
        real_open = os.open
        with mock.patch.object(remote.os, "open", wraps=real_open) as opened:
            remote.load_config(self.path)
        flags = opened.call_args.args[1]
        self.assertTrue(flags & os.O_NOFOLLOW)
        self.assertTrue(flags & os.O_NONBLOCK)
        for mode in (0o620, 0o602, 0o666):
            self.path.chmod(mode)
            with self.subTest(mode=mode):
                self.assertEqual(remote.load_config(self.path), {"error": "config_invalid"})
        self.path.chmod(0o600)
        actual = os.stat(self.path)
        wrong_owner = list(actual)
        wrong_owner[stat.ST_UID] = os.getuid() + 1
        with mock.patch.object(remote.os, "fstat", return_value=os.stat_result(wrong_owner)):
            self.assertEqual(remote.load_config(self.path), {"error": "config_invalid"})
        self.path.write_bytes(b" " * 65537)
        with mock.patch.object(remote.os, "read", side_effect=AssertionError("oversize read")):
            self.assertEqual(remote.load_config(self.path), {"error": "config_invalid"})

    def test_invalid_entry_log_includes_actionable_details(self):
        invalid = config()
        invalid["machines"][0]["lanes"][0]["label"] = "Bad!"
        self.path.write_text(json.dumps(invalid))
        with self.assertLogs(remote.__name__, level=logging.WARNING) as logs:
            self.assertEqual(remote.load_config(self.path), {"error": "config_invalid"})
        for part in ("pc", "deep", "label", "Bad!", "ASCII letters, digits, spaces, periods, underscores or hyphens"):
            self.assertIn(part, logs.output[0])

    def test_huge_numeric_timeout_disables_registry_without_raising(self):
        self.path.write_text(json.dumps(config(timeoutSeconds=10**1000)))
        with self.assertLogs(remote.__name__, level=logging.WARNING) as logs:
            self.assertEqual(remote.load_config(self.path), {"error": "config_invalid"})
        self.assertEqual(len(logs.output), 1)
        self.assertIn("timeoutSeconds", logs.output[0])

    def test_invalid_config_logs_one_reason_even_when_resampled(self):
        self.path.write_text("invalid")
        with self.assertLogs(remote.__name__, level=logging.WARNING) as logs:
            for _ in range(3):
                self.assertEqual(remote.load_config(self.path), {"error": "config_invalid"})
        self.assertEqual(len(logs.output), 1)
        self.assertIn("json_invalid", logs.output[0])


class BackgroundTests(unittest.TestCase):
    def test_snapshot_is_nonblocking_and_slow_router_can_complete(self):
        with endpoint(delay=4.2) as (port, state), remote.BackgroundProbes() as probes:
            started = time.monotonic()
            doc = collect_map(
                "mac",
                remote_config=config(port, timeoutSeconds=6),
                remote_probes=probes,
                targets=[],
                lmstudio={
                    "id": "mac:lmstudio",
                    "machine": "mac",
                    "role": "lmstudio",
                    "label": "Local",
                    "health": "not_measured",
                },
                veritas_url="",
                now=time.time(),
            )
            self.assertLess(time.monotonic() - started, 0.25)
            self.assertIsNone(registry_lane(doc)["modelId"])
            value = config(port, timeoutSeconds=6)
            lane = wait_for(
                lambda: next((n for n in probes.snapshot(value) if n["role"] == "llama" and n["health"] == "ok"), None),
                timeout=5.5,
            )
            self.assertEqual(lane["modelId"], "observed/model")
            self.assertLess(lane["ageSeconds"], 0.2)
            self.assertTrue(state["calls"])
            self.assertEqual(set(state["calls"]), {"/v1/models"})

    def test_failure_and_expiry_clear_identity_at_snapshot_boundary(self):
        with endpoint() as (port, state), remote.BackgroundProbes(interval=0.1) as probes:
            value = config(port)
            probes.snapshot(value)
            wait_for(lambda: any(n["health"] == "ok" and n["role"] == "llama" for n in probes.snapshot(value)))
            state["status"] = 503
            failed = wait_for(
                lambda: next((n for n in probes.snapshot(value) if n.get("reason") == "upstream_error"), None)
            )
            self.assertIsNone(failed["modelId"])
            state["status"] = 200
            good = wait_for(
                lambda: next((n for n in probes.snapshot(value) if n["role"] == "llama" and n["health"] == "ok"), None)
            )
            probes.close()
            doc = {"schema": MAP_SCHEMA, "observedAt": good["observedAt"], "nodes": [good], "edges": []}
            expire_map(doc, time.time() + 0.3)
            self.assertEqual(good["reason"], "stale")
            self.assertIsNone(good["modelId"])

    def test_bounded_pool_does_not_starve_queued_fast_lane_or_snapshots(self):
        with contextlib.ExitStack() as stack:
            tracker = {"lock": threading.Lock(), "active": 0, "peak": 0}
            servers = [stack.enter_context(endpoint(delay=0.2 if i < 8 else 0, tracker=tracker)) for i in range(9)]
            value = {
                "schemaVersion": 1,
                "machines": [
                    {"id": f"w{i}", "label": "Worker", "lanes": [{"id": "lane", "label": "Lane", "localPort": port}]}
                    for i, (port, _) in enumerate(servers)
                ],
            }
            probes = stack.enter_context(remote.BackgroundProbes(interval=1))
            started = time.monotonic()
            for _ in range(10):
                probes.snapshot(value)
            self.assertLess(time.monotonic() - started, 0.2)
            wait_for(lambda: any(n["id"] == "registry:w8:lane" and n["health"] == "ok" for n in probes.snapshot(value)))
            self.assertGreaterEqual(tracker["peak"], 2)
            self.assertLessEqual(tracker["peak"], 8)
            self.assertTrue(all(set(state["calls"]) == {"/v1/models"} for _, state in servers))

    def test_removed_registry_stops_probes_and_readmission_starts_unknown(self):
        with endpoint() as (port, state), remote.BackgroundProbes(interval=0.1) as probes:
            value = config(port)

            def snapshot(selected):
                return collect_map(
                    "mac",
                    remote_config=selected,
                    remote_probes=probes,
                    targets=[],
                    lmstudio={
                        "id": "mac:lmstudio",
                        "machine": "mac",
                        "role": "lmstudio",
                        "label": "Local",
                        "health": "not_measured",
                    },
                    veritas_url="",
                )

            snapshot(value)
            wait_for(lambda: registry_lane(snapshot(value))["health"] == "ok")
            snapshot(None)
            time.sleep(0.05)  # let any request already in flight finish
            count = len(state["calls"])
            time.sleep(0.25)
            self.assertEqual(len(state["calls"]), count)
            lane = registry_lane(snapshot(value))
            self.assertEqual(lane["reason"], "pending")
            self.assertIsNone(lane["modelId"])

    def test_config_change_does_not_reuse_identity_or_late_result(self):
        with endpoint(delay=0.15) as (port, _), remote.BackgroundProbes(interval=0.1) as probes:
            value = config(port)
            probes.snapshot(value)
            time.sleep(0.03)
            changed = config(port, thinking="unknown")
            self.assertTrue(all(n["modelId"] is None for n in probes.snapshot(changed)))
            self.assertEqual(probes.snapshot({"error": "config_invalid"}), [])
            time.sleep(0.2)
            self.assertTrue(all(n["modelId"] is None for n in probes.snapshot(value)))


class SamplerTests(unittest.TestCase):
    def test_registry_does_not_bypass_legacy_tunnel_unless_replacement(self):
        import server
        from test_server import MemoryGuardSampleTest

        helper = MemoryGuardSampleTest()
        for replacement in (False, True):
            value = config()
            if replacement:
                value["machines"][0]["replaces"] = "legacy-pc"
            with (
                mock.patch.object(server.remote_machines, "load_config", return_value=value),
                mock.patch.object(server, "tunnel_targets", return_value=({"state": "unknown"}, ["legacy"])) as tunnel,
                mock.patch.object(server, "model_control_capability", return_value={}),
                mock.patch.object(server, "attach") as attach,
            ):
                self.assertIsInstance(helper.run_sampler(helper.FakeGuard()), dict)
            self.assertEqual(tunnel.call_count, 0 if replacement else 1)
            self.assertEqual(attach.call_args.kwargs["targets"], [] if replacement else ["legacy"])


if __name__ == "__main__":
    unittest.main()
