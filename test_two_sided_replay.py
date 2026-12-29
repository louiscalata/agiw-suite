import shutil
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from test_support.two_sided_dimensions import _replay, _worker_projection


class TwoSidedReplayTests(unittest.TestCase):
    def test_baseline_worker_uses_its_own_record_validator(self):
        now = 1_800_000_000
        source_root = Path(__file__).resolve().parent
        with mock.patch.dict("os.environ", A4_RENDER_ROOT=""):
            worker, status = _replay(_worker_projection, now, {}, now)
        self.assertEqual((worker["state"], status["state"]), ("advertised", "recorded"))

        with tempfile.TemporaryDirectory() as directory:
            baseline = Path(directory)
            for name in (
                "bounded_child.py",
                "machine_state.py",
                "nisi_v02.py",
                "telemetry.py",
                "telemetry_inventory.py",
                "telemetry_records.py",
                "telemetry_router_projection.py",
                "telemetry_windows_evidence.py",
            ):
                shutil.copyfile(source_root / name, baseline / name)
            with (baseline / "telemetry.py").open("a", encoding="utf-8") as stream:
                stream.write("\nassert Path(bounded_child.__file__).parent == Path(__file__).parent\n")
            with (baseline / "telemetry_records.py").open("a", encoding="utf-8") as stream:
                stream.write("\n\ndef _finite(value):\n    return False\n")

            with mock.patch.dict("os.environ", A4_RENDER_ROOT=directory, PYTHONPATH=str(source_root)):
                worker, status = _replay(_worker_projection, now, {}, now)
            self.assertEqual((worker["state"], status["state"]), ("unknown", "unavailable"))
