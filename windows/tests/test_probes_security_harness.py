"""The harness compares probe implementations from independent package trees."""

import sys
import tempfile
import unittest
from pathlib import Path
from types import ModuleType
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

            shared = {**sources, "peer_link.py": b""}
            blobs = {f"fixture:{name}": source for name, source in shared.items()}
            blobs["fixture:windows/agiw_win/probes.py"] = b""

            def git(command, **_kwargs):
                if command[4] == "rev-parse":
                    return b"fixture\n"
                if command[4] == "ls-tree":
                    return b"probes.py\0"
                return blobs[command[-1]]

            with mock.patch.object(harness.subprocess, "check_output", side_effect=git):
                self.assertEqual(harness.baseline_sources("fixture", root), (shared, {"probes.py": b""}))
                for name in sources:
                    with (
                        self.subTest(name=name),
                        mock.patch.dict(blobs, {f"fixture:{name}": b"changed = True\n"}),
                        self.assertRaisesRegex(ValueError, name),
                    ):
                        harness.baseline_sources("fixture", root)

    def test_split_revisions_load_their_own_siblings(self):
        def sources(revision, _root):
            shared = {f"{name}.py": f"marker = {revision!r}\n".encode() for name in harness.SHARED_MODULES}
            return shared, {
                "__init__.py": b"",
                "probes.py": (
                    b"import sys\n"
                    b"from importlib import import_module\n"
                    b"from types import ModuleType\n"
                    b"from .probes_lanes import lane_health\n"
                    b"class ProbeModule(ModuleType):\n"
                    b"    pass\n"
                    b"sys.modules[__name__].__class__ = ProbeModule\n"
                ),
                "probes_lanes.py": f"def lane_health(lane):\n    return {revision!r}\n".encode(),
            }

        shadowed = {name: ModuleType(name) for name in harness.SHARED_MODULES}
        with (
            mock.patch.dict(sys.modules, shadowed),
            mock.patch.object(harness, "baseline_sources", side_effect=sources),
        ):
            with harness.load_baseline("first") as first:
                scratch = Path(first.__file__).resolve().parents[1]
                self.assertEqual(scratch.parent, Path(tempfile.gettempdir()).resolve())
                first_shared = {name: first.import_module(name) for name in shadowed}
                for module in first_shared.values():
                    self.assertEqual(module.marker, "first")
                    self.assertEqual(Path(module.__file__).parent, scratch)
                with harness.load_baseline("second") as second:
                    lane = {"status": "idle"}
                    self.assertEqual(first.lane_health(lane), "first")
                    self.assertEqual(second.lane_health(lane), "second")
                    self.assertEqual(harness.probes.lane_health(lane)["state"], "up")
                    self.assertIsNot(first.lane_health, second.lane_health)
                    self.assertIsNot(first.lane_health, harness.probes.lane_health)
                    self.assertIn(first.lane_health.__module__, sys.modules)
                    for name in shadowed:
                        self.assertEqual(second.import_module(name).marker, "second")
                self.assertNotIn(second.lane_health.__module__, sys.modules)
                for name, module in first_shared.items():
                    self.assertIs(sys.modules[name], module)
            self.assertNotIn(first.lane_health.__module__, sys.modules)
            self.assertFalse(scratch.exists())
            for name, module in shadowed.items():
                self.assertIs(sys.modules[name], module)
