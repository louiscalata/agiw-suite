"""Projections of router run, lane and pending-marker evidence."""

from __future__ import annotations

import re
from typing import Any

from telemetry_records import _age, _finite

_SHA256 = re.compile(r"[0-9a-f]{64}\Z")
_STEPS = (
    ("intake", "Intake"),
    ("preflight", "Preflight"),
    ("backend_draft", "Author"),
    ("backend_answer", "Author"),
    ("backend_review", "Review"),
    ("validation", "Validation"),
    ("checks", "Checks"),
    ("mac_return", "Return"),
    ("final_validation", "Final validation"),
)


_ROUTER_PROJECTED = 8  # rows in activeRuns / queuedRuns / pipelines


_ROUTER_LANES = {
    "mac-pair": ("mac-pair", 1),
    "pc-route": ("pc-route", 1),
    "pc-lane-deep": ("pc-deep", 1),
    "pc-lane-fast": ("pc-fast", 2),
}
_ROUTER_MARKER_SUFFIXES = (".draft", ".review", ".mac-return", ".answer")
_ROUTER_STAGE_HOST = {
    "intake_intent": "mac",
    "intake_response": "mac",
    "mac_return_intent": "mac",
    "mac_return_response": "mac",
    "final_validation_intent": "mac",
}


def _record_host(record: dict[str, Any] | None) -> str | None:
    checkpoint = record.get("checkpoint") if isinstance(record, dict) else None
    evidence = checkpoint.get("evidence") if isinstance(checkpoint, dict) else None
    if not isinstance(evidence, dict):
        return None
    if checkpoint.get("stage") in _ROUTER_STAGE_HOST:
        return _ROUTER_STAGE_HOST[checkpoint["stage"]]
    for key in ("selectedHost", "host", "requestedHost"):
        if evidence.get(key) in ("mac", "windows", "auto"):
            return evidence[key]
    return None


def _note_projection(note: dict[str, Any] | None) -> dict[str, Any] | None:
    if note is None:
        return None
    return {key: note[key] for key in ("phase", "resource", "step", "sinceUnix", "untilUnix", "admission")}


def _apply_note(row: dict[str, Any], note: dict[str, Any] | None) -> None:
    row["note"] = _note_projection(note)
    if note is not None:
        row["client"] = note["client"] if note["client"] in ("codex", "claude", "opencode") else None
        row["operation"] = note["operation"]
        if note["host"] in ("mac", "windows", "auto"):
            row["host"] = note["host"]
        if row["inputSha256"] is None:
            row["inputSha256"] = note["inputSha256"]


def _router_lanes(rows: list[dict[str, Any]]) -> dict[str, dict[str, Any]]:
    """Router holders and waiters per Mac-wide lane, from live runs' notes (spec 2.5).
    PC occupancy by pc-llm stays in the worker-heartbeat view."""
    lanes = {lane: {"capacity": capacity, "holders": [], "waiting": []} for lane, capacity in _ROUTER_LANES.values()}
    for row in rows:
        note = row["note"]
        if not row["live"] or note is None or note["resource"] is None:
            continue
        lane = _ROUTER_LANES[note["resource"]][0]
        if note["phase"] == "running":
            lanes[lane]["holders"].append(row["runId"])
        elif note["phase"] == "waiting":
            lanes[lane]["waiting"].append(row["runId"])
        if note["resource"].startswith("pc-lane-") and row["runId"] not in lanes["pc-route"]["holders"]:
            lanes["pc-route"]["holders"].append(row["runId"])  # lane tokens are taken under the PC route
    for lane in lanes.values():
        lane["holders"] = lane["holders"][:_ROUTER_PROJECTED]
        lane["waiting"] = lane["waiting"][:_ROUTER_PROJECTED]
    return lanes


def _router_queued(row: dict[str, Any]) -> bool:
    return row["live"] and row["state"] in ("waiting", "admitting")


def _pipeline_rows(observation: dict[str, Any], now: float) -> list[dict[str, Any]]:
    """One bounded row per listed run (spec 6.12 ``pipelines``), newest first."""
    rows = []
    for row in observation["rows"][:_ROUTER_PROJECTED]:
        note = row["note"] or {}
        recorded = row["recordedUnix"] if row["recordedUnix"] is not None else row["startedUnix"]
        until = note.get("untilUnix")
        rows.append(
            {
                "runId": row["runId"],
                "status": row["state"],
                "stage": row["stage"],
                "host": row["host"],
                "client": row["client"],
                "live": row["live"],
                "layout": row["layout"],
                "recoveryRequired": row["recoveryRequired"],
                "ageSeconds": _age(recorded, now),
                "resource": note.get("resource"),
                "secondsLeft": round(max(0.0, until - now), 1) if until is not None else None,
            }
        )
    return rows


def _marker_attribution(marker: dict[str, Any], live_ids: set[str], now: float) -> str | None:
    """The live run a 5-key Nisi marker belongs to, by exact runId only (spec R2.9 rule 5):
    strip exactly one suffix among .draft/.review/.mac-return/.answer (``<src>.jev.review``
    gives ``<src>.jev``) and compare for equality; never by prefix.  Only a whole, well-formed
    marker (the form pipeline_integrations writes: operation draft/review/answer, a sha256
    digest, a finite start not in the future) is attributed; anything else stays recovery."""
    started = marker.get("started_unix")
    if (
        marker.get("kind") != _PENDING_KIND
        or set(marker) != _PENDING_ROUTER_KEYS
        or not isinstance(marker.get("runId"), str)
        or not _PENDING_RUN_ID.fullmatch(marker["runId"])
        or marker.get("operation") not in _PENDING_OPERATIONS
        or not isinstance(marker.get("input_sha256"), str)
        or not _SHA256.fullmatch(marker["input_sha256"])
        or not _finite(started)
        or started > now + 5
    ):
        return None
    child = marker["runId"]
    for suffix in _ROUTER_MARKER_SUFFIXES:
        if child.endswith(suffix) and child[: -len(suffix)] in live_ids:
            return child[: -len(suffix)]
    return None


def _pipeline_initial() -> tuple[dict[str, Any], dict[str, Any]]:
    pipeline: dict[str, Any] = {
        "runId": None,
        "status": "unknown",
        "stage": None,
        "recoveryRequired": False,
        "pendingMarkerObserved": False,
        "ageSeconds": None,
        "pendingMarkerAgeSeconds": None,
        "pendingMarkerOwner": None,
        "pendingMarkerAttributedTo": None,
        "pendingMarkerForeign": False,
        "pendingMarkerUnreadable": False,
        "queuePhase": None,
        "queueResource": None,
        "steps": [{"id": key, "label": label, "state": "pending"} for key, label in _STEPS],
        "usage": {"inputTokens": None, "outputTokens": None, "totalTokens": None},
        "authorModel": None,
        "reviewerModel": None,
        "pipelines": [],
    }
    source = {
        "id": "pipeline-router",
        "label": "Pipeline",
        "state": "unavailable",
        "ageSeconds": None,
        "detail": "Router state unavailable",
    }
    return pipeline, source


def _pipeline_marker(
    pipeline: dict[str, Any],
    source: dict[str, Any],
    primary: dict[str, Any] | None,
    marker: dict[str, Any],
    live_ids: set[str],
    now: float,
) -> None:
    pipeline["pendingMarkerObserved"] = True
    pipeline.update(_pending_marker_facts(marker, now))
    attributed = _marker_attribution(marker, live_ids, now)
    if attributed is not None:
        # R2.9 rule 5: the in-flight call of a verified-live run, not a recovery.
        pipeline["pendingMarkerAttributedTo"] = attributed
        source["detail"] = f"Nisi call in flight for live route {attributed}"
    else:
        pipeline["recoveryRequired"] = True
        # Only the launcher's exact 3-key marker can be the live legacy route's own call.
        # Any other object still needs recovery, including a 3-key or 5-key marker plus a field.
        pipeline["pendingMarkerForeign"] = not (
            _anonymous_legacy_marker(marker, now) and primary is not None and primary["layout"] == "legacy"
        )
        if pipeline["status"] not in ("unknown", "stale", "installing", "queued"):
            pipeline["status"] = "recovery-required"
        source["detail"] = "Nisi pending marker exists; recovery state is unresolved"


_PENDING_KIND = "codemode.nisi.pending.v1"
_PENDING_KEYS = frozenset({"kind", "started_unix", "input_sha256"})
_PENDING_ROUTER_KEYS = _PENDING_KEYS | {"runId", "operation"}


def _anonymous_legacy_marker(marker: dict[str, Any], now: float) -> bool:
    """The single-run router's own call: the launcher's 3 keys, a sha256 digest, and a plausible start."""
    started = marker.get("started_unix")
    digest = marker.get("input_sha256")
    return (
        set(marker) == _PENDING_KEYS
        and marker.get("kind") == _PENDING_KIND
        and isinstance(digest, str)
        and _SHA256.fullmatch(digest) is not None
        and _finite(started)
        and started <= now + 5
    )


_PENDING_RUN_ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.:-]{0,127}\Z")
_PENDING_OPERATIONS = ("draft", "review", "answer")  # pipeline_integrations.IDENTITY_MODES


def _pending_marker_facts(marker: dict[str, Any], now: float) -> dict[str, Any]:
    """The Nisi pending marker's age and owner, for the monitor's Fix Nisi Inference summary.

    Only the launcher's exact 3-key form (owner "anonymous (legacy)") or the router's
    5-key form (owner = its runId) is described; any other shape, a future start time
    or a malformed runId leaves both unknown. The input digest is never copied.
    """
    unknown = {"pendingMarkerAgeSeconds": None, "pendingMarkerOwner": None}
    keys = set(marker)
    started = marker.get("started_unix")
    if (
        marker.get("kind") != _PENDING_KIND
        or keys not in (_PENDING_KEYS, _PENDING_ROUTER_KEYS)
        or not _finite(started)
        or started > now + 5
    ):
        return unknown
    if keys == _PENDING_ROUTER_KEYS:
        run_id = marker.get("runId")
        if not isinstance(run_id, str) or not _PENDING_RUN_ID.fullmatch(run_id):
            return unknown
        owner = run_id
    else:
        owner = "anonymous (legacy)"
    return {"pendingMarkerAgeSeconds": int(max(0.0, now - started)), "pendingMarkerOwner": owner}


def _mark_live_route(pipeline: dict[str, Any], source: dict[str, Any], mode: dict[str, Any]) -> None:
    """A verified live owner turns an in-flight record into a running route.

    Every in-flight model call leaves a Nisi pending marker for crash safety.
    Only when Online Code Mode verified the live work process that owns this
    exact run is that marker expected; otherwise it still means recovery.
    """
    if (
        mode.get("state") == "processing"
        and pipeline.get("runId")
        and mode.get("routeId") == pipeline["runId"]
        and pipeline.get("status") in ("recovery-required", "unresolved")
    ):
        # A marker that belongs to no live run (pendingMarkerForeign) is not this route's call:
        # the route runs, and that marker still needs recovery.
        foreign = pipeline.get("pendingMarkerForeign") is True
        pipeline.update(status="running", recoveryRequired=foreign, liveOwnerVerified=True)
        for step in pipeline["steps"]:
            if step["state"] == "blocked" and not foreign:
                step["state"] = "active"
        attributed = pipeline.get("pendingMarkerAttributedTo")
        detail = (
            "Live route; its run lock (legacy: owner lock and work process) was verified"
            + (f"; Nisi call in flight for live route {attributed}" if attributed else "")
            + ("; a Nisi pending marker belongs to no live route" if foreign else "")
        )
        if pipeline.get("pendingMarkerUnreadable"):
            # The route is live, but a marker that could not be read stays an error.
            source.update(state="error", detail=detail + "; Nisi marker invalid or unreadable")
        else:
            source.update(state="live", observationAgeSeconds=0.0, detail=detail)
