"""The harness compares probe implementations from independent package trees."""

import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.append(str(Path(__file__).resolve().parents[2]))
from windows.tests import probes_security_harness as harness


class BaselineLoading(unittest.TestCase):
    def test_baseline_rejects_different_shared_sources(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            sources = {"machine_state.py": b"PEER_FUTURE_SKEW = 2\n", "speculative_telemetry.py": b"parser = None\n"}
            for name, source in sources.items():
                (root / name).write_bytes(source)

            blobs = {f"fixture:{name}": source for name, source in sources.items()}
            blobs["fixture:windows/agiw_win/probes.py"] = b""

            def git(command, **_kwargs):
                if command[4] == "rev-parse":
                    return b"fixture\n"
                if command[4] == "ls-tree":
                    return b"probes.py\0"
                return blobs[command[-1]]

            with mock.patch.object(harness.subprocess, "check_output", side_effect=git):
                self.assertEqual(harness.baseline_sources("fixture", root), {"probes.py": b""})
                for name in sources:
                    with (
                        self.subTest(name=name),
                        mock.patch.dict(blobs, {f"fixture:{name}": b"changed = True\n"}),
                        self.assertRaisesRegex(ValueError, name),
                    ):
                        harness.baseline_sources("fixture", root)

    def test_split_revisions_load_their_own_siblings(self):
        def sources(revision, _root):
            return {
                "__init__.py": b"",
                "probes.py": (
                    b"import sys\n"
                    b"from types import ModuleType\n"
                    b"from .probes_lanes import lane_health\n"
                    b"class ProbeModule(ModuleType):\n"
                    b"    pass\n"
                    b"sys.modules[__name__].__class__ = ProbeModule\n"
                ),
                "probes_lanes.py": f"def lane_health(lane):\n    return {revision!r}\n".encode(),
            }

        with (
            mock.patch.object(harness, "baseline_sources", side_effect=sources),
            harness.load_baseline("first") as first,
        ):
            with harness.load_baseline("second") as second:
                lane = {"status": "idle"}
                self.assertEqual(first.lane_health(lane), "first")
                self.assertEqual(second.lane_health(lane), "second")
                self.assertEqual(harness.probes.lane_health(lane)["state"], "up")
                self.assertIsNot(first.lane_health, second.lane_health)
                self.assertIsNot(first.lane_health, harness.probes.lane_health)
                self.assertIn(first.lane_health.__module__, sys.modules)
            self.assertNotIn(second.lane_health.__module__, sys.modules)
        self.assertNotIn(first.lane_health.__module__, sys.modules)
