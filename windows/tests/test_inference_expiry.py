"""PR 07: Windows inference observations expire on copies at both read boundaries."""

import copy
import sys
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from agiw_win.server import SnapshotStore, probes

from inference_collect import attach
from inference_stats import machine_node, make_node


class InferenceExpiryTests(unittest.TestCase):
    def store(self):
        child = make_node(
            id="pc:qwen3.8-27b",
            machine="pc",
            role="llama",
            label="Qwen",
            health="ok",
            observed_at="1970-01-01T00:01:40Z",
            model_id="qwen3.8-27b",
            prompt_tokens_per_second=2,
            generation_tokens_per_second=3,
        )
        parent = machine_node("pc", "PC", [child], observed_at="1970-01-01T00:01:42Z")
        store = SnapshotStore()
        store.snapshot = {
            "inference": {"observedAt": parent["observedAt"], "nodes": [parent, child]},
            "models": [{"loaded": True}],
            "unrelated": "unchanged",
        }
        store.sequence = 7
        return store

    def check_copy(self, path):
        store = self.store()
        original = copy.deepcopy(store.snapshot)
        with patch("agiw_win.server.time.time", return_value=129):
            fresh = store.read() if path == "read" else store.wait_for_change(6, 0)[0]
            self.assertEqual(store.wait_for_change(7, 0), (None, 7))
        self.assertEqual(fresh["inference"]["nodes"][1]["modelId"], "qwen3.8-27b")
        with patch("agiw_win.server.time.time", return_value=131):
            if path == "read":
                expired = store.read()
            else:
                expired, sequence = store.wait_for_change(7, 0)
                self.assertEqual(sequence, 7)
        self.assertIsNotNone(expired)
        parent, child = expired["inference"]["nodes"]
        for node in (parent, child):
            self.assertEqual((node["health"], node["reason"]), ("not_measured", "stale"))
            self.assertIsNone(node["promptTokensPerSecond"])
            self.assertIsNone(node["generationTokensPerSecond"])
        self.assertIsNone(child["modelId"])
        self.assertEqual(parent["observedAt"], original["inference"]["nodes"][0]["observedAt"])
        self.assertEqual(expired["models"], original["models"])
        self.assertEqual(store.snapshot, original)
        expired["models"].clear()
        self.assertEqual(store.snapshot, original)

    def test_read_expires_only_the_returned_inference_copy(self):
        self.check_copy("read")

    def test_wait_for_change_expires_only_the_returned_inference_copy(self):
        self.check_copy("wait")

    def test_empty_store_and_missing_map_keep_existing_behavior(self):
        store = SnapshotStore()
        self.assertIsNone(store.read())
        self.assertEqual(store.wait_for_change(None, 0), (None, None))
        store.snapshot = {"other": "data"}
        read = store.read()
        self.assertEqual(read["other"], "data")
        self.assertEqual(read["fleetState"]["state"], "unknown")
        self.assertIsNone(read["fleetState"]["counts"]["busy"])
        self.assertEqual(store.snapshot, {"other": "data"})
        data, sequence = store.wait_for_change(-1, 0)
        self.assertEqual(sequence, 0)
        self.assertEqual(data["other"], "data")
        self.assertEqual(data["fleetState"]["state"], "unknown")

    def test_expired_slot_readings_are_unknown_on_model_machine_and_fleet(self):
        def offline(*_args, **_kwargs):
            raise AssertionError("unexpected fetch")

        lanes = [
            dict(
                id=lane_id,
                status="idle",
                ageSeconds=4.9,
                slotsBusy=0,
                slotsTotal=1,
                phase="idle",
                servedModel=lane_id,
                detail=None,
                slots=[],
            )
            for lane_id in ("fast", "deep")
        ]
        models = [
            probes.lane_model_row(lane, dict(id=lane["id"], alias=lane["id"], port=1), 1000) | dict(ageSeconds=4.9)
            for lane in lanes
        ]
        machines = probes.machine_rows(
            host="workstation",
            sampled_at=1000,
            lanes=lanes,
            hands=None,
            version="1.1.0",
            peers=[],
            mac_name="studio.local",
        )
        snap = dict(
            host="windows",
            sampledAt=1000,
            lanes=lanes,
            models=models,
            machines=machines,
            sources=[dict(id=source, state="live") for source in ("lane-config", "lane-inventory", "llama-slots")],
        )
        attach(snap, "pc", now=1000, fetch=offline)
        store = SnapshotStore()
        store.publish(snap, slot_observed_at=995.1)
        with patch("agiw_win.server.time.time", return_value=1000.0):
            fresh = store.read()
        self.assertTrue(fresh["activityKnown"])
        self.assertEqual(fresh["models"][0]["state"], "idle")
        self.assertEqual(fresh["machines"][0]["busyCount"], 0)
        with patch("agiw_win.server.time.time", return_value=1001):
            expired = store.read()
        fleet = next(fact for fact in expired["fleetState"]["facts"] if fact["id"] == expired["machines"][0]["id"])
        self.assertFalse(expired["activityKnown"])
        self.assertNotIn(expired["models"][0]["state"], ("idle", "busy", "generating"))
        self.assertIsNone(expired["machines"][0]["busyCount"])
        self.assertIsNone(fleet["evidence"]["busyCount"])
        self.assertEqual(store.snapshot["models"][0]["state"], "idle")
        self.assertEqual(store.snapshot["machines"][0]["busyCount"], 0)

    def test_windows_fleet_uses_one_fact_per_collector_machine(self):
        def offline(*_args, **_kwargs):
            raise AssertionError("unexpected fetch")

        lanes = [
            dict(
                id=lane_id,
                status="idle",
                ageSeconds=0.2,
                slotsBusy=0,
                slotsTotal=1,
                phase="idle",
                servedModel=lane_id,
                detail=None,
                slots=[],
            )
            for lane_id in ("fast", "deep")
        ]
        models = [
            probes.lane_model_row(lane, dict(id=lane["id"], alias=lane["id"], port=1), 1000) | dict(ageSeconds=0.2)
            for lane in lanes
        ]
        machines = probes.machine_rows(
            host="workstation",
            sampled_at=1000,
            lanes=lanes,
            hands=None,
            version="1.1.0",
            peers=[],
            mac_name="studio.local",
        )
        snap = dict(
            host="windows",
            sampledAt=1000,
            lanes=lanes,
            models=models,
            machines=machines,
            sources=[dict(id=source, state="live") for source in ("lane-config", "lane-inventory", "llama-slots")],
        )
        attach(snap, "pc", now=1000, fetch=offline)
        store = SnapshotStore()
        store.publish(snap, slot_observed_at=999.8)
        with patch("agiw_win.server.time.time", return_value=1000.5):
            data = store.read()
        machine_ids = [row["id"] for row in data["machines"]]
        fleet_ids = [fact["id"] for fact in data["fleetState"]["facts"] if fact["scope"] == "machine"]
        self.assertEqual(machine_ids, ["workstation", "studio"])
        self.assertEqual(sorted(fleet_ids), sorted(machine_ids))
        self.assertEqual(len(fleet_ids), len(set(fleet_ids)))
