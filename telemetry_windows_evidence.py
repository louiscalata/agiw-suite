"""Validation and projections of Windows heartbeat and job evidence."""

from __future__ import annotations

import re
from typing import Any

from telemetry_records import _age, _finite_number, _integer, _json_object, _metadata_label

_WINDOWS_JOBS_EVENTS = frozenset(
    {"enqueued", "result", "unresolved", "publish-uncertain", "invalid-result", "cancel-requested"}
)
# Result statuses that settle a job. 'cancelled' (worker 1.2) means the worker stopped, or never
# started, the job on a cancel request; the dispatcher relays nothing else from such a result.
_WINDOWS_JOB_RESULTS = ("success", "error", "cancelled")
_WINDOWS_JOB_ID = re.compile(r"mac-[A-Za-z0-9-]{12,80}\Z")
_WINDOWS_JOB_EVIDENCE = (
    "client",
    "lane",
    "predictedPerSecond",
    "completionTokens",
    "promptPerSecond",
    "promptTokens",
    "draftN",
    "draftNAccepted",
    "draftAcceptanceRate",
    "fallbackReason",
    "flags",
)
# Result flags the dispatcher journals (reply_flags); anything else is dropped.
_WINDOWS_JOB_FLAGS = ("hit-token-limit",)


# Worker 1.2 heartbeat detail that chami-dispatch relays (validate_state): the worker's version and its
# NVIDIA GPUs. Checked again here with the dispatcher's own bounds (GPU_LIMITS / MAX_GPUS); any fault
# drops the whole GPU list, and a worker without a GPU sample sends null.
_WINDOWS_WORKER_VERSION = re.compile(r"[0-9A-Za-z._+-]{1,16}\Z")
_WINDOWS_GPU_MAX = 4
_WINDOWS_GPU_NAME = re.compile(r"[\x20-\x7e]{1,64}\Z")
_WINDOWS_GPU_LIMITS = (
    ("utilizationPercent", 0, 100),
    ("memoryUsedMiB", 0, 1048576),
    ("memoryTotalMiB", 1, 1048576),
    ("temperatureC", 0, 150),
    ("powerW", 0, 2000),
)
# Fallback for journals written before the dispatcher recorded the lane at enqueue.
_WINDOWS_MODEL_LANES = {
    "gpt-oss-20b": "fast",
    "openai/gpt-oss-20b": "fast",
    "Qwen3.8-27B Q4_K_M": "deep",
    "qwen3.8-27b": "deep",
}
# The dispatcher's worker lanes under the monitor's names, and the calling
# agent's label as the dispatcher validates it (never trusted, checked again).
_WINDOWS_LANE_NAMES = {"amd": "fast", "bionic": "deep"}
_WINDOWS_CLIENT = re.compile(r"[a-z0-9][a-z0-9._-]{0,39}\Z", re.I)


def _windows_lanes(value: Any) -> dict[str, Any] | None:
    """Revalidate the dispatcher's optional per-lane detail; any fault drops it all."""
    if not isinstance(value, dict) or set(value) != set(_WINDOWS_LANE_NAMES):
        return None
    lanes: dict[str, Any] = {}
    for worker_lane, name in _WINDOWS_LANE_NAMES.items():
        row = value[worker_lane]
        if not isinstance(row, dict):
            return None
        slots, model = row.get("slots"), _metadata_label(row.get("alias"))
        if (
            type(row.get("up")) is not bool
            or model is None
            or row.get("kind") not in ("qwen", "gpt-oss")
            or not (
                slots is None
                or (
                    isinstance(slots, dict)
                    and type(slots.get("busy")) is int
                    and type(slots.get("total")) is int
                    and 0 <= slots["busy"] <= slots["total"] <= 64
                )
            )
        ):
            return None
        lanes[name] = {
            "up": row["up"],
            "model": model,
            "kind": row["kind"],
            "slotsBusy": None if slots is None else slots["busy"],
            "slotsTotal": None if slots is None else slots["total"],
        }
    return lanes


def _windows_lane_detail(record: dict[str, Any]) -> dict[str, Any] | None:
    """One heartbeat's lane detail: the revalidated lanes, None when the dispatcher sent none, or an
    empty dict when it reported lanesError or sent detail this observer rejects (a valid detail always
    names both lanes, so {} is unambiguous). _windows_worker publishes {} as lanesError."""
    if record.get("lanesError") is not None:
        return {}
    if record.get("lanes") is None:
        return None
    lanes = _windows_lanes(record["lanes"])
    return lanes if lanes is not None else {}


def _windows_gpus(value: Any) -> list[dict[str, Any]] | None:
    """Revalidate the relayed GPU rows: 1-4 rows, unique indexes, only the known keys, every number
    finite and in bounds, used memory at most total. Any fault drops them all (None)."""
    if not isinstance(value, list) or not 1 <= len(value) <= _WINDOWS_GPU_MAX:
        return None
    rows: list[dict[str, Any]] = []
    seen: set[int] = set()
    for row in value:
        if not isinstance(row, dict):
            return None
        index, name = row.get("index"), row.get("name")
        if (
            type(index) is not int
            or not 0 <= index <= 63
            or index in seen
            or not isinstance(name, str)
            or not _WINDOWS_GPU_NAME.fullmatch(name)
            or name.strip() != name
        ):
            return None
        seen.add(index)
        clean: dict[str, Any] = {"index": index, "name": name}
        for key, low, high in _WINDOWS_GPU_LIMITS:
            if _finite_number(row.get(key), low, high) is None:
                return None
            clean[key] = row[key]
        if clean["memoryUsedMiB"] > clean["memoryTotalMiB"]:
            return None
        rows.append(clean)
    return sorted(rows, key=lambda row: row["index"])


def _windows_hardware(record: dict[str, Any]) -> dict[str, Any]:
    """One heartbeat's worker version and GPU rows, each None when absent or rejected."""
    version = record.get("worker_version")
    return {
        "workerVersion": version if isinstance(version, str) and _WINDOWS_WORKER_VERSION.fullmatch(version) else None,
        "gpus": _windows_gpus(record.get("gpus")),
    }


def _windows_job_evidence(job: dict[str, Any]) -> dict[str, Any]:
    """The validated evidence fields of one job row; the flags list is copied, never shared."""
    return {key: list(job[key]) if key == "flags" else job[key] for key in _WINDOWS_JOB_EVIDENCE}


def _fold_windows_journal(lines: list[bytes], now: float) -> tuple[dict[str, dict[str, Any]], float | None, bool]:
    from speculative_telemetry import receipt_speculative_fields

    jobs: dict[str, dict[str, Any]] = {}
    latest: float | None = None
    named_lanes: set[str] = set()  # jobs whose lane a record named; other lanes are inferred
    read_complete = len(lines) <= 2000
    for line in lines[-2000:]:
        if not line.strip():
            continue
        try:
            record = _json_object(line, 4096)
        except (ValueError, UnicodeError):
            read_complete = False
            continue
        job_id, event = record.get("id"), record.get("event")
        unix = _finite_number(record.get("unix"), 0.0, now)
        if (
            record.get("v") != 1
            or event not in _WINDOWS_JOBS_EVENTS
            or unix is None
            or not isinstance(job_id, str)
            or not _WINDOWS_JOB_ID.fullmatch(job_id)
        ):
            read_complete = False
            continue
        latest = unix if latest is None else max(latest, unix)
        job = jobs.setdefault(
            job_id,
            {
                "id": job_id,
                "state": None,
                "model": None,
                "enqueuedUnix": None,
                "settledUnix": None,
                "timeout": None,
                "elapsedSeconds": None,
                "pid": None,
                "client": None,
                "lane": None,
                "predictedPerSecond": None,
                "completionTokens": None,
                "promptPerSecond": None,
                "promptTokens": None,
                "draftN": None,
                "draftNAccepted": None,
                "draftAcceptanceRate": None,
                "fallbackReason": None,
                "flags": [],
                "cancelRequested": False,
            },
        )
        if (
            event == "result"
            and job["state"] in _WINDOWS_JOB_RESULTS
            and job["settledUnix"] is not None
            and unix < job["settledUnix"]
        ):
            # An older result line (journal lines are not guaranteed to be in time order) never undoes a
            # newer one: not its state, speed, model, client or lane. An invalid one also marks the read.
            if record.get("status") not in _WINDOWS_JOB_RESULTS:
                read_complete = False
            continue
        if event == "result" and record.get("status") not in _WINDOWS_JOB_RESULTS:
            read_complete = False  # an invalid result never changes the model, client or lane
            continue
        model = _metadata_label(record.get("model"))
        if model:
            job["model"] = model
        client = record.get("client")
        if isinstance(client, str) and _WINDOWS_CLIENT.fullmatch(client):
            job["client"] = client.lower()
        lane = record.get("lane")
        if isinstance(lane, str) and lane in _WINDOWS_LANE_NAMES:
            job["lane"] = _WINDOWS_LANE_NAMES[lane]
            named_lanes.add(job_id)
        elif job_id not in named_lanes and model in _WINDOWS_MODEL_LANES and (job["lane"] is None or event == "result"):
            job["lane"] = _WINDOWS_MODEL_LANES[model]
        if event == "enqueued":
            timeout, pid = record.get("timeout"), record.get("pid")
            job["enqueuedUnix"] = unix
            job["timeout"] = timeout if type(timeout) is int and 1 <= timeout <= 600 else 600
            job["pid"] = pid if type(pid) is int and 1 < pid < 2**31 else None
            if job["state"] is None:
                job["state"] = "in-flight"
        elif event == "result":
            status = record.get("status")
            if status == "cancelled":
                # Settled: the worker stopped or skipped the job. There is no answer, so no speed,
                # size, speculative evidence or flag is kept, even if an earlier record carried some.
                job.update(
                    state="cancelled",
                    settledUnix=unix,
                    elapsedSeconds=_finite_number(record.get("elapsedSeconds"), 0.0, 86400.0),
                    predictedPerSecond=None,
                    completionTokens=None,
                    promptPerSecond=None,
                    promptTokens=None,
                    draftN=None,
                    draftNAccepted=None,
                    draftAcceptanceRate=None,
                    fallbackReason=None,
                    flags=[],
                )
                continue
            # A validated result is terminal and wins over any earlier timeout. Prompt (read) speed
            # and size sit beside generation speed; flags keep only the known ones, in a fixed order.
            flags = record.get("flags")
            elapsed = _finite_number(record.get("elapsedSeconds"), 0.0, 86400.0)
            completion = _integer(record.get("completionTokens"), 0, 2**31 - 1)
            prompt_tokens = _integer(record.get("promptTokens"), 0, 2**31 - 1)
            # A speed is evidence only for a successful answer: an error line, a zero-second line or a
            # reported count of 0 tokens cannot vouch for one. (Speed comes from llama-server timings and the
            # count from usage, so a missing count alone does not void a speed.)
            timed = status == "success" and bool(elapsed)  # None (missing/invalid) or 0 s: no speed
            speculative = receipt_speculative_fields(record=record)
            job.update(
                state=status,
                settledUnix=unix,
                elapsedSeconds=elapsed,
                predictedPerSecond=(
                    _finite_number(record.get("predictedPerSecond"), 0.0, 1e6) if timed and completion != 0 else None
                ),
                completionTokens=completion,
                promptPerSecond=(
                    _finite_number(record.get("promptPerSecond"), 0.0, 1e6) if timed and prompt_tokens != 0 else None
                ),
                promptTokens=prompt_tokens,
                draftN=speculative["draftN"] if status == "success" else None,
                draftNAccepted=speculative["draftNAccepted"] if status == "success" else None,
                draftAcceptanceRate=speculative["draftAcceptanceRate"] if status == "success" else None,
                fallbackReason=speculative["fallbackReason"],
                flags=[flag for flag in _WINDOWS_JOB_FLAGS if isinstance(flags, list) and flag in flags[:16]],
            )
        elif event == "cancel-requested":
            # Informational: the dispatcher asked the worker to stop this job. It stays open (and
            # counts as unsettled) until the worker's 'cancelled' result, or any other result, arrives.
            job["cancelRequested"] = True
        elif job["state"] not in _WINDOWS_JOB_RESULTS:
            job.update(
                state="uncertain"
                if event == "publish-uncertain"
                else "invalid"
                if event == "invalid-result"
                else "unresolved",
                settledUnix=unix,
            )
    return jobs, latest, read_complete


def _windows_jobs_report(
    summary: dict[str, Any],
    source: dict[str, Any],
    read_complete: bool,
    latest: float | None,
    now: float,
    classified: tuple[list[dict[str, Any]], list[dict[str, Any]], dict[str, Any] | None, int],
) -> tuple[dict[str, Any], dict[str, Any]]:
    in_flight, recent, last_success, unsettled = classified
    in_flight.sort(key=lambda row: row["ageSeconds"])
    recent.sort(key=lambda row: row["ageSeconds"])
    clients: dict[str, int] = {}
    for row in recent[:10]:
        clients[row["client"] or "unknown"] = clients.get(row["client"] or "unknown", 0) + 1
    # This read observes the journal now. Event time controls job timeout and
    # result recency, not whether a fully read, quiet journal is complete.
    complete = read_complete and (latest is None or latest <= now)
    # An incomplete read (A4 truncation or A1 cut tail, invalid records, over 2000
    # lines) invalidates the journal, the exact unsettled count and live availability.
    summary.update(
        journal="recorded" if read_complete else "invalid",
        observationAgeSeconds=0.0,
        inFlight=in_flight[:8],
        recent=recent[:10],
        complete=complete,
        lastSuccess=last_success,
        unsettled=unsettled if read_complete else None,
        clientsRecent=clients,
        availability={"state": "available" if read_complete else "unknown"},
        liveAvailable=read_complete,
        projectionComplete=len(in_flight) <= 8 and len(recent) <= 10,
        truncated=len(in_flight) > 8 or len(recent) > 10,
        inFlightTruncated=len(in_flight) > 8,
        recentTruncated=len(recent) > 10,
    )
    age = _age(latest, now) if latest is not None else None
    if in_flight:
        detail = f"{len(in_flight)} Windows job{'s' if len(in_flight) != 1 else ''} in flight"
        state = "live"
    elif unsettled:
        detail = "Unsettled Windows work recorded; current execution unknown"
        state = "recorded"
    elif last_success is not None:
        detail = "Last journaled Windows result validated; no job in flight"
        state = "recorded"
    else:
        detail = "Windows jobs journaled; no validated result yet"
        state = "recorded"
    if not read_complete:
        # A missing terminal record can make a retained enqueue look open.
        # That is not even a lower bound on work running now.
        detail = "Journal read incomplete or contains invalid records"
        state = "error"
    source.update(
        state=state,
        ageSeconds=age,
        observationAgeSeconds=0.0,
        observedAgeSeconds=0.0,
        complete=read_complete,
        detail=detail,
    )
    return summary, source
