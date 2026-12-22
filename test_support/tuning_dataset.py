"""Isolate the tuning policy and wait for background dataset validation."""

import os
import tempfile
import time
import unittest
from pathlib import Path
from unittest.mock import patch

import eci_tuning


class TuningDatasetCase(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(dir=eci_tuning.ROOT)
        self.addCleanup(temp.cleanup)
        self.directory = Path(temp.name)
        env = patch.dict(os.environ, {"AGIW_ECI_TUNING_CONFIG": str(self.directory / "policy.json")})
        env.start()
        self.addCleanup(env.stop)

    def wait_for_dataset(self):
        for _ in range(100):
            result = eci_tuning.status()
            if "in progress" not in (result.get("dataset", {}).get("reason") or ""):
                return result
            time.sleep(0.01)
        self.fail("fixture validation did not settle")
