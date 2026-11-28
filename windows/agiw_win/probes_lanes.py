"""Lane configuration, endpoint evidence and live decode rates."""

from __future__ import annotations

import json
import math
from pathlib import Path
from typing import Any

from .probes_common import (
    DEFAULT_SHARE_ROOT,
    HTTP_MAX_BYTES,
    HTTP_TIMEOUT,
    Fetch,
    OwnerUnverified,
    _number,
    _source,
    _string,
    http_get_json,
    parse_slot_speculative,
    read_json,
)

MAX_SLOTS = 32

SLOTS_TIMEOUT = 4.0

# The required lanes. There is deliberately no built-in port or model: a lane is probed only when
# windows-llm-pipeline/config.json declares it. An unreadable config must not guess a port.
LANE_IDS = ("fast", "deep")


def unconfigured_lane(lane_id: str, reason: str = "missing") -> dict[str, Any]:
    """A required lane with no declaration: shown as an explicit unknown row, never probed (fail closed)."""
    label = {"unreadable": "config unreadable", "ambiguous": "config ambiguous"}.get(reason, "not configured")
    return {
        "id": lane_id,
        "port": None,
        "alias": f"{lane_id} lane ({label})",
        "device": "unknown",
        "undeclared": True,
        "configReason": reason,
    }


def ambiguous_lane_ids(specs: list[dict[str, Any]]) -> list[str]:
    """Ids of declared lanes that share a port or an alias with another declared lane. Process ownership is
    attributed by port and model rows are keyed by alias, so a shared value cannot be told apart: every lane
    involved is ambiguous and none of them may be probed."""
    declared = [spec for spec in specs if not spec.get("undeclared")]
    clash = set()
    for key in ("port", "alias"):
        counts: dict[Any, int] = {}
        for spec in declared:
            if spec.get(key) is not None:
                counts[spec[key]] = counts.get(spec[key], 0) + 1
        clash.update(spec["id"] for spec in declared if spec.get(key) is not None and counts[spec[key]] > 1)
    return [spec["id"] for spec in declared if spec["id"] in clash]


# ----------------------------------------------------------------- lane config
def lane_specs(share_root: Path = DEFAULT_SHARE_ROOT) -> tuple[list[dict[str, Any]], dict[str, Any]]:
    """The declared lanes from windows-llm-pipeline/config.json runtime.lanes. Without a usable declaration every
    required lane is an unconfigured, unprobed unknown row: the observer fails closed instead of guessing ports."""
    path = share_root / "windows-llm-pipeline" / "config.json"
    try:
        config = read_json(path)
        runtime = config.get("runtime") if isinstance(config, dict) else None
        raw = runtime.get("lanes") if isinstance(runtime, dict) else None
        if not isinstance(raw, dict):
            raise ValueError("runtime.lanes missing")
        specs = []
        missing = []
        for lane_id in LANE_IDS:
            lane = raw.get(lane_id)
            if not isinstance(lane, dict):
                missing.append(lane_id)
                continue
            port, alias = lane.get("port"), _string(lane.get("alias"), 80)
            if (
                isinstance(port, int)
                and not isinstance(port, bool)
                and 1 <= port <= 65535
                and alias
                and alias == lane.get("alias")
            ):
                specs.append(
                    {
                        "id": lane_id,
                        "port": port,
                        "alias": alias,
                        "device": _string(lane.get("device"), 32) or "unknown",
                        "context": _number(lane.get("context"), 1, 1 << 24),
                        "parallel": _number(lane.get("parallel"), 1, 256),
                    }
                )
            else:
                missing.append(lane_id)
        # Two lanes may not share a port or an alias: ownership is attributed by port and models are keyed by
        # alias, so a duplicate would collapse into one lane. Every lane in a clash fails closed, before any probe.
        ambiguous = ambiguous_lane_ids(specs)
        specs = [spec for spec in specs if spec["id"] not in ambiguous]
        if specs or ambiguous:
            layout_block = runtime.get("lane_layout")
            layout = _string(layout_block.get("name"), 64) if isinstance(layout_block, dict) else None
            for lane_id in missing:
                # Never drop a required lane silently: it stays on the map as an explicit unknown row.
                specs.append(unconfigured_lane(lane_id))
            for lane_id in ambiguous:
                specs.append(unconfigured_lane(lane_id, "ambiguous"))
            specs.sort(key=lambda spec: LANE_IDS.index(spec["id"]))
            detail = f"Declared in windows-llm-pipeline/config.json{f' · layout {layout}' if layout else ''}"
            problems = []
            if missing:
                problems.append(f"{', '.join(missing)} lane missing or malformed (shown as unknown, not probed)")
            if ambiguous:
                problems.append(
                    f"{', '.join(ambiguous)} lane port or alias declared more than once "
                    "(ambiguous; shown as unknown, not probed)"
                )
            if problems:
                return specs, _source("lane-config", "Lane layout", "error", detail + " · " + " · ".join(problems))
            return specs, _source("lane-config", "Lane layout", "live", detail)
        return [unconfigured_lane(lane_id) for lane_id in LANE_IDS], _source(
            "lane-config", "Lane layout", "error", "Required lanes missing or malformed in pipeline config; not probed"
        )
    except (OSError, ValueError, KeyError, TypeError, AttributeError, json.JSONDecodeError):
        return [unconfigured_lane(lane_id, "unreadable") for lane_id in LANE_IDS], _source(
            "lane-config",
            "Lane layout",
            "unavailable",
            "Pipeline config unreadable; no lane is probed until windows-llm-pipeline/config.json declares it",
        )


# ------------------------------------------------------------------ lane probe
def _model_ids(payload: Any) -> list[str | None]:
    data = payload.get("data") if isinstance(payload, dict) else None
    if not isinstance(data, list):
        return []
    return [
        item.get("id") if isinstance(item, dict) and isinstance(item.get("id"), str) else None for item in data[:33]
    ]


def _slot(raw: Any) -> dict[str, Any] | None:
    if not isinstance(raw, dict) or not isinstance(raw.get("is_processing"), bool):
        return None
    task = raw.get("id_task")
    slot_id = raw.get("id")
    slot = {
        "id": slot_id if isinstance(slot_id, int) and not isinstance(slot_id, bool) and 0 <= slot_id <= 4096 else None,
        "isProcessing": raw["is_processing"],
        "nCtx": _number(raw.get("n_ctx"), 0, 1 << 24),
        "taskId": task if isinstance(task, int) and not isinstance(task, bool) and task >= 0 else None,
    }
    if slot["isProcessing"]:
        next_token = raw.get("next_token")
        current = (
            next_token[0] if isinstance(next_token, list) and next_token and isinstance(next_token[0], dict) else {}
        )
        decoded = current.get("n_decoded") if "n_decoded" in current else raw.get("n_decoded")
        slot["decodedTokens"] = _number(decoded, 0, 1 << 30)
    slot.update(parse_slot_speculative(raw))
    return slot


def _apply_lane_slots(lane: dict[str, Any], payload: Any) -> dict[str, Any]:
    raw_slots = payload.get("slots") if isinstance(payload, dict) else payload
    if isinstance(payload, dict) and (payload.get("complete") is False or payload.get("truncated") is True):
        lane["status"], lane["detail"] = "slots_unknown", "Slot list incomplete or truncated"
        return lane
    if not isinstance(raw_slots, list) or not raw_slots or len(raw_slots) > MAX_SLOTS:
        lane["status"], lane["detail"] = "slots_unknown", "Slot list malformed or too long"
        return lane
    slots = [_slot(raw) for raw in raw_slots]
    ids = [slot["id"] if slot else None for slot in slots]
    # Complete evidence only: every slot has a distinct integer id, so none can hide behind a duplicate.
    if (
        any(slot is None for slot in slots)
        or any(not isinstance(i, int) or isinstance(i, bool) for i in ids)
        or len(set(ids)) != len(ids)
    ):
        lane["status"], lane["detail"] = "slots_unknown", "Slot state incomplete or ambiguous"
        return lane
    busy = [slot for slot in slots if slot["isProcessing"]]
    lane.update(slots=slots, slotsBusy=len(busy), slotsTotal=len(slots), status="busy" if busy else "idle")
    if busy:
        # Decoded tokens > 0 on any busy slot means output is being generated; exactly 0 on every busy
        # slot means the lane is still evaluating a prompt (the Mac edition's "busy" phase).
        decoded = [slot.get("decodedTokens") for slot in busy]
        if any(type(count) in (int, float) and count > 0 for count in decoded):
            lane["phase"] = "generating"
        elif all(type(count) in (int, float) and count == 0 for count in decoded):
            lane["phase"] = "busy"
        else:
            # A busy slot without a decode count could be reading its prompt or generating: say unknown.
            lane["phase"] = "unknown"
    else:
        lane["phase"] = "idle"
    return lane


def probe_lane(
    spec: dict[str, Any], fetch: Fetch = http_get_json, host: str = "127.0.0.1", slots_timeout: float = SLOTS_TIMEOUT
) -> dict[str, Any]:
    """One llama-server lane: health, served identity (must equal the declared alias) and slot activity.

    status: unreachable | loading | identity_mismatch | no_identity | slots_unknown | idle | busy.
    Activity is claimed only from a complete, well-formed slot list on a lane serving
    exactly the declared model, because llama-server ignores the request's model field.
    """
    undeclared = spec.get("undeclared") or spec.get("port") is None
    endpoint = None if undeclared else f"http://{host}:{spec['port']}"
    lane = {
        "id": spec["id"],
        "port": spec.get("port"),
        "endpoint": endpoint,
        "expectedModel": spec["alias"],
        "servedModel": None,
        "modelBytes": None,
        "status": "unknown",
        "slots": [],
        "slotsBusy": None,
        "slotsTotal": None,
        "phase": None,
        "detail": None,
        "device": spec.get("device"),
    }
    if undeclared:
        lane["status"] = "undeclared"
        lane["configReason"] = spec.get("configReason", "missing")
        lane["detail"] = {
            "unreadable": "Lane config unreadable; lane unknown, not probed",
            "ambiguous": "Lane port or alias declared more than once in windows-llm-pipeline/config.json; "
            "lane ambiguous, not probed",
        }.get(lane["configReason"], "Lane missing or malformed in windows-llm-pipeline/config.json; not probed")
        return lane
    try:
        health = fetch(endpoint + "/health", HTTP_TIMEOUT, HTTP_MAX_BYTES)
    except OwnerUnverified:
        lane["detail"] = "Lane port ownership unavailable; not probed"
        return lane
    except Exception as error:  # noqa: BLE001 - any failure is "unreachable"
        loading = str(error).partition(":")[0] == "HTTP Error 503"
        lane["status"] = "loading" if loading else "unreachable"
        lane["detail"] = "Model loading (health 503)" if loading else "No answer on the lane port"
        return lane
    health_status = health.get("status") if isinstance(health, dict) else None
    if health_status != "ok":
        loading = isinstance(health_status, str) and health_status in ("loading", "loading model")
        lane["status"] = "loading" if loading else "health_unknown"
        lane["detail"] = (
            f"Health reports {health_status}" if loading else "Lane health response invalid or unrecognised"
        )
        return lane
    try:
        payload = fetch(endpoint + "/v1/models", HTTP_TIMEOUT, HTTP_MAX_BYTES)
        models = _model_ids(payload)
    except OwnerUnverified:
        lane["detail"] = "Lane port ownership unavailable; not probed"
        return lane
    except Exception:  # noqa: BLE001
        lane["status"], lane["detail"] = "no_identity", "Served model identity unavailable"
        return lane
    lane["servedModel"] = _string(models[0], 120) if models else None
    if len(models) == 1 and isinstance(payload["data"][0], dict):
        meta = payload["data"][0].get("meta")
        size = meta.get("size") if isinstance(meta, dict) else None
        if isinstance(size, int) and not isinstance(size, bool) and 1 <= size <= 2**52:
            lane["modelBytes"] = size
    if not models or any(not isinstance(model, str) or not model.strip() for model in models):
        lane["status"], lane["detail"] = "no_identity", "Lane returned no valid model identity"
        return lane
    if len(models) != 1 or models[0] != spec["alias"]:
        lane["status"] = "identity_mismatch"
        lane["detail"] = f"Serves {lane['servedModel'] or 'an unnamed model'}, declared {spec['alias']}"
        return lane
    try:
        # /slots is answered through the task queue between decode batches, so a busy CPU lane
        # needs far longer than /health; lanes are polled on their own threads for this reason.
        payload = fetch(endpoint + "/slots", slots_timeout, HTTP_MAX_BYTES)
    except OwnerUnverified:
        lane["detail"] = "Lane port ownership unavailable; not probed"
        return lane
    except Exception:  # noqa: BLE001
        lane["status"], lane["detail"] = "slots_unknown", "Slot endpoint unavailable (start llama-server with --slots)"
        return lane
    return _apply_lane_slots(lane, payload)


LANE_UP = {"idle", "busy", "slots_unknown"}
# No current evidence about the lane at all: never reported as down.
LANE_NO_EVIDENCE = {"unknown", "stale", "undeclared", "unreachable", "no_identity", "health_unknown"}


def lane_health(lane: dict[str, Any]) -> dict[str, str]:
    """Serving, affirmative non-serving evidence, or unknown, with the observation's reason."""
    status = lane.get("status")
    state = (
        "up" if status in LANE_UP else "down" if status in ("loading", "identity_mismatch", "not_agiw") else "unknown"
    )
    return {
        "state": state,
        "reason": lane.get("detail")
        or (
            "Lane serving the declared model"
            if state == "up"
            else "Lane state unknown"
            if state == "unknown"
            else "Lane not serving the declared model"
        ),
    }


def mark_foreign_lanes(lanes: list[dict[str, Any]]) -> list[str]:
    """A lane whose port is held by an NVIDIA PAIR process is not an AGIW lane, whatever its /v1/models says.
    Rewrites those lanes in place (status not_agiw, no activity) and returns their ids."""
    foreign = []
    for lane in lanes:
        process = lane.get("process")
        if isinstance(process, dict) and process.get("owner") == "pair":
            name = process.get("name") if isinstance(process.get("name"), str) else "a PAIR process"
            lane.update(
                status="not_agiw",
                phase=None,
                slots=[],
                slotsBusy=None,
                slotsTotal=None,
                modelBytes=None,
                liveTokensPerSecond=None,
                detail=f"Port :{lane.get('port')} is held by NVIDIA PAIR ({name}), not an AGIW lane; not counted",
            )
            foreign.append(lane["id"])
    return foreign


def lanes_health(lanes: list[dict[str, Any]]) -> str:
    """ok / degraded / down / unknown for the PC's lanes. Only serving lanes can make the PC up;
    failed reads are unknown, while down needs affirmative evidence that every lane is not serving."""
    statuses = [lane.get("status") for lane in lanes if isinstance(lane, dict)]
    if not statuses or len(statuses) != len(lanes):
        return "unknown"
    serving = [status for status in statuses if status in LANE_UP]
    if len(serving) == len(statuses):
        return "ok"
    if any(status not in LANE_UP and status not in ("loading", "identity_mismatch", "not_agiw") for status in statuses):
        return "unknown"
    if serving:
        return "degraded"
    if all(status in ("loading", "identity_mismatch", "not_agiw") for status in statuses):
        return "down"
    return "unknown"


def lane_model_row(lane: dict[str, Any], spec: dict[str, Any], now: float) -> dict[str, Any]:
    """The dashboard's model row for one lane (host windows, source llama-slots)."""
    status = lane["status"]
    if status in ("idle", "busy"):
        state, loaded, source = lane["phase"], True, "llama-slots"
    elif status == "slots_unknown":
        state, loaded, source = "loaded", True, "llama-models"
    elif status == "loading":
        state, loaded, source = "unknown", None, "llama-health"
    elif status == "identity_mismatch":
        state, loaded, source = "unknown", None, "llama-models"
    elif status == "not_agiw":
        # The lane port belongs to another program (NVIDIA PAIR): whatever it serves is not this lane's model.
        state, loaded, source = "unknown", None, "lane-processes"
    else:
        # No answer is no evidence about residency: a hung or restarting server may still hold the model.
        state, loaded, source = "unknown", None, "llama-health"
    total = lane["slotsTotal"]
    context = None
    if lane["slots"]:
        contexts = [slot["nCtx"] for slot in lane["slots"] if isinstance(slot.get("nCtx"), (int, float))]
        context = int(sum(contexts)) if contexts else None
    return {
        "id": spec["alias"],
        "name": spec["alias"].split("/")[-1],
        "host": "windows",
        "state": state,
        "loaded": loaded,
        "queued": None,
        "parallel": total if total else spec.get("parallel"),
        "context": context or spec.get("context"),
        "sizeBytes": None,
        "source": source,
        "ageSeconds": 0.0,
        "role": f"{spec['id']} lane",
        "metadata": {
            "lane": spec["id"],
            "port": spec["port"],
            "device": spec.get("device"),
            "laneStatus": status,
            "servedModel": lane["servedModel"],
            "slotsBusy": lane["slotsBusy"],
            "slotsTotal": total,
            "detail": lane["detail"],
        },
        "modelKey": None,
        "loadedInstanceIds": None,
        "instanceId": None,
        "observedAt": now,
    }


# ------------------------------------------------------------- live decode rate
def live_decode_rate(
    previous: dict[tuple[int, int], tuple[float, float]], lane: dict[str, Any], now: float
) -> tuple[float | None, dict]:
    """Tokens per second generated across a lane's busy slots, from the change in each slot's decoded count
    between two polls of the same request. If any busy slot cannot be measured this poll (no prior sample,
    a new request, a long gap, an odd count), the lane rate is None rather than a partial sum."""
    current: dict[tuple[int, int], tuple[float, float]] = {}
    total, counted, partial = 0.0, 0, False
    for slot in lane.get("slots") or []:
        if not slot.get("isProcessing"):
            continue
        decoded, slot_id, task = slot.get("decodedTokens"), slot.get("id"), slot.get("taskId")
        # Keyed by (slot, task): without llama-server's task id, two requests in one slot are
        # indistinguishable, so no rate is shown rather than a difference across requests.
        if (
            type(decoded) not in (int, float)
            or not math.isfinite(decoded)
            or decoded < 0
            or type(slot_id) is not int
            or type(task) is not int
        ):
            partial = True
            continue
        key = (slot_id, task)
        current[key] = (float(decoded), now)
        before = previous.get(key)
        gap = now - before[1] if before is not None else None
        if before is None or decoded < before[0] or not (0.2 <= gap <= 10.0):
            # A busy slot this poll cannot measure: summing only the others would under-report the lane.
            partial = True
            continue
        # A busy slot with no new tokens (still reading its prompt) adds 0, not nothing.
        total += (decoded - before[0]) / gap
        counted += 1
    return (round(total, 1) if counted and not partial and math.isfinite(total) else None), current
