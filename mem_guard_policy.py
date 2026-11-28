"""Configuration, pressure classification and memory admission policy."""

from __future__ import annotations

import dataclasses
import os
from typing import TYPE_CHECKING, Any, Optional

if TYPE_CHECKING:
    import mem_guard as _guard

GiB = _guard.GiB

_RANK = {"ok": 0, "watch": 1, "unknown": 1, "tight": 2, "critical": 3}
PRESSURE_LABEL = {1: "normal", 2: "warning", 4: "critical"}
HEAVY_BYTES = 2 * GiB


SWAP_TREND_MIN_SECONDS = 5.0
SWAP_TREND_MAX_SECONDS = 15.0
SWAP_TREND_MAX_AGE_SECONDS = 1.0
SWAP_TREND_MAX_SWAPINS_BYTES = 1 << 20
SWAP_TREND_MIN_AVAILABLE_PERCENT = 50.0
SWAP_TREND_MIN_VM_FREE_GIB = 20.0


CONFIG_MAX = 16 << 10


DEFAULTS: dict[str, Any] = {
    "critical_available_percent": 10.0,
    "tight_available_percent": 20.0,
    "watch_available_percent": 35.0,
    "critical_swap_fraction": 0.50,
    "tight_swap_fraction": 0.25,
    "watch_swap_fraction": 0.10,
    "tight_compressor_fraction": 0.40,
    "watch_compressor_fraction": 0.25,
    "critical_vm_free_gib": 10.0,
    "floor_gib": 4.0,
    "floor_fraction": 0.10,
    "pause_after_seconds": 10.0,
    "resume_after_seconds": 30.0,
    "max_pause_seconds": 1200.0,
    "notify_cooldown_seconds": 300.0,
    "notifications": True,
    "level_file_max_age_seconds": 3.0,
}
_BOUNDS = {
    "critical_available_percent": (0, 100),
    "tight_available_percent": (0, 100),
    "watch_available_percent": (0, 100),
    "critical_swap_fraction": (0, 4),
    "tight_swap_fraction": (0, 4),
    "watch_swap_fraction": (0, 4),
    "tight_compressor_fraction": (0, 1),
    "watch_compressor_fraction": (0, 1),
    "critical_vm_free_gib": (0, 1024),
    "floor_gib": (0, 1024),
    "floor_fraction": (0, 0.9),
    "pause_after_seconds": (1, 3600),
    "resume_after_seconds": (1, 3600),
    "max_pause_seconds": (60, 86400),
    "notify_cooldown_seconds": (0, 86400),
    "level_file_max_age_seconds": (1, 600),
}


def default_config() -> dict[str, Any]:
    defaults = _guard.DEFAULTS

    cfg = dict(defaults)
    cfg["notes"] = []
    return cfg


def load_config(path: Optional[os.PathLike] = None, *, uid: Optional[int] = None) -> dict[str, Any]:
    """Defaults overlaid with the user's config file. Unknown keys are ignored, out-of-range
    values keep their default, and a file that is not a small regular file owned by the user
    is ignored as a whole; each of those adds a note that classify() reports as a reason."""
    _bounds = _guard._BOUNDS
    config_max = _guard.CONFIG_MAX
    config_path = _guard.CONFIG_PATH
    defaults = _guard.DEFAULTS
    path_type = _guard.Path
    _clean_text = _guard._clean_text
    _number_in = _guard._number_in
    default_config = _guard.default_config
    errno = _guard.errno
    json = _guard.json
    os = _guard.os
    stat = _guard.stat

    cfg = default_config()
    notes: list[str] = cfg["notes"]
    target = path_type(path) if path is not None else config_path
    owner = os.getuid() if uid is None else uid
    try:
        fd = os.open(target, os.O_RDONLY | os.O_NOFOLLOW | getattr(os, "O_NONBLOCK", 0))
    except FileNotFoundError:
        return cfg
    except OSError as error:
        why = "a symlink" if error.errno == errno.ELOOP else "unreadable"
        notes.append(f"config ignored: {target.name} is {why}")
        return cfg
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode):
            raise ValueError("not a regular file")
        if info.st_uid != owner:
            raise ValueError("not owned by you")
        if info.st_size > config_max:
            raise ValueError("larger than 16 KiB")
        data = b""
        while len(data) <= config_max:
            part = os.read(fd, config_max + 1 - len(data))
            if not part:
                break
            data += part
        if len(data) > config_max:
            raise ValueError("larger than 16 KiB")
        raw = json.loads(data.decode("utf-8"))
        if not isinstance(raw, dict):
            raise ValueError("not a JSON object")
    except (OSError, ValueError, RecursionError) as error:
        # RecursionError: Python 3.9's json raises it for a small but deeply nested file.
        notes.append(f"config ignored: {_clean_text(str(error), 80) or 'unreadable'}")
        return cfg
    finally:
        os.close(fd)
    for key, value in raw.items():
        if key not in defaults:
            continue
        if isinstance(defaults[key], bool):
            if type(value) is bool:
                cfg[key] = value
            else:
                notes.append(f"config value {key} ignored")
            continue
        low, high = _bounds[key]
        number = _number_in(value, low, high)
        if number is None:
            notes.append(f"config value {key} ignored (out of range)")
        else:
            cfg[key] = number
    return cfg


def _cfg(cfg: Optional[dict]) -> dict[str, Any]:
    default_config = _guard.default_config

    if not cfg:
        return default_config()
    merged = default_config()
    merged.update(cfg)
    return merged


@dataclasses.dataclass(frozen=True)
class SwapEvidence:
    """Two samples taken by one caller. A prior CLI status or level file cannot supply this."""

    first: dict
    second: dict
    windowSeconds: float
    ageSeconds: float


def _swap_sample_eligible(state: Any, cfg: dict) -> bool:
    """A kernel sample with ample signals; availability is not free physical bytes."""
    swap_trend_min_available_percent = _guard.SWAP_TREND_MIN_AVAILABLE_PERCENT
    swap_trend_min_vm_free_gib = _guard.SWAP_TREND_MIN_VM_FREE_GIB
    gib = _guard.GiB
    _bytes_or_none = _guard._bytes_or_none
    _int_in = _guard._int_in
    _number_in = _guard._number_in

    if not isinstance(state, dict) or state.get("levelSource") != "sysctl":
        return False
    ram = _int_in(state.get("ramBytes"), 1, 1 << 52)
    swap = _bytes_or_none(state.get("swapUsedBytes"))
    avail = _number_in(state.get("availablePercent"), 0, 100)
    vm_free = _bytes_or_none(state.get("vmFreeBytes"))
    if (
        _int_in(state.get("pressure"), 1, 4) != 1
        or ram is None
        or swap is None
        or avail is None
        or vm_free is None
        or avail < max(swap_trend_min_available_percent, cfg["watch_available_percent"])
        or vm_free < max(swap_trend_min_vm_free_gib, 2 * cfg["critical_vm_free_gib"]) * gib
    ):
        return False
    fraction = swap / ram
    if not cfg["tight_swap_fraction"] <= fraction < cfg["critical_swap_fraction"]:
        return False
    return (
        _bytes_or_none(state.get("swapInBytes")) is not None
        and _bytes_or_none(state.get("swapOutBytes")) is not None
        and _number_in(state.get("vmStatSampledAt"), 0, 1 << 40) is not None
    )


def _swap_only_tight(state: dict, cfg: dict) -> bool:
    _swap_sample_eligible = _guard._swap_sample_eligible
    classify = _guard.classify

    if not _swap_sample_eligible(state, cfg):
        return False
    # A concurrent pressure, availability, compressor or VM-space reason retains its own level.
    without_swap = dict(state, swapUsedBytes=None)
    return classify(without_swap, cfg)[0] in ("ok", "watch")


def _quiet_swap_evidence(state: dict, cfg: dict, evidence: Any) -> bool:
    swap_trend_max_age_seconds = _guard.SWAP_TREND_MAX_AGE_SECONDS
    swap_trend_max_seconds = _guard.SWAP_TREND_MAX_SECONDS
    swap_trend_max_swapins_bytes = _guard.SWAP_TREND_MAX_SWAPINS_BYTES
    swap_trend_min_seconds = _guard.SWAP_TREND_MIN_SECONDS
    evidence_type = _guard.SwapEvidence
    _number_in = _guard._number_in
    _swap_only_tight = _guard._swap_only_tight
    _swap_sample_eligible = _guard._swap_sample_eligible

    if (
        not isinstance(evidence, evidence_type)
        or evidence.second is not state
        or _number_in(evidence.windowSeconds, swap_trend_min_seconds, swap_trend_max_seconds) is None
        or _number_in(evidence.ageSeconds, 0, swap_trend_max_age_seconds) is None
        or not _swap_sample_eligible(evidence.first, cfg)
        or not _swap_only_tight(state, cfg)
        or evidence.first["ramBytes"] != state["ramBytes"]
        or state["vmStatSampledAt"] <= evidence.first["vmStatSampledAt"]
    ):
        return False
    first, second = evidence.first, state
    if second["swapUsedBytes"] > first["swapUsedBytes"]:
        return False
    swapins = second["swapInBytes"] - first["swapInBytes"]
    swapouts = second["swapOutBytes"] - first["swapOutBytes"]
    return 0 <= swapins <= swap_trend_max_swapins_bytes and swapouts == 0


def _rule_pressure(pressure: Optional[int], hits: dict) -> None:
    if pressure == 4:
        hits["critical"].append("macOS memory pressure: critical")
    elif pressure == 2:
        hits["tight"].append("macOS memory pressure: warning")


def _rule_available(avail: Optional[float], cfg: dict, hits: dict) -> None:
    if avail is not None:
        text = f"only {avail:.0f}% of memory available"
        if avail < cfg["critical_available_percent"]:
            hits["critical"].append(text)
        elif avail < cfg["tight_available_percent"]:
            hits["tight"].append(text)
        elif avail < cfg["watch_available_percent"]:
            hits["watch"].append(text)


def _rule_swap(
    swap: Optional[int], ram: Optional[int], s: dict, cfg: dict, swap_evidence: Optional[SwapEvidence], hits: dict
) -> None:
    _quiet_swap_evidence = _guard._quiet_swap_evidence
    gb = _guard.gb

    if swap is not None and ram:
        fraction = swap / ram
        text = f"swap {gb(swap)} ({fraction * 100:.0f}% of RAM)"
        if fraction >= cfg["critical_swap_fraction"]:
            hits["critical"].append(text)
        elif fraction >= cfg["tight_swap_fraction"]:
            if _quiet_swap_evidence(s, cfg, swap_evidence):
                hits["watch"].append(text + " (no swap growth or swapouts during fresh confirmation)")
            else:
                hits["tight"].append(text)
        elif fraction >= cfg["watch_swap_fraction"]:
            hits["watch"].append(text)


def _rule_compressor(
    compressed: Optional[int],
    ram: Optional[int],
    pressure: Optional[int],
    avail: Optional[float],
    cfg: dict,
    hits: dict,
) -> None:
    gb = _guard.gb

    if compressed is not None and ram:
        fraction = compressed / ram
        text = f"compressor {gb(compressed)} ({fraction * 100:.0f}% of RAM)"
        # Compressor occupancy lags: it stays high long after pressure has passed. On its own it
        # raises the level only to watch; it counts toward tight when the kernel agrees memory is
        # short (pressure warning or worse, or availability already below the watch threshold).
        corroborated = (pressure is not None and pressure >= 2) or (
            avail is not None and avail < cfg["watch_available_percent"]
        )
        if fraction >= cfg["tight_compressor_fraction"] and corroborated:
            hits["tight"].append(text)
        elif fraction >= cfg["tight_compressor_fraction"]:
            hits["watch"].append(text)
        elif fraction >= cfg["watch_compressor_fraction"]:
            hits["watch"].append(text)


def _rule_vm_free(vm_free: Optional[int], cfg: dict, hits: dict) -> None:
    gib = _guard.GiB
    gb = _guard.gb

    if vm_free is not None and vm_free < cfg["critical_vm_free_gib"] * gib:
        hits["critical"].append(f"VM volume has only {gb(vm_free)} free")


def _source_reason(s: dict, level: str, reasons: list[str]) -> None:
    _number_in = _guard._number_in

    source = s.get("levelSource")
    if level != "unknown" and source == "level-file":
        age = _number_in(s.get("levelAgeSeconds"), 0, 86400)
        reasons.append(
            "read from the monitor's level file"
            + (f" ({age:.0f} s old)" if age is not None else "")
            + ": this process cannot read the kernel's memory sysctls"
        )
    elif level != "unknown" and source == "memory_pressure":
        reasons.append(
            "availability from memory_pressure -Q: this process cannot read the kernel's "
            "pressure level or swap (no fresh level file)"
        )


def classify(
    state: Optional[dict], cfg: Optional[dict] = None, *, swap_evidence: Optional[SwapEvidence] = None
) -> tuple[str, list[str]]:
    """(level, reasons): ok < watch < tight < critical, or 'unknown' when neither the kernel's
    pressure level nor its available percentage is readable. Missing inputs never raise the
    level by themselves."""
    pressure_label = _guard.PRESSURE_LABEL
    _bytes_or_none = _guard._bytes_or_none
    _cfg = _guard._cfg
    _int_in = _guard._int_in
    _number_in = _guard._number_in
    _rule_available = _guard._rule_available
    _rule_compressor = _guard._rule_compressor
    _rule_pressure = _guard._rule_pressure
    _rule_swap = _guard._rule_swap
    _rule_vm_free = _guard._rule_vm_free
    _source_reason = _guard._source_reason

    cfg = _cfg(cfg)
    s = state if isinstance(state, dict) else {}
    pressure = _int_in(s.get("pressure"), 1, 4)
    pressure = pressure if pressure in pressure_label else None
    avail = _number_in(s.get("availablePercent"), 0, 100)
    ram = _int_in(s.get("ramBytes"), 1, 1 << 52)
    swap = _bytes_or_none(s.get("swapUsedBytes"))
    compressed = _bytes_or_none(s.get("compressedBytes"))
    vm_free = _bytes_or_none(s.get("vmFreeBytes"))
    hits: dict[str, list[str]] = {"critical": [], "tight": [], "watch": []}

    _rule_pressure(pressure, hits)
    _rule_available(avail, cfg, hits)
    _rule_swap(swap, ram, s, cfg, swap_evidence, hits)
    _rule_compressor(compressed, ram, pressure, avail, cfg, hits)
    _rule_vm_free(vm_free, cfg, hits)

    level = next((name for name in ("critical", "tight", "watch") if hits[name]), "ok")
    reasons = hits["critical"] + hits["tight"] + hits["watch"]
    if pressure is None and avail is None:
        level = "unknown"
        reasons.insert(0, "memory state unknown: macOS pressure and availability unreadable")
    reasons.extend(str(note) for note in cfg.get("notes") or [])
    # Said last, so a refusal's first reason is still the memory reason itself.
    _source_reason(s, level, reasons)
    return level, reasons


@dataclasses.dataclass(frozen=True)
class Decision:
    allowed: bool
    level: str
    reason: str
    availableBytes: Optional[int]
    kind: str = "light"
    needBytes: int = 0
    suggestion: Optional[str] = None

    def to_dict(self) -> dict[str, Any]:
        dataclasses = _guard.dataclasses

        return dataclasses.asdict(self)


def _kind_and_need(need_bytes: Any, kind: Optional[str]) -> tuple[str, int]:
    heavy_bytes = _guard.HEAVY_BYTES
    _number_in = _guard._number_in

    need = _number_in(need_bytes, 0, float(1 << 50))
    if need is None:
        return "heavy", heavy_bytes  # an unknown size is treated as heavy work
    size = int(need)
    derived = "heavy" if size >= heavy_bytes else "light"
    # An explicit kind wins only when it is stricter than the size implies.
    return ("heavy" if kind == "heavy" else derived), size


def admit(
    need_bytes: Any,
    kind: Optional[str] = None,
    state: Optional[dict] = None,
    cfg: Optional[dict] = None,
    *,
    swap_evidence: Optional[SwapEvidence] = None,
) -> Decision:
    """May this work start? Never raises: on any internal failure light work is admitted
    (fail-open) and heavy work refused (fail-closed)."""
    heavy_bytes = _guard.HEAVY_BYTES
    decision_type = _guard.Decision
    _admit = _guard._admit
    _cfg = _guard._cfg
    _debug_once = _guard._debug_once
    _kind_and_need = _guard._kind_and_need
    gb = _guard.gb

    try:
        return _admit(need_bytes, kind, state or {}, _cfg(cfg), swap_evidence)
    except Exception as exc:  # noqa: BLE001 - admit() must never raise; fail-open light, fail-closed heavy
        _debug_once("admit", exc)
        k, need = ("heavy", heavy_bytes)
        try:
            k, need = _kind_and_need(need_bytes, kind)
        except Exception as exc:  # noqa: BLE001 - unclassifiable request keeps the heavy default (fail-closed)
            _debug_once("admit-kind", exc)
        if k == "light":
            return decision_type(
                True, "unknown", f"memory state unknown; light work ({gb(need)}) admitted", None, k, need
            )
        return decision_type(False, "unknown", f"memory state unknown; heavy work ({gb(need)}) refused", None, k, need)


def _admit(
    need_bytes: Any, kind: Optional[str], state: dict, cfg: dict, swap_evidence: Optional[SwapEvidence] = None
) -> Decision:
    decision_type = _guard.Decision
    gib = _guard.GiB
    _int_in = _guard._int_in
    _kind_and_need = _guard._kind_and_need
    _number_in = _guard._number_in
    classify = _guard.classify
    gb = _guard.gb

    k, need = _kind_and_need(need_bytes, kind)
    level, reasons = classify(state, cfg, swap_evidence=swap_evidence)
    ram = _int_in(state.get("ramBytes"), 1, 1 << 52)
    percent = _number_in(state.get("availablePercent"), 0, 100)
    available = int(percent * ram / 100) if percent is not None and ram else None
    floor = max(cfg["floor_gib"] * gib, cfg["floor_fraction"] * ram if ram else 0.0)
    fits = available is not None and available - need >= floor
    what = f"{k} work ({gb(need)})"
    why = reasons[0] if reasons else level

    def decide(allowed: bool, reason: str) -> decision_type:
        return decision_type(allowed, level, reason, available, k, need)

    def headroom() -> str:
        return f"{gb(available)} available, {what} would leave {gb(max(0, available - need))} (floor {gb(floor)})"

    if level == "critical":
        return decide(False, f"memory is critical ({why}); {what} refused until it recovers")
    if level == "tight":
        if k == "heavy":
            return decide(False, f"memory is tight ({why}); {what} refused")
        if available is None:
            return decide(True, f"memory is tight ({why}) and the available amount is unknown; {what} admitted")
        if fits:
            return decide(True, f"memory is tight ({why}) but {headroom()}; admitted")
        return decide(False, f"memory is tight ({why}); {headroom()}; refused")
    if level in ("watch", "unknown"):
        prefix = "memory state unknown" if level == "unknown" else f"memory needs watching ({why})"
        if k == "light":
            return decide(True, f"{prefix}; {what} admitted")
        if available is None:
            return decide(False, f"{prefix}; {what} refused until memory can be measured")
        if fits:
            return decide(True, f"{prefix}; {headroom()}; admitted")
        return decide(False, f"{prefix}; {headroom()}; refused")
    # ok
    if available is None:
        if k == "light":
            return decide(True, f"memory ok but the available amount is unknown; {what} admitted")
        return decide(False, f"the available amount is unknown; {what} refused")
    if fits:
        return decide(True, f"memory ok; {headroom()}; admitted")
    return decide(False, f"{headroom()}; refused")
