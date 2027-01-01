"""Memory pressure and process working-set attribution."""

from __future__ import annotations

import ctypes
from pathlib import Path
from typing import Any, Callable

from . import winsys
from .probes_common import IS_WINDOWS, _source
from .probes_lanes import LANE_UP


# ---------------------------------------------------------------------- memory
class _MemoryStatusEx(ctypes.Structure):
    _fields_ = [
        ("dwLength", ctypes.c_ulong),
        ("dwMemoryLoad", ctypes.c_ulong),
        ("ullTotalPhys", ctypes.c_ulonglong),
        ("ullAvailPhys", ctypes.c_ulonglong),
        ("ullTotalPageFile", ctypes.c_ulonglong),
        ("ullAvailPageFile", ctypes.c_ulonglong),
        ("ullTotalVirtual", ctypes.c_ulonglong),
        ("ullAvailVirtual", ctypes.c_ulonglong),
        ("ullAvailExtendedVirtual", ctypes.c_ulonglong),
    ]


def _memory_status() -> dict[str, int]:
    status = _MemoryStatusEx()
    status.dwLength = ctypes.sizeof(_MemoryStatusEx)
    if not ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(status)):  # type: ignore[attr-defined]
        raise OSError("GlobalMemoryStatusEx failed")
    return {
        "totalPhys": status.ullTotalPhys,
        "availPhys": status.ullAvailPhys,
        "commitLimit": status.ullTotalPageFile,
        "commitAvail": status.ullAvailPageFile,
    }


# Fixed thresholds on available physical memory. Windows has no kernel "pressure"
# signal like macOS, so commit charge is reported beside it as a second reason.
MEMORY_LEVELS = ((20.0, "ok"), (12.0, "watch"), (6.0, "tight"), (0.0, "critical"))


def memory_level(available_percent: float, commit_percent: float | None) -> str:
    level = next(name for floor, name in MEMORY_LEVELS if available_percent >= floor)
    # A nearly exhausted commit limit fails allocations even with free RAM.
    if commit_percent is not None and commit_percent >= 95 and level in ("ok", "watch"):
        level = "tight"
    return level


def lane_server_pids(lanes: list[dict[str, Any]] | None) -> frozenset[int]:
    """PIDs that own a declared lane port in the TCP table (collect.py attaches them as lane["process"]).

    Only these processes are "Local LLM server". A llama-server.exe found merely by image name may be NVIDIA PAIR's
    engine or someone else's server, so it is never counted as an AGIW lane; neither is a PAIR-owned listener.
    """
    pids = set()
    for lane in lanes or []:
        process = lane.get("process") if isinstance(lane, dict) else None
        pid = process.get("pid") if isinstance(process, dict) else None
        if type(pid) is int and pid > 4 and process.get("owner") == "agiw" and process.get("ownerKnown") is True:
            pids.add(pid)
    return frozenset(pids)


def memory_block(
    status_fn: Callable[[], dict[str, int]] | None = None,
    consumers_fn: Callable[[], list[dict[str, Any]]] | None = None,
    *,
    lanes: list[dict[str, Any]] | None = None,
    nisi: dict[str, Any] | None = None,
    route_live: bool = False,
) -> tuple[dict[str, Any], dict[str, Any]]:
    """snapshot.memory in the shape the dashboard's memoryView reads, and its source row.

    The "Local LLM server" row is built only from consumer rows flagged ``lane`` (processes that own a declared
    lane port); see lane_server_pids.
    """
    try:
        raw = (status_fn or _memory_status)()
        total, avail = raw["totalPhys"], raw["availPhys"]
        if not (type(total) is int and total > 0 and type(avail) is int and 0 <= avail <= total):
            raise ValueError("implausible memory reading")
        available = avail * 100 / total
        limit, commit_avail = raw.get("commitLimit"), raw.get("commitAvail")
        commit = (
            (limit - commit_avail) * 100 / limit
            if type(limit) is int and limit > 0 and type(commit_avail) is int and 0 <= commit_avail <= limit
            else None
        )
        level = memory_level(available, commit)
        available = round(available, 1)
        commit = round(commit, 1) if commit is not None else None
        gib = 2**30
        reasons = [f"{available:.0f}% of {total / gib:.0f} GB RAM available"]
        if commit is not None:
            reasons.append(f"commit charge {commit:.0f}% of limit")
        up = [lane for lane in (lanes or []) if lane.get("status") in LANE_UP]
        consumers: list[dict[str, Any]] = []
        consumers_known = level == "ok"
        if level != "ok":
            try:
                consumers = [
                    dict(row)
                    for row in (
                        consumers_fn() if consumers_fn else top_processes(limit=8, lane_pids=lane_server_pids(lanes))
                    )
                ]
                consumers_known = True
                residency_known = bool(lanes) and len(up) == len(lanes)
                sizes = [lane.get("modelBytes") for lane in up]
                loaded_bytes = (
                    sum(sizes)
                    if sizes
                    and all(
                        isinstance(size, int) and not isinstance(size, bool) and 1 <= size <= 2**52 for size in sizes
                    )
                    else None
                )
                if loaded_bytes is not None and loaded_bytes > 2**52:
                    # The dashboard drops a row whose size is past its byte bound; keep the row and its count instead.
                    loaded_bytes = None
                # Only lane-port owners (rows flagged lane) become the one server row: the lane total is claimed once.
                servers = [row for row in consumers if row.get("lane") is True]
                consumers = [row for row in consumers if row.get("lane") is not True]
                server = None
                if servers:
                    server = {
                        **servers[0],
                        "label": LANE_SERVER_LABEL,
                        "residentBytes": sum(row["residentBytes"] for row in servers),
                        "processCount": sum(row["processCount"] for row in servers),
                    }
                    if residency_known:
                        server["loadedModelCount"] = len(up)
                        # Tensor sizes from /v1/models are not measured RAM or VRAM use.
                        if loaded_bytes is not None:
                            server["loadedModelBytes"] = loaded_bytes
                # As the Mac guard does: the named server row always, plus the three largest others, largest first.
                others = sorted(consumers, key=lambda row: row.get("residentBytes") or 0, reverse=True)[:3]
                consumers = sorted(
                    ([server] if server is not None else []) + others,
                    key=lambda row: max(row.get("residentBytes") or 0, row.get("loadedModelBytes") or 0),
                    reverse=True,
                )
            except Exception:  # noqa: BLE001 - consumers are optional detail
                consumers = []
                consumers_known = False
        suggestions = []
        if level in ("tight", "critical"):
            if route_live:
                suggestions.append(
                    "Close apps you are not using before stopping a model lane "
                    "(a Nisi route is running: stopping a lane can stop it)"
                )
            elif up and (nisi or {}).get("state") == "ready":
                suggestions.append(
                    "Close apps you are not using before stopping a model lane "
                    "(Nisi pair: PC edit routes stop while either lane is down)"
                )
            else:
                suggestions.append("Close apps you are not using before loading another model")
        block = {
            "level": level,
            "availablePercent": available,
            "totalBytes": total,
            "availableBytes": avail,
            "commitPercent": commit,
            "swapUsedBytes": None,
            "compressedBytes": None,
            "gpuAllocBytes": None,
            "consumers": consumers,
            "consumersKnown": consumers_known,
            "suggestions": suggestions,
            "reasons": reasons,
            "paused": [],
        }
        return block, _source("mem-guard", "Memory", "live", "Windows physical memory and commit charge sampled")
    except Exception:  # noqa: BLE001
        return (
            {
                "level": "unknown",
                "consumers": [],
                "consumersKnown": False,
                "suggestions": [],
                "reasons": [],
                "paused": [],
            },
            _source("mem-guard", "Memory", "unavailable", "Windows memory status unreadable"),
        )


class _ProcessMemoryCounters(ctypes.Structure):
    _fields_ = [
        ("cb", ctypes.c_ulong),
        ("PageFaultCount", ctypes.c_ulong),
        ("PeakWorkingSetSize", ctypes.c_size_t),
        ("WorkingSetSize", ctypes.c_size_t),
        ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
        ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
        ("PagefileUsage", ctypes.c_size_t),
        ("PeakPagefileUsage", ctypes.c_size_t),
    ]


def top_processes(
    limit: int = 3, max_pids: int = 4096, lane_pids: frozenset[int] = frozenset()
) -> list[dict[str, Any]]:
    """Largest working sets grouped by executable name; names and sizes only, never arguments or paths.
    ``lane_pids`` (owners of declared lane ports) form the "Local LLM server" group; NVIDIA PAIR's processes,
    recognised by their install folder, form one "NVIDIA PAIR" group."""
    if not IS_WINDOWS:
        return []
    psapi, kernel32 = ctypes.windll.psapi, ctypes.windll.kernel32  # type: ignore[attr-defined]
    max_pids = max(1, min(max_pids, 65536))
    while True:
        pids = (ctypes.c_ulong * max_pids)()
        needed = ctypes.c_ulong()
        if not psapi.EnumProcesses(ctypes.byref(pids), ctypes.sizeof(pids), ctypes.byref(needed)):
            raise OSError("EnumProcesses failed")
        if needed.value < ctypes.sizeof(pids) or max_pids == 65536:
            break
        max_pids = min(max_pids * 2, 65536)
    samples: list[tuple[str, int, int, str | None]] = []
    query = 0x1000  # PROCESS_QUERY_LIMITED_INFORMATION
    enumerated = pids[: needed.value // ctypes.sizeof(ctypes.c_ulong)]
    for pid in enumerated:
        if not pid:
            continue
        handle = kernel32.OpenProcess(query, False, pid)
        if not handle:
            continue
        try:
            counters = _ProcessMemoryCounters()
            counters.cb = ctypes.sizeof(counters)
            if not psapi.GetProcessMemoryInfo(handle, ctypes.byref(counters), counters.cb):
                continue
            size = ctypes.c_ulong(1024)
            buffer = ctypes.create_unicode_buffer(1024)
            named = kernel32.QueryFullProcessImageNameW(handle, 0, buffer, ctypes.byref(size))
            name = Path(buffer.value).name if named else f"pid {pid}"
            # The path classifies the owner and is then dropped; only the name and the class are kept.
            samples.append((name, int(counters.WorkingSetSize), int(pid), image_owner(buffer.value) if named else None))
        finally:
            kernel32.CloseHandle(handle)
    if not samples and any(enumerated):
        raise OSError("No process working sets available")
    return group_processes(samples, limit, lane_pids)


SERVER_EXECUTABLES = ("llama-server.exe", "llama-server")
LANE_SERVER_LABEL = "Local LLM server"
PAIR_LABEL = "NVIDIA PAIR"
# NVIDIA PAIR (Personal AI Router) is recognised by its install folder or image name (winsys.image_owner). The image
# path is read only to classify the process and is never stored or published.
image_owner = winsys.image_owner


def group_processes(
    samples: list[tuple], limit: int = 3, lane_pids: frozenset[int] = frozenset()
) -> list[dict[str, Any]]:
    """Process samples (name, working set[, pid[, owner]]) as rows grouped by name, ignoring case as Windows does (the
    first spelling seen labels the group).

    A sample whose pid owns a declared lane port joins the "Local LLM server" group (flagged ``lane``); a PAIR-owned
    sample joins one "NVIDIA PAIR" group (``owner: pair``), so PAIR's llama-server is never read as an AGIW lane.
    The largest `limit` groups are kept, plus the lane group and any other llama-server group wherever they rank:
    like the Mac guard's named groups, model servers are never cut before their sizes are attached."""
    groups: dict[str, list[Any]] = {}
    for sample in samples:
        name, size = sample[0], sample[1]
        pid = sample[2] if len(sample) > 2 else None
        owner = sample[3] if len(sample) > 3 else None
        if type(pid) is int and pid in lane_pids:
            key, label, kind = "\0lane", LANE_SERVER_LABEL, "lane"
        elif owner == "pair":
            key, label, kind = "\0pair", PAIR_LABEL, "pair"
        else:
            key, label, kind = name.casefold(), name[:80], None
        group = groups.setdefault(key, [label, 0, 0, kind])
        group[1] += size
        group[2] += 1
    ranked = sorted(groups.values(), key=lambda group: group[1], reverse=True)
    kept = [
        group
        for group in ranked
        if group[3] == "lane" or (group[3] is None and group[0].casefold() in SERVER_EXECUTABLES)
    ]
    kept_ids = {id(group) for group in kept}
    others = [group for group in ranked if id(group) not in kept_ids][: max(0, limit)]
    rows = []
    for label, size, count, kind in sorted(kept + others, key=lambda group: group[1], reverse=True):
        row: dict[str, Any] = {"label": label, "residentBytes": size, "processCount": count, "gpuAllocBytes": None}
        if kind == "lane":
            row["lane"] = True
        elif kind == "pair":
            row["owner"] = "pair"
        rows.append(row)
    return rows
