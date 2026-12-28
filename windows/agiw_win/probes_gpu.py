"""GPU, display, NVIDIA PAIR and hands-off evidence."""

from __future__ import annotations

import math
import os
from pathlib import Path
from typing import Any, Callable

from .probes_common import IS_WINDOWS, _number, _source, _string, run_quiet
from .probes_memory import SERVER_EXECUTABLES

# ------------------------------------------------------------------------ GPUs
_NVIDIA_QUERY = "index,name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw"


def nvidia_smi_path() -> str | None:
    """Only run the driver copy, never a user-writable PATH replacement."""
    for candidate in (
        Path(os.environ.get("SystemRoot", r"C:\Windows")) / "System32" / "nvidia-smi.exe",
        Path(os.environ.get("ProgramFiles", r"C:\Program Files")) / "NVIDIA Corporation" / "NVSMI" / "nvidia-smi.exe",
    ):
        if candidate.is_file():
            return str(candidate)
    return None


def parse_nvidia_csv(text: str) -> list[dict[str, Any]]:
    """nvidia-smi --format=csv,noheader,nounits rows -> pcGpuView rows; one bad row voids the sample."""
    gpus = []
    for line in text.strip().splitlines()[:4]:
        parts = [part.strip() for part in line.split(",")]
        if len(parts) != 7:
            raise ValueError("unexpected nvidia-smi columns")
        index, name, util, used, total, temp, power = parts

        def number(value: str) -> float | None:
            if value in ("[N/A]", "N/A", "[Not Supported]"):
                return None
            parsed = float(value)
            if not math.isfinite(parsed):
                raise ValueError("non-finite reading")
            return parsed

        row = {
            "index": int(index),
            "name": name[:64],
            "utilizationPercent": number(util),
            "memoryUsedMiB": number(used),
            "memoryTotalMiB": number(total),
            "temperatureC": number(temp),
            "powerW": number(power),
            "vendor": "nvidia",
        }
        limits = (
            ("utilizationPercent", 0, 100),
            ("memoryUsedMiB", 0, 1048576),
            ("memoryTotalMiB", 1, 1048576),
            ("temperatureC", 0, 150),
            ("powerW", 0, 2000),
        )
        if row["memoryTotalMiB"] is None or row["memoryUsedMiB"] is None:
            raise ValueError("memory not reported")
        if (
            any(row[key] is not None and not low <= row[key] <= high for key, low, high in limits)
            or row["memoryUsedMiB"] > row["memoryTotalMiB"]
        ):
            raise ValueError("implausible GPU reading")
        for key in ("memoryUsedMiB", "memoryTotalMiB"):
            value = row[key]
            if isinstance(value, float) and value.is_integer():
                row[key] = int(value)
        gpus.append(row)
    return gpus


def nvidia_gpus(runner: Callable[[list[str], float], str] = run_quiet) -> tuple[list[dict[str, Any]], dict[str, Any]]:
    path = nvidia_smi_path() if runner is run_quiet else "nvidia-smi"
    if not path:
        return [], _source("pc-gpu", "PC GPU", "unavailable", "nvidia-smi not found")
    try:
        text = runner([path, f"--query-gpu={_NVIDIA_QUERY}", "--format=csv,noheader,nounits"], 2.5)
        gpus = parse_nvidia_csv(text)
        return gpus, _source(
            "pc-gpu", "PC GPU", "live", "NVIDIA load sampled with nvidia-smi; other adapters are listed without load"
        )
    except Exception:  # noqa: BLE001
        return [], _source("pc-gpu", "PC GPU", "error", "nvidia-smi failed or returned an unexpected reading")


_ADAPTER_CLASS = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}"


def display_adapters() -> list[dict[str, Any]]:
    """Every display adapter the driver registry lists, with dedicated VRAM when recorded.

    nvidia-smi and Win32_VideoController each see only part of a mixed NVIDIA + AMD box;
    the class key lists both cards. Names and sizes only.
    """
    if not IS_WINDOWS:
        return []
    import winreg

    adapters = []
    with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, _ADAPTER_CLASS) as root:
        for index in range(32):
            try:
                sub = winreg.EnumKey(root, index)
            except OSError:
                break
            if not sub.isdigit():
                continue
            try:
                with winreg.OpenKey(root, sub) as key:
                    name = winreg.QueryValueEx(key, "DriverDesc")[0]
                    try:
                        vram = winreg.QueryValueEx(key, "HardwareInformation.qwMemorySize")[0]
                    except OSError:
                        vram = None
            except OSError:
                continue
            label = _string(name, 64)
            if not label or "basic display" in label.lower() or "remote" in label.lower():
                continue
            size = (
                int.from_bytes(vram, "little") if isinstance(vram, bytes) else vram if isinstance(vram, int) else None
            )
            adapters.append({"name": label, "memoryBytes": size if isinstance(size, int) and size > 0 else None})
    seen, unique = set(), []
    for adapter in adapters:
        if adapter["name"] not in seen:
            seen.add(adapter["name"])
            unique.append(adapter)
    return unique


# ---------------------------------------------------------------- NVIDIA PAIR
# Ports PAIR is known to listen on (proxy :1234/:8080/:11434, engine :8081, cluster 14318-14323). A listener on one of
# them that is not owned by a recognised PAIR process is reported as unattributed, never as PAIR.
PAIR_KNOWN_PORTS = frozenset((1234, 8080, 8081, 11434, *range(14318, 14324)))
PAIR_MAX_ROWS = 16


def _bind_scope(address: Any) -> str:
    if address in ("127.0.0.1", "::1"):
        return "loopback"
    if address in ("0.0.0.0", "::"):
        return "all"
    return "address"  # bound to one specific (LAN) address


def pair_component(census: dict[str, Any] | None) -> dict[str, Any]:
    """NVIDIA PAIR on this PC from process and listener ownership only; no HTTP request is ever sent to PAIR.

    ``census`` is winsys.PairCensus.sample(): {"ok", "processes": [{pid, name, owner}], "listeners": [{pid, local,
    port}], "uninspected"}. PAIR's own engine flags are not read here, so nothing is claimed about its models, and
    its llama-server is listed as PAIR's engine, never as an AGIW lane.
    """
    base = {"id": "pair", "label": "NVIDIA PAIR", "evidence": "process+listener"}
    if not isinstance(census, dict) or census.get("ok") is not True:
        return {
            **base,
            "state": "unknown",
            "processCount": None,
            "engineCount": None,
            "listeners": [],
            "unattributedPorts": [],
            "lanExposed": None,
            "uninspected": None,
            "detail": "NVIDIA PAIR presence unknown (process list unavailable)",
        }
    processes = [
        p
        for p in census.get("processes") or []
        if isinstance(p, dict) and p.get("owner") == "pair" and type(p.get("pid")) is int
    ]
    pids = {p["pid"] for p in processes}
    engine_pids = {
        p["pid"] for p in processes if isinstance(p.get("name"), str) and p["name"].casefold() in SERVER_EXECUTABLES
    }
    listeners: list[dict[str, Any]] = []
    unattributed: list[dict[str, Any]] = []
    seen: set[tuple] = set()
    for row in census.get("listeners") or []:
        if not isinstance(row, dict) or type(row.get("port")) is not int or type(row.get("pid")) is not int:
            continue
        scope = _bind_scope(row.get("local"))
        owned = row["pid"] in pids
        key = (row["port"], scope, owned)
        if key in seen or not (owned or row["port"] in PAIR_KNOWN_PORTS):
            continue
        seen.add(key)
        if owned:
            listeners.append(
                {"port": row["port"], "bind": scope, "role": "engine" if row["pid"] in engine_pids else "pair"}
            )
        else:
            unattributed.append({"port": row["port"], "bind": scope})
    listeners.sort(key=lambda item: (item["port"], item["bind"]))
    unattributed.sort(key=lambda item: (item["port"], item["bind"]))
    lan = sorted({item["port"] for item in listeners if item["bind"] != "loopback"})
    uninspected = census.get("uninspected") if type(census.get("uninspected")) is int else 0
    if processes:
        state = "running"
        where = (
            ", ".join(
                f":{item['port']}" + (" (loopback)" if item["bind"] == "loopback" else "") for item in listeners[:8]
            )
            or "no listener seen"
        )
        qualifier = "at least " if uninspected else ""
        detail = (
            f"{qualifier}{len(processes)} PAIR process{'es' if len(processes) != 1 else ''}, {qualifier}{len(engine_pids)} "
            f"engine{'s' if len(engine_pids) != 1 else ''} (not AGIW lanes); listening on {where}"
        )
        if lan:
            detail += "; open to the LAN on " + ", ".join(f":{port}" for port in lan[:8]) + " (PAIR serves plain HTTP)"
    else:
        state = "unknown" if uninspected or unattributed else "not-seen"
        detail = "No NVIDIA PAIR process seen" + (
            f" ({uninspected} process{'es' if uninspected != 1 else ''} could not be inspected)" if uninspected else ""
        )
    if unattributed:
        detail += "; PAIR's usual ports held by unidentified processes: " + ", ".join(
            f":{item['port']}" for item in unattributed[:8]
        )
    return {
        **base,
        "state": state,
        "processCount": len(processes) if state != "unknown" and not uninspected else None,
        "engineCount": len(engine_pids) if state != "unknown" and not uninspected else None,
        "processCountAtLeast": len(processes) if uninspected else None,
        "engineCountAtLeast": len(engine_pids) if uninspected else None,
        "uninspected": uninspected,
        "listeners": listeners[:PAIR_MAX_ROWS],
        "unattributedPorts": unattributed[:PAIR_MAX_ROWS],
        "lanExposed": True if lan else None if uninspected or unattributed else False,
        "detail": detail,
    }


def pair_public(component: Any) -> dict[str, Any] | None:
    """The PAIR row as published on the share: state, counts and listener ports only."""
    if not isinstance(component, dict) or component.get("id") != "pair":
        return None
    state = component.get("state") if component.get("state") in ("running", "not-seen", "unknown") else "unknown"
    rows = component.get("listeners") if isinstance(component.get("listeners"), list) else []
    unattributed = component.get("unattributedPorts") if isinstance(component.get("unattributedPorts"), list) else []
    return {
        "state": state,
        "uninspected": component.get("uninspected") if type(component.get("uninspected")) is int else None,
        "processCount": component.get("processCount") if type(component.get("processCount")) is int else None,
        "engineCount": component.get("engineCount") if type(component.get("engineCount")) is int else None,
        "processCountAtLeast": component.get("processCountAtLeast")
        if type(component.get("processCountAtLeast")) is int
        else None,
        "engineCountAtLeast": component.get("engineCountAtLeast")
        if type(component.get("engineCountAtLeast")) is int
        else None,
        "listeners": [
            {"port": row["port"], "bind": row["bind"]}
            for row in rows[:PAIR_MAX_ROWS]
            if isinstance(row, dict)
            and type(row.get("port")) is int
            and row.get("bind") in ("loopback", "all", "address")
        ],
        "unattributedPorts": [
            {"port": row["port"], "bind": row["bind"]}
            for row in unattributed[:PAIR_MAX_ROWS]
            if isinstance(row, dict)
            and type(row.get("port")) is int
            and 1 <= row["port"] <= 65535
            and row.get("bind") in ("loopback", "all", "address")
        ],
        "lanExposed": component.get("lanExposed") if isinstance(component.get("lanExposed"), bool) else None,
    }


# ------------------------------------------------------------------- hands off
# D5: hands off the PC while any GPU is above 40 % or a game is running. This is a threshold, not a game detector:
# AGIW's own lanes also lift the 3080 Ti past 40 %, so every busy GPU carries the cause (AGIW lanes, other processes,
# mixed, or unknown), split by process from Windows' per-process GPU engine counters.
HANDS_OFF_GPU_PERCENT = 40.0
ATTRIBUTION_NEGLIGIBLE_PERCENT = 10.0
# SHQueryUserNotificationState (shellapi.h): 2 QUNS_BUSY (full-screen app), 3 QUNS_RUNNING_D3D_FULL_SCREEN,
# 4 QUNS_PRESENTATION_MODE, 7 QUNS_APP (a Windows Store app); 1 not present (locked, screen saver),
# 5 accepts notifications, 6 quiet time.
FULLSCREEN_REASONS = {3: "fullscreen-game", 2: "fullscreen-app", 7: "store-app", 4: "presentation-mode"}
QUIET_NOTIFICATION_STATES = (5, 6)


def _gpu_split(gpu: dict[str, Any], lane_pids: frozenset[int] | None) -> tuple[float | None, float | None]:
    """(AGIW lane %, other %) of one adapter's utilisation, from its busiest engine's per-process shares."""
    shares = gpu.get("engineShares")
    utilization = _number(gpu.get("utilizationPercent"), 0, 100)
    readings = gpu.get("utilizationReadings")
    if isinstance(readings, dict) and _number(readings.get("windows-gpu-counters"), 0, 100) != utilization:
        return None, None  # PDH shares cannot explain a higher reading from another source.
    if (
        lane_pids is None
        or utilization is None
        or not isinstance(shares, list)
        or not shares
        or len(shares) > 64
        or gpu.get("engineSharesComplete") is False
    ):
        return None, None
    lane = other = 0.0
    for share in shares[:64]:
        pid = share.get("pid") if isinstance(share, dict) else None
        value = _number(share.get("percent"), 0, 10000) if isinstance(share, dict) else None
        if type(pid) is not int or value is None:
            return None, None  # one unreadable share voids the split rather than guessing
        if pid in lane_pids:
            lane += value
        else:
            other += value
    total = lane + other
    if total <= 0:
        return None, None
    return round(utilization * lane / total, 1), round(utilization * other / total, 1)


def _hands_off_gpu_rows(gpus, readable, lane_pids, unknown):
    rows = []
    causes = []
    for gpu in gpus if readable else []:
        if not isinstance(gpu, dict):
            unknown.append("gpu-load-unknown")
            continue
        utilization = _number(gpu.get("utilizationPercent"), 0, 100)
        readings = gpu.get("utilizationReadings")
        readings = (
            {key: _number(readings.get(key), 0, 100) for key in ("nvidia-smi", "windows-gpu-counters")}
            if isinstance(readings, dict)
            else {}
        )
        known = [value for value in (utilization, *readings.values()) if value is not None]
        utilization = max(known) if known else None
        agiw, other = _gpu_split({**gpu, "utilizationPercent": utilization}, lane_pids)
        engine = _string(gpu.get("busiestEngine"), 32)
        row = {
            "index": gpu.get("index") if type(gpu.get("index")) is int else None,
            "name": _string(gpu.get("name"), 64),
            "utilizationPercent": utilization,
            "agiwPercent": agiw,
            "otherPercent": other,
            "cause": None,
        }
        if readings:
            row["utilizationReadings"] = readings
        if utilization is None:
            unknown.append("gpu-load-unknown")
        elif utilization > HANDS_OFF_GPU_PERCENT:
            if agiw is None:
                cause = "unknown"
            elif other < ATTRIBUTION_NEGLIGIBLE_PERCENT:
                cause = "agiw-lanes"
            elif agiw < ATTRIBUTION_NEGLIGIBLE_PERCENT:
                cause = "other-processes"
            else:
                cause = "mixed"
            row["cause"] = cause
            # Load on the 3D engine from other processes is what a game looks like; compute lanes use other engines.
            if cause in ("other-processes", "mixed") and engine and engine.casefold() == "3d":
                row["graphics"] = True
            causes.append(cause)
        rows.append(row)
    return rows, causes


def _hands_off_cause(fullscreen, reasons, causes, unknown):
    if fullscreen == "fullscreen-game":
        cause = "game"
    elif not causes:
        cause = "fullscreen" if reasons else None
    elif "unknown" in causes:
        cause = "unknown"
    elif "mixed" in causes or {"agiw-lanes", "other-processes"}.issubset(causes):
        cause = "mixed"
    elif "other-processes" in causes:
        cause = "other-processes"
    else:
        cause = "agiw-lanes" if fullscreen == "none" and not unknown else "unknown"
    return cause


def hands_off(
    gpus: list[dict[str, Any]] | None,
    *,
    gpu_live: bool,
    lane_pids: frozenset[int] | None,
    notification_state: Any,
    gpu_complete: bool = True,
) -> dict[str, Any]:
    """The hands-off flag (``handsOff``, never ``gaming``).

    active True: a GPU is above 40 % or a game/app/presentation suppresses notifications. active False: every GPU has a live
    reading at or below 40 % and the session reports no full-screen app. Anything unread makes it None (unknown);
    unknown is never shown as clear.
    """
    reasons: list[str] = []
    unknown: list[str] = []
    rows: list[dict[str, Any]] = []
    readable = gpu_live is True and isinstance(gpus, list) and bool(gpus)
    if not readable or not gpu_complete:
        unknown.append("gpu-load-unknown")
    rows, causes = _hands_off_gpu_rows(gpus, readable, lane_pids, unknown)
    if causes:
        reasons.append("gpu-busy")
    fullscreen = None
    if type(notification_state) is int and notification_state in FULLSCREEN_REASONS:
        fullscreen = FULLSCREEN_REASONS[notification_state]
        reasons.append(fullscreen)
    elif type(notification_state) is int and notification_state in QUIET_NOTIFICATION_STATES:
        fullscreen = "none"
    else:
        unknown.append("fullscreen-unknown")
    unknown = list(dict.fromkeys(unknown))
    active = True if reasons else None if unknown else False
    cause = _hands_off_cause(fullscreen, reasons, causes, unknown)
    busy = [row for row in rows if row["cause"]]
    if active is True:
        parts = [
            f"{row['name'] or 'GPU'} at {row['utilizationPercent']:.0f}%"
            + (
                f" (AGIW lanes {row['agiwPercent']:.0f}%, other {row['otherPercent']:.0f}%)"
                if row["agiwPercent"] is not None
                else " (cause unknown)"
            )
            for row in busy[:8]
        ]
        if len(busy) > 8:
            parts.append(f"{len(busy) - 8} more busy GPUs")
        if fullscreen in FULLSCREEN_REASONS.values():
            parts.append(
                {
                    "fullscreen-game": "a full-screen game is running",
                    "fullscreen-app": "a full-screen app is running",
                    "store-app": "a Windows Store app is running",
                    "presentation-mode": "presentation mode is on",
                }[fullscreen]
            )
        detail = "Hands off: " + "; ".join(parts)
        if cause == "agiw-lanes":
            detail += " (AGIW's own lane work)"
    elif active is False:
        detail = f"Clear: every GPU at or below {HANDS_OFF_GPU_PERCENT:.0f}% and no full-screen app"
    else:
        detail = "Unknown: " + ", ".join(
            {"gpu-load-unknown": "GPU load not read", "fullscreen-unknown": "full-screen state not read"}[u]
            for u in unknown
        )
    return {
        "active": active,
        "state": {True: "hands-off", False: "clear", None: "unknown"}[active],
        "reasons": reasons,
        "unknown": unknown,
        "cause": cause,
        "agiwOnly": (cause == "agiw-lanes") if active is True and cause != "unknown" else None,
        "thresholdPercent": HANDS_OFF_GPU_PERCENT,
        "fullscreen": fullscreen,
        "gpus": sorted(rows, key=lambda row: row["cause"] is None)[:8],
        "detail": detail,
    }


def hands_off_public(value: Any) -> dict[str, Any]:
    """handsOff as published in presence and status: categories and percentages only, never process names."""
    if not isinstance(value, dict) or value.get("active") not in (True, False, None):
        return {
            "active": None,
            "state": "unknown",
            "reasons": [],
            "unknown": [],
            "cause": None,
            "agiwOnly": None,
            "thresholdPercent": HANDS_OFF_GPU_PERCENT,
            "gpus": [],
        }

    def words(items):
        return (
            [item for item in items if isinstance(item, str) and item.isprintable()][:8]
            if isinstance(items, list)
            else []
        )

    gpus = []
    for row in (value.get("gpus") if isinstance(value.get("gpus"), list) else [])[:8]:
        if isinstance(row, dict):
            gpus.append(
                {
                    key: row.get(key)
                    for key in (
                        "index",
                        "name",
                        "utilizationPercent",
                        "agiwPercent",
                        "otherPercent",
                        "cause",
                        "utilizationReadings",
                    )
                }
            )
    active = value.get("active")
    return {
        "active": active,
        "state": {True: "hands-off", False: "clear", None: "unknown"}[active],
        "reasons": words(value.get("reasons")),
        "unknown": words(value.get("unknown")),
        "cause": _string(value.get("cause"), 24),
        "agiwOnly": value.get("agiwOnly") if isinstance(value.get("agiwOnly"), bool) else None,
        "thresholdPercent": HANDS_OFF_GPU_PERCENT,
        "gpus": gpus,
    }
