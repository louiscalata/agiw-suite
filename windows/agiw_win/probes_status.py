"""Snapshot evidence and the Windows status document."""

from __future__ import annotations

import sys
from typing import Any

from . import buildinfo
from .probes_common import INVENTORY_IDS, _number, _string, public_id, short_host, source_current
from .probes_gpu import hands_off_public, pair_component, pair_public
from .probes_lanes import LANE_UP, lanes_health

# ------------------------------------------------------------ status publisher
STATUS_FILE_NAME = "windows-status.json"  # the name the Mac's pipeline_status_snapshot.py reads (Codex-owned)
STATUS_MAX_BYTES = 65536
STATUS_LOADED_STATES = ("loaded", "inactive", "unknown")  # any other value voids the whole file for that reader

# machines[] rows keep the PC's own fields (state, reason, label, role, detail, trust ...) and also carry the shared
# row schema that web/machines.mjs, the peer map and the setup page read: host, reasonCode, observedAt,
# freshForSeconds, modelsComplete, busyCount and the token rates. reasonCode comes from the PC's own reason word.
MACHINE_REASON_CODES = {
    "serving": "observed",
    "partly-serving": "reported_degraded",
    "no-lane-serving": "reported_down",
    "lane-state-unknown": "unavailable",
    "reported-serving": "observed",
    "reported-partly-serving": "reported_degraded",
    "reported-down": "reported_down",
    "reported-service-unknown": "unavailable",
    "health-unknown": "unavailable",
    "stale": "stale",
    "no-report": "not_observed",
    "unconfigured": "not_configured",
    "config-unreadable": "unavailable",
    "clock-ahead": "clock_skew",
    "report-refused": "schema_invalid",
    "peers-unreadable": "read_error",
    "report-unreadable": "read_error",
    "scan-truncated": "unavailable",
    "evidence-incomplete": "unavailable",
    "unverified-report": "unavailable",
}


def _snapshot_invalid_lanes(data):
    invalid_lanes, unknown_lanes = set(), set()
    lane_by_id = {lane.get("id"): lane for lane in data.get("lanes") or []}
    for row in data.get("models") or []:
        age = row.get("ageSeconds")
        if type(row.get("loaded")) is not bool or _number(age, 0, data.get("laneFreshSeconds", 11.8)) is None:
            row.update(loaded=None, state="unknown", queued=None)
            lane_id = (row.get("metadata") or {}).get("lane")
            invalid_lanes.add(lane_id)
            # Residency unknown is compatible with affirmative non-serving evidence
            # (loading, a different model, or a pinned PAIR owner). Preserve that reason.
            status = lane_by_id.get(lane_id, {}).get("status")
            if _number(age, 0, data.get("laneFreshSeconds", 11.8)) is None or status not in (
                "loading",
                "identity_mismatch",
                "not_agiw",
            ):
                unknown_lanes.add(lane_id)
    return invalid_lanes, unknown_lanes


def _snapshot_lane_evidence(data, inventory, activity, unknown_lanes):
    if "lanes" in data:
        for lane in data.get("lanes") or []:
            if lane.get("status") == "undeclared":
                continue
            if not inventory or lane.get("id") in unknown_lanes:
                lane.update(
                    status="unknown",
                    phase=None,
                    slots=[],
                    slotsBusy=None,
                    slotsTotal=None,
                    liveTokensPerSecond=None,
                    detail="Lane inventory unavailable or incomplete",
                )
            elif not activity and lane.get("status") in ("idle", "busy"):
                lane.update(
                    status="slots_unknown",
                    phase=None,
                    slots=[],
                    slotsBusy=None,
                    slotsTotal=None,
                    liveTokensPerSecond=None,
                    detail="Slot activity unavailable or incomplete",
                )
        for row in data.get("models") or []:
            if not activity:
                row.update(parallel=None, context=None)
                row.setdefault("metadata", {}).update(
                    slotsBusy=None,
                    slotsTotal=None,
                    liveTokensPerSecond=None,
                    laneStatus="unknown",
                    detail="Slot activity unavailable or incomplete",
                )
            if not inventory:
                row.update(loaded=None, state="unknown", queued=None)
            elif not activity:
                row.update(state="loaded" if row.get("loaded") is True else "unknown", queued=None)
        for lane_id, lane in (data.get("windowsWorker") or {}).get("lanes", {}).items():
            if not inventory or lane_id in unknown_lanes:
                lane.update(up=None, health={"state": "unknown", "reason": "Lane inventory unavailable or incomplete"})
            if not activity:
                lane.update(slotsBusy=None, slotsTotal=None)


def _snapshot_optional_evidence(data, known):
    if not known("lane-processes"):
        data["localCallers"] = None
        for lane in data.get("lanes") or []:
            lane["callers"] = None
        for row in data.get("models") or []:
            row.setdefault("metadata", {})["callers"] = None
    if not known("route-queue"):
        data["pipeline"] = {
            "status": None,
            "pipelines": [],
            "queue": None,
            "reason": "Route queue unavailable or incomplete",
        }
    if not known("codemode-runs") and isinstance(data.get("windowsJobs"), dict):
        data["windowsJobs"].update(
            availability={"state": "unknown", "reason": "Job history unavailable or incomplete"}, liveAvailable=False
        )
    hands = data.get("handsOff")
    # A fresh positive signal is independent of attribution: a busy GPU or
    # full-screen notification can each establish hands-off on its own. Clear
    # requires the complete GPU and notification census, but never lane owners.
    if not known("hands-off") or (
        not known("pc-gpu") and not (isinstance(hands, dict) and hands.get("active") is True)
    ):
        data["handsOff"] = {
            "state": "unknown",
            "active": None,
            "cause": None,
            "detail": "GPU load or process attribution unavailable or incomplete",
        }
    elif (
        not known("lane-processes")
        and isinstance(hands, dict)
        and hands.get("cause") in ("agiw-lanes", "other-processes", "mixed")
    ):
        hands.update(cause="unknown", agiwOnly=None)
        hands["detail"] = "Hands off: load detected; process attribution unknown"
        for gpu in hands.get("gpus") or []:
            gpu.update(cause="unknown", agiwPercent=None, otherPercent=None)
    if not known("pc-gpu"):
        data["pcGpus"] = []
        if isinstance(data.get("windowsWorker"), dict):
            data["windowsWorker"]["gpus"] = []
    if not known("nvidia-pair") and isinstance(data.get("components"), list):
        data["components"] = [
            pair_component(None) if component.get("id") == "pair" else component for component in data["components"]
        ]
    if not known("mem-guard"):
        data["memory"] = {
            "level": "unknown",
            "consumersKnown": False,
            "reasons": ["Memory source unavailable or incomplete"],
        }


def _snapshot_machine_evidence(data, known, inventory, unknown_lanes, activity):
    mac = data.get("macPeer")
    if isinstance(mac, dict) and mac.get("via") == "sharedchami" and "peers" in data:
        # probes_machines imports MACHINE_REASON_CODES from this module.
        from .probes_machines import chosen_mac_report

        # mac-status.json is host "mac", not the hosts.json name. Publish the report the collector chose.
        want = short_host(mac.get("configuredName") or mac.get("name"))
        matching = chosen_mac_report(data.get("peers") or [], want)
        loaded_known = matching is not None and (
            matching.get("modelsComplete") is True or matching.get("loadedListComplete") is True
        )
        if not matching or not loaded_known or matching.get("fresh") is not True:
            mac.update(loadedCount=None, models=[], detail="Mac model inventory unavailable or incomplete")
    if not known("agiw-peers"):
        if isinstance(data.get("macPeer"), dict):
            data["macPeer"].update(
                state="unknown",
                via=None,
                models=[],
                loadedCount=None,
                ageSeconds=None,
                reason="report-unreadable",
                detail="Mac presence source unavailable or incomplete",
            )
        for peer in data.get("peers") or []:
            peer.update(modelsComplete=False, fresh=False)
    for machine in data.get("machines") or []:
        local = machine.get("role") == "this-machine"
        if (
            local
            and (not inventory or unknown_lanes)
            or (not local and not known("agiw-peers") and machine.get("state") != "unknown")
        ):
            # A peer row that already reads unknown (for example a stale report) claims nothing the missing evidence
            # could contradict; it keeps its own reason instead of becoming "evidence incomplete".
            machine.update(
                state="unknown",
                health="unknown",
                loadedCount=None,
                reason="evidence-incomplete",
                detail="Machine evidence unavailable or incomplete",
                reasonCode=MACHINE_REASON_CODES["evidence-incomplete"],
                modelsComplete=False,
                busyCount=None,
                promptTokensPerSecond=None,
                generationTokensPerSecond=None,
            )
            if not local:
                machine["handsOff"] = None
        if local:
            if not activity:
                machine.update(busyCount=None, promptTokensPerSecond=None, generationTokensPerSecond=None)
            machine["handsOff"] = (data.get("handsOff") or {}).get("active")


def enforce_snapshot_evidence(snapshot: dict[str, Any]) -> dict[str, Any]:
    """Fail closed at publication, including cached payloads whose reader lost coverage.

    Legacy direct projections without a source envelope retain their old contract;
    the collector always provides the envelope. Work on a copy, not a probe cache.
    """
    import copy

    data = copy.deepcopy(snapshot)
    if "sources" not in data:
        return data
    sources = {s["id"]: s for s in data.get("sources") or [] if isinstance(s, dict) and "id" in s}

    def known(sid):
        return source_current(sources.get(sid))

    inventory = known("lane-inventory") and known("lane-config")
    invalid_lanes, unknown_lanes = _snapshot_invalid_lanes(data)
    activity = inventory and known("llama-slots") and not invalid_lanes
    _snapshot_lane_evidence(data, inventory, activity, unknown_lanes)
    _snapshot_optional_evidence(data, known)
    _snapshot_machine_evidence(data, known, inventory, unknown_lanes, activity)
    # Publish invalid source states as unknown as well, so consumers cannot reuse a live flag.
    for source in data.get("sources") or []:
        if source.get("state") == "live" and not source_current(source):
            source["state"] = "unavailable"
    return data


def _pc_status_components(raw_components):
    components = []
    for component in raw_components if isinstance(raw_components, (list, tuple)) else []:
        if not isinstance(component, dict):
            continue
        row = {"name": component.get("label"), "status": component.get("state")}
        if component.get("id") in ("nisi", "jev"):
            row["id"] = component["id"]
            for key in ("label", "state", "detail"):
                value = _string(component.get(key), 128)
                if value is not None:
                    row[key] = value
            # The peer projector converts numbers to float when checking finiteness.
            age = _number(component.get("lastJudgedAgeSeconds"), low=0, high=sys.float_info.max)
            if age is not None:
                row["lastJudgedAgeSeconds"] = age
        components.append(row)
    return components


def _slot_time(lane, sampled):
    if lane.get("status") not in ("idle", "busy"):
        return {}
    if "slotObservedUnix" in lane:
        return {"slotObservedUnix": _number(lane["slotObservedUnix"], low=0)}
    age = _number(lane.get("ageSeconds"), low=0)
    if age is not None and _number(sampled, low=age) is not None:
        return {"slotObservedUnix": sampled - age}
    return {}


def pc_status(snapshot: dict[str, Any]) -> dict[str, Any]:
    """llm-lab/status/windows-status.json for the Mac's status reader (schema 1, host windows), built from one
    snapshot. ``id`` is the inventory name the reader expects; the lane alias and served name ride along as
    ``aliases``/``servedModel``. Model ids, lane states, versions and counts only; no paths, prompts or keys."""
    snapshot = enforce_snapshot_evidence(snapshot)
    lanes = snapshot.get("lanes") or []
    mismatch = [lane["id"] for lane in lanes if lane.get("status") == "identity_mismatch"]
    foreign = [lane["id"] for lane in lanes if lane.get("status") == "not_agiw"]
    # Failed reads are unknown; only affirmative non-serving evidence can say down (lanes_health).
    health = lanes_health(lanes)
    models = [
        {
            "id": public_id(INVENTORY_IDS.get(lane.get("expectedModel"), lane.get("expectedModel"))) or "unknown",
            "aliases": [public_id(lane.get("expectedModel"))],
            "host": "windows",
            "lane": lane.get("id"),
            "port": lane.get("port"),
            # Only an answering lane is evidence of residency; no answer (or a stale one) is unknown, never inactive.
            "loadedState": "loaded" if lane.get("status") in LANE_UP else "unknown",
            "activity": lane.get("phase") if lane.get("status") in ("idle", "busy") else "unknown",
            "servedModel": public_id(lane.get("servedModel")),
            "slotsBusy": lane.get("slotsBusy"),
            "slotsTotal": lane.get("slotsTotal"),
            "liveTokensPerSecond": lane.get("liveTokensPerSecond"),
            **_slot_time(lane, snapshot.get("sampledAt")),
        }
        for lane in lanes
        if lane.get("status") != "undeclared"
    ]
    gpus = [
        {
            key: gpu.get(key)
            for key in ("index", "name", "utilizationPercent", "memoryUsedMiB", "memoryTotalMiB", "temperatureC")
        }
        for gpu in snapshot.get("pcGpus") or []
    ]
    memory = snapshot.get("memory") or {}
    queue = (snapshot.get("pipeline") or {}).get("queue") or {}
    raw_components = snapshot.get("components")
    components = _pc_status_components(raw_components)
    limitations = []
    undeclared = [lane["id"] for lane in lanes if lane.get("status") == "undeclared"]
    if undeclared:
        unreadable = [
            lane["id"]
            for lane in lanes
            if lane.get("status") == "undeclared" and lane.get("configReason") == "unreadable"
        ]
        ambiguous = [
            lane["id"]
            for lane in lanes
            if lane.get("status") == "undeclared" and lane.get("configReason") == "ambiguous"
        ]
        missing = [lane_id for lane_id in undeclared if lane_id not in unreadable and lane_id not in ambiguous]
        if unreadable:
            limitations.append("lane config unreadable; lane unknown: " + ", ".join(unreadable))
        if ambiguous:
            limitations.append(
                "lane port or alias declared more than once; lane ambiguous, not probed: " + ", ".join(ambiguous)
            )
        if missing:
            limitations.append("lanes not configured: " + ", ".join(missing))
    if mismatch:
        limitations.append("lane identity mismatch: " + ", ".join(mismatch))
    if foreign:
        limitations.append("lane port held by NVIDIA PAIR, not counted: " + ", ".join(foreign))
    mac_peer = snapshot.get("macPeer")
    mac_peer = mac_peer if isinstance(mac_peer, dict) else {}
    if mac_peer.get("state") != "linked":
        # The Mac is known only from its own fresh presence on the share. This PC does not probe it over the LAN.
        limitations.append(
            "no Mac configured in hosts.json; Mac reports not attributed"
            if mac_peer.get("reason") == "unconfigured"
            else "Mac identity unknown; hosts.json unreadable or invalid"
            if mac_peer.get("reason") == "config-unreadable"
            else "mac presence on SharedChami not fresh; Mac state unknown"
        )
    if mac_peer.get("lanObservationAvailable") is True:
        failure = mac_peer.get("lanFailure")
        limitations.append(
            f"mac LM Studio LAN check failed ({failure}); cause unknown"
            if failure
            else "mac LM Studio LAN reachability unknown"
        )
    pair = pair_public(
        next((c for c in raw_components if isinstance(c, dict) and c.get("id") == "pair"), None)
        if isinstance(raw_components, (list, tuple))
        else None
    )
    status = {
        "schemaVersion": 1,
        "observedAt": snapshot.get("observedAt"),
        "host": "windows",
        "producer": buildinfo.producer(snapshot.get("build"), snapshot.get("observerVersion")),
        "health": health,
        "tasks": [],
        "models": models,
        "modelsComplete": len(models) == len(lanes)
        and len({model["id"] for model in models}) == len({lane.get("expectedModel") for lane in lanes}),
        "gpus": gpus,
        "adapters": [a.get("name") for a in snapshot.get("pcAdapters") or []],
        "memory": {"level": memory.get("level"), "availablePercent": memory.get("availablePercent")},
        "routeQueue": {key: queue.get(key) for key in ("pending", "claimed", "staleClaimed", "completed")}
        if queue
        else None,
        "components": components,
        "limitations": limitations,
        "handsOff": hands_off_public(snapshot.get("handsOff")),
    }
    if pair is not None:
        status["pair"] = pair
    return status


def validate_status(value: dict[str, Any]) -> None:
    """The reader's own rules, checked before writing so a bad file never replaces a good one."""
    models = value.get("models")
    if (
        value.get("schemaVersion") != 1
        or value.get("host") != "windows"
        or not isinstance(models, list)
        or len(models) > 32
    ):
        raise ValueError("status header invalid")
    for model in models:
        if (
            not isinstance(model.get("id"), str)
            or not model["id"]
            or model.get("host") != "windows"
            or model.get("loadedState") not in STATUS_LOADED_STATES
        ):
            raise ValueError("status model row invalid")
