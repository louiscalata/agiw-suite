#!/usr/bin/env python3
"""dock_watch: one check of the Mac mini's Thunderbolt dock and the FastSSD inside it.

Run by LaunchAgent io.github.louiscalata.agiw.dock-watch (every 5 min and on every mount).
Writes ONE file, replaced each run: ~/.local/state/agiw/dock.json (mode 600). No log, no history.
Read-only toward the drive and the dock. The only action it takes: when FastSSD comes back
(absent -> mounted), it kickstarts the existing repo-sync agent. It never runs the backup hook;
it only records whether ~/bin/agiw-drive-backup exists and is executable.

Overrides (for checks): DOCK_WATCH_MOUNT (default /Volumes/FastSSD),
DOCK_WATCH_STATE (default ~/.local/state/agiw/dock.json).
"""

import datetime
import json
import os
import plistlib
import subprocess
import tempfile

DOCK_VENDOR_ID = "0x2B89"
DOCK_DEVICE_ID = "0x716"
LOW_FREE_FRACTION = 0.10
REPO_SYNC_LABEL = "io.github.louiscalata.agiw.repo-sync"

HOME = os.path.expanduser("~")
MOUNT = os.environ.get("DOCK_WATCH_MOUNT", "/Volumes/FastSSD")
STATE = os.environ.get("DOCK_WATCH_STATE", os.path.join(HOME, ".local/state/agiw/dock.json"))
BACKUP_HOOK = os.path.join(HOME, "bin/agiw-drive-backup")


# ---- pure functions (tested in test_dock_watch.py) ----

def find_dock(profiler):
    """Return {present, model, firmware, link} from `system_profiler -json SPThunderboltDataType`."""
    def walk(items, parent_link):
        for item in items:
            link = parent_link
            for key, value in item.items():
                if key.startswith("receptacle_") and isinstance(value, dict) and value.get("receptacle_status_key") == "receptacle_connected":
                    link = value.get("current_speed_key", link)
            if (item.get("vendor_id_key", "").lower() == DOCK_VENDOR_ID.lower()
                    and item.get("device_id_key", "").lower() == DOCK_DEVICE_ID.lower()):
                upstream = item.get("receptacle_upstream_ambiguous_tag") or {}
                return {
                    "present": True,
                    "model": item.get("device_name_key") or item.get("_name"),
                    "firmware": item.get("switch_version_key"),
                    "link": upstream.get("current_speed_key", parent_link),
                }
            found = walk(item.get("_items", []), link)
            if found:
                return found
        return None

    return walk(profiler.get("SPThunderboltDataType", []), None) or {
        "present": False, "model": None, "firmware": None, "link": None}


def fastssd_info(mounted, diskinfo):
    """Return the fastssd block from ismount() and the parsed `diskutil info -plist` dict (None if unmounted)."""
    if not mounted:
        return {"mounted": False, "smart": None, "free_bytes": None, "used_pct": None, "low_space": None}
    size = diskinfo.get("APFSContainerSize") or diskinfo.get("TotalSize") or diskinfo["Size"]
    free = diskinfo.get("APFSContainerFree") or diskinfo.get("FreeSpace") or 0
    return {
        "mounted": True,
        "smart": diskinfo.get("SMARTStatus"),
        "free_bytes": free,
        "used_pct": round(100.0 * (size - free) / size, 1),
        "low_space": free < LOW_FREE_FRACTION * size,
    }


def overall_state(dock, fastssd, hubs, hubs_error=None):
    if not fastssd["mounted"]:
        return "missing"
    if (not dock["present"] or hubs_error or not hubs or fastssd["smart"] != "Verified" or fastssd["low_space"]
            or any(sha is None for sha in hubs.values())):
        return "degraded"
    return "ok"


def came_back(previous, fastssd):
    """True only when an earlier run saw FastSSD absent and this run sees it mounted."""
    return bool(previous) and previous["fastssd"]["mounted"] is False and fastssd["mounted"]


def build_status(now, dock, fastssd, hubs, backup_hook_present, previous, hubs_error=None):
    state = overall_state(dock, fastssd, hubs, hubs_error)
    changed = (previous is None or previous.get("state") != state
               or previous["dock"]["present"] != dock["present"]
               or previous["fastssd"]["mounted"] != fastssd["mounted"])
    return {
        "checked_at": now,
        "dock": dock,
        "fastssd": fastssd,
        "hubs": hubs,
        "hubs_error": hubs_error,
        "backup_hook": {"present": backup_hook_present, "run": False},
        "last_change": now if changed else previous.get("last_change"),
        "state": state,
    }


# ---- I/O ----

def read_dock():
    out = subprocess.run(["/usr/sbin/system_profiler", "-json", "SPThunderboltDataType"],
                         capture_output=True, check=True, timeout=60).stdout
    return find_dock(json.loads(out))


def read_fastssd():
    mounted = os.path.ismount(MOUNT)
    diskinfo = None
    if mounted:
        out = subprocess.run(["/usr/sbin/diskutil", "info", "-plist", MOUNT],
                             capture_output=True, check=True, timeout=60).stdout
        diskinfo = plistlib.loads(out)
    return fastssd_info(mounted, diskinfo)


def read_hubs(mounted):
    """Return (hubs, error). A listing refused by macOS privacy (no removable-volume access
    for this interpreter under launchd) is reported as an error, not as zero hubs."""
    hubs = {}
    if not mounted:
        return hubs, None
    repos = os.path.join(MOUNT, "repos")
    try:
        names = os.listdir(repos)
    except PermissionError as e:
        return hubs, f"cannot list {repos}: {e.strerror}"
    for hub in sorted(os.path.join(repos, n) for n in names if n.endswith(".git")):
        p = subprocess.run(["/usr/bin/git", "--git-dir", hub, "rev-parse", "--verify", "-q", "main"],
                           capture_output=True, text=True, timeout=30)
        hubs[os.path.basename(hub)] = p.stdout.strip() if p.returncode == 0 else None
    return hubs, None


def read_previous():
    if not os.path.exists(STATE):
        return None
    with open(STATE) as f:
        return json.load(f)


def write_state(status):
    folder = os.path.dirname(STATE)
    os.makedirs(folder, exist_ok=True)
    fd, tmp = tempfile.mkstemp(dir=folder, prefix=".dock.", suffix=".tmp")
    with os.fdopen(fd, "w") as f:
        json.dump(status, f, indent=2)
        f.write("\n")
    os.chmod(tmp, 0o600)
    os.replace(tmp, STATE)


def main():
    previous = read_previous()
    dock = read_dock()
    fastssd = read_fastssd()
    hubs, hubs_error = read_hubs(fastssd["mounted"])
    hook = os.path.isfile(BACKUP_HOOK) and os.access(BACKUP_HOOK, os.X_OK)
    now = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    status = build_status(now, dock, fastssd, hubs, hook, previous, hubs_error)
    write_state(status)
    if came_back(previous, fastssd):
        subprocess.run(["/bin/launchctl", "kickstart", f"gui/{os.getuid()}/{REPO_SYNC_LABEL}"],
                       check=True, timeout=30)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
