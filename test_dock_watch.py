"""Exercise dock_watch's pure functions on fixture inputs; no system_profiler, diskutil, git or launchd."""

import plistlib
import unittest

import dock_watch as dw

DOCK = {
    "_name": "TBT5 Docking Station 17-in-1",
    "device_id_key": "0x716",
    "device_name_key": "TBT5 Docking Station 17-in-1",
    "switch_version_key": "69.69",
    "vendor_id_key": "0x2B89",
    "vendor_name_key": "Ugreen Group Limited",
    "receptacle_upstream_ambiguous_tag": {"current_speed_key": "40 Gb/s", "receptacle_status_key": "receptacle_connected"},
    "_items": [{"_name": "Mac Mini", "device_id_key": "0xA", "vendor_id_key": "0x0A27"}],
}


def profiler(with_dock):
    bus3 = {"_name": "thunderboltusb4_bus_3", "device_name_key": "Mac Mini",
            "receptacle_1_tag": {"current_speed_key": "40 Gb/s", "receptacle_id_key": "4",
                                 "receptacle_status_key": "receptacle_connected"}}
    if with_dock:
        bus3["_items"] = [DOCK]
    bus1 = {"_name": "thunderboltusb4_bus_1", "device_name_key": "Mac Mini",
            "receptacle_1_tag": {"current_speed_key": "Up to 40 Gb/s",
                                 "receptacle_status_key": "receptacle_no_devices_connected"}}
    return {"SPThunderboltDataType": [bus3, bus1]}


DISKINFO = plistlib.loads(plistlib.dumps({
    "SMARTStatus": "Verified", "APFSContainerFree": 203326590976,
    "APFSContainerSize": 999995129856, "FreeSpace": 0, "VolumeName": "FastSSD"}))
HUBS = {"agiw-suite.git": "ee02730" + "0" * 33, "nisi.git": "1e0a398" + "0" * 33}


class FindDockTests(unittest.TestCase):
    def test_dock_present(self):
        dock = dw.find_dock(profiler(True))
        self.assertEqual(dock, {"present": True, "model": "TBT5 Docking Station 17-in-1",
                                "firmware": "69.69", "link": "40 Gb/s"})

    def test_dock_missing(self):
        self.assertEqual(dw.find_dock(profiler(False))["present"], False)
        self.assertEqual(dw.find_dock({})["present"], False)


class FastSSDTests(unittest.TestCase):
    def test_mounted(self):
        info = dw.fastssd_info(True, DISKINFO)
        self.assertEqual(info["smart"], "Verified")
        self.assertEqual(info["free_bytes"], 203326590976)
        self.assertEqual(info["used_pct"], 79.7)
        self.assertFalse(info["low_space"])

    def test_low_space(self):
        info = dw.fastssd_info(True, dict(DISKINFO, APFSContainerFree=50_000_000_000))
        self.assertTrue(info["low_space"])

    def test_drive_missing(self):
        info = dw.fastssd_info(False, None)
        self.assertEqual(info, {"mounted": False, "smart": None, "free_bytes": None,
                                "used_pct": None, "low_space": None})


class StatusTests(unittest.TestCase):
    def setUp(self):
        self.dock = dw.find_dock(profiler(True))
        self.ssd = dw.fastssd_info(True, DISKINFO)

    def test_ok(self):
        s = dw.build_status("T1", self.dock, self.ssd, HUBS, False, None)
        self.assertEqual(s["state"], "ok")
        self.assertEqual(s["last_change"], "T1")
        self.assertEqual(s["backup_hook"], {"present": False, "run": False})

    def test_drive_missing_state(self):
        s = dw.build_status("T1", dw.find_dock(profiler(False)), dw.fastssd_info(False, None), {}, False, None)
        self.assertEqual(s["state"], "missing")

    def test_degraded_cases(self):
        no_dock = dw.find_dock(profiler(False))
        self.assertEqual(dw.overall_state(no_dock, self.ssd, HUBS), "degraded")
        bad_smart = dict(self.ssd, smart="Failing")
        self.assertEqual(dw.overall_state(self.dock, bad_smart, HUBS), "degraded")
        self.assertEqual(dw.overall_state(self.dock, self.ssd, dict(HUBS, **{"x.git": None})), "degraded")

    def test_hubs_unreadable_is_degraded(self):
        s = dw.build_status("T1", self.dock, self.ssd, {}, False, None, "cannot list /x: Operation not permitted")
        self.assertEqual(s["state"], "degraded")
        self.assertEqual(s["hubs_error"], "cannot list /x: Operation not permitted")
        self.assertEqual(dw.overall_state(self.dock, self.ssd, {}), "degraded")

    def test_last_change_kept_when_nothing_changes(self):
        first = dw.build_status("T1", self.dock, self.ssd, HUBS, False, None)
        second = dw.build_status("T2", self.dock, self.ssd, HUBS, False, first)
        self.assertEqual(second["last_change"], "T1")

    def test_came_back(self):
        gone = dw.build_status("T1", self.dock, dw.fastssd_info(False, None), {}, False, None)
        here = dw.build_status("T2", self.dock, self.ssd, HUBS, False, gone)
        self.assertTrue(dw.came_back(gone, self.ssd))
        self.assertFalse(dw.came_back(here, self.ssd))
        self.assertFalse(dw.came_back(None, self.ssd))
        self.assertEqual(here["last_change"], "T2")


if __name__ == "__main__":
    unittest.main()
