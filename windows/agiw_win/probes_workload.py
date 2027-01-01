"""Shared workspace, route queue and Codemode workload evidence."""

from __future__ import annotations

import json
import os
import time
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

from .probes_common import FILE_FUTURE_SKEW, _number, _source, _string, public_id, read_json
from .probes_lanes import LANE_UP
from .probes_publish import is_link_or_junction

QUEUE_MAX_ENTRIES = 1000
STALE_CLAIM_SECONDS = 900.0
STALE_PENDING_SECONDS = 86400.0


# ------------------------------------------------------------------ route queue
def _queue_state_entries(directory: Path, state: str, now: float):
    complete = True
    oldest_pending = None
    stale_claims = stale_pending = 0
    total = 0
    capped = False
    if not directory.is_dir() and state in ("pending", "claimed"):
        raise FileNotFoundError("required queue folder missing")
    if directory.is_dir():
        with os.scandir(directory) as entries:
            for examined, entry in enumerate(entries):
                if examined >= QUEUE_MAX_ENTRIES:
                    complete = False
                    capped = True
                    break
                if not entry.name.endswith(".json"):
                    continue
                if not entry.is_file(follow_symlinks=False):
                    complete = False
                    continue
                if total >= QUEUE_MAX_ENTRIES:
                    capped = True
                    complete = False
                    break
                total += 1
                age = now - entry.stat(follow_symlinks=False).st_mtime
                if age < -FILE_FUTURE_SKEW or not isinstance(read_json(Path(entry.path)), dict):
                    raise ValueError("queue entry future-dated or malformed")
                age = max(age, 0.0)
                if state == "pending":
                    oldest_pending = age if oldest_pending is None else max(oldest_pending, age)
                    if age > STALE_PENDING_SECONDS:
                        stale_pending += 1
                elif state == "claimed" and age > STALE_CLAIM_SECONDS:
                    stale_claims += 1
    return total, capped, complete, oldest_pending, stale_claims, stale_pending


def _route_queue_projection(counts, truncated, oldest_pending, stale_claims, stale_pending, complete):
    pending = counts.get("pending", 0)
    claimed_live = counts.get("claimed", 0) - stale_claims
    # A job nobody has picked up for a day is a leftover, not work waiting for a lane.
    pending_live = pending - stale_pending
    # A claim file says a worker took a job, not that it is still executing (it may have crashed), so
    # recent claims read "claimed" (execution unknown) and never "running".
    status = "unknown" if not complete else "claimed" if claimed_live > 0 else "queued" if pending_live else "idle"
    pipeline = {
        "status": status,
        "stage": None,
        "runId": None,
        "pipelines": [],
        # Counts alone cannot certify the empty per-route projection.
        "pipelinesComplete": complete and not any(counts.values()),
        "queue": {
            "complete": complete,
            "pending": pending,
            "stalePending": stale_pending,
            "claimed": counts.get("claimed", 0),
            "staleClaimed": stale_claims,
            "completed": counts.get("completed", 0),
            "oldestPendingSeconds": round(oldest_pending, 1) if oldest_pending is not None else None,
            "staleAfterSeconds": STALE_CLAIM_SECONDS,
        },
    }
    detail = f"{pending} pending · {counts.get('claimed', 0)} claimed · {counts.get('completed', 0)} completed"
    if any(truncated.values()):
        pipeline["status"] = None
        queue = pipeline["queue"]
        queue["truncated"] = truncated
        for state, capped in truncated.items():
            if capped:
                queue[state] = None
        if truncated["pending"]:
            queue["stalePending"] = queue["oldestPendingSeconds"] = None
        if truncated["claimed"]:
            queue["staleClaimed"] = None
        detail = (
            " · ".join(
                f"{counts[state]}{'+' if truncated[state] else ''} {state}"
                for state in ("pending", "claimed", "completed")
            )
            + "; queue scan incomplete"
        )
        return pipeline, _source("route-queue", "Route queue", "unavailable", detail)
    if not complete:
        # A skipped matching entry may contain work. Preserve the explicit scan
        # failure and withhold exact queue totals, including apparent zeroes.
        for key in ("pending", "claimed", "completed", "stalePending", "staleClaimed", "oldestPendingSeconds"):
            pipeline["queue"][key] = None
        detail = "Queue entry could not be inspected; counts unknown"
    if stale_claims:
        detail += f" · {stale_claims} claim{'s' if stale_claims != 1 else ''} older than 15 min (likely abandoned)"
    if stale_pending:
        detail += (
            f" · {stale_pending} pending untouched for over a day (stale, not queued; oldest "
            f"{oldest_pending / 86400:.0f} d)"
        )
    if claimed_live > 0:
        detail += f" · {claimed_live} recent claim{'s' if claimed_live != 1 else ''}; execution unknown"
    return pipeline, _source("route-queue", "Route queue", "live" if complete else "incomplete", detail)


def route_queue(root: Path, now: float | None = None) -> tuple[dict[str, Any], dict[str, Any]]:
    """Counts of the jev/nisi online-code route queue, with claims that have outlived any run."""
    now = time.time() if now is None else now
    counts: dict[str, int] = {}
    truncated: dict[str, bool] = {}
    oldest_pending = None
    stale_claims = 0
    stale_pending = 0
    complete = True
    try:
        if is_link_or_junction(root) or not root.is_dir():
            raise OSError("queue root is not a real directory")
        for state in ("pending", "claimed", "completed"):
            directory = root / state
            if is_link_or_junction(directory):
                raise OSError("queue state folder is linked")
            total, capped, state_complete, oldest, claims, pending = _queue_state_entries(directory, state, now)
            truncated[state] = capped
            complete = complete and state_complete
            if oldest is not None:
                oldest_pending = oldest if oldest_pending is None else max(oldest_pending, oldest)
            stale_claims += claims
            stale_pending += pending
            counts[state] = total
    except (OSError, ValueError):
        return (
            {"status": None, "runId": None, "pipelines": [], "pipelinesComplete": False, "queue": None},
            _source(
                "route-queue", "Route queue", "unavailable", "Route queue unreadable, hidden, malformed or future-dated"
            ),
        )
    return _route_queue_projection(counts, truncated, oldest_pending, stale_claims, stale_pending, complete)


# ------------------------------------------------------------------- share
def share_health(share_root: Path) -> tuple[dict[str, Any], dict[str, Any]]:
    lab = share_root / "llm-lab"
    try:
        present = any(share_root.iterdir())
    except FileNotFoundError:
        present = False
    except OSError:
        detail = "Share unreadable; presence unknown"
        return (
            {"state": "unknown", "root": str(share_root), "detail": detail},
            _source("sharedchami", "SharedChami", "unavailable", detail),
        )
    config_ok = False
    if present:
        try:
            config_ok = isinstance(read_json(lab / "config.json", 1_000_000), dict)
        except (OSError, ValueError, json.JSONDecodeError):
            config_ok = False
    state = "ready" if present and config_ok else "degraded" if present else "missing"
    detail = {
        "ready": f"{share_root} present; llm-lab/config.json readable",
        "degraded": f"{share_root} present but llm-lab/config.json is unreadable",
        "missing": f"{share_root} is missing or empty; this PC serves the share",
    }[state]
    return (
        {"state": state, "root": str(share_root), "detail": detail},
        _source("sharedchami", "SharedChami", "live" if state == "ready" else "error", detail),
    )


# ---------------------------------------------------------------- components
def nisi_component(lanes: list[dict[str, Any]], bin_root: Path) -> dict[str, Any]:
    """Nisi readiness on this PC: the gate adapter installed and both lanes answering as declared."""
    gate = bin_root / "nisi-gate-v0.2" / "nisi_gate.mjs"
    package = bin_root / "nisi-v0.2" / "node_modules" / "nisi" / "package.json"
    version = None
    try:
        version = _string(read_json(package).get("version"), 40)
    except (OSError, ValueError, AttributeError, json.JSONDecodeError):
        version = None
    up = [lane for lane in lanes if lane["status"] in LANE_UP]
    mismatched = [lane["id"] for lane in lanes if lane["status"] == "identity_mismatch"]
    if not gate.is_file():
        return {
            "id": "nisi",
            "label": "Nisi gate",
            "state": "unknown",
            "detail": "Nisi v0.2 gate adapter not found in the bin folder",
            "version": version,
        }
    if mismatched:
        return {
            "id": "nisi",
            "label": "Nisi gate",
            "state": "needs-action",
            "version": version,
            "detail": f"Lane identity mismatch on {', '.join(mismatched)}; the gate would review with the wrong model",
        }
    if len(up) == len(lanes) and len(lanes) >= 2:
        names = {lane["id"]: public_id(lane["expectedModel"]) for lane in up}
        return {
            "id": "nisi",
            "label": "Nisi gate",
            "state": "ready",
            "version": version,
            "authorModel": names.get("deep"),
            "reviewerModel": names.get("fast"),
            "detail": "Gate installed; author and reviewer lanes answering as declared",
        }
    unknown = [
        lane["id"] for lane in lanes if lane["status"] not in LANE_UP | {"loading", "identity_mismatch", "not_agiw"}
    ]
    if unknown or not lanes:
        return {
            "id": "nisi",
            "label": "Nisi gate",
            "state": "unknown",
            "version": version,
            "detail": "Gate installed; lane readiness unknown" + (" on " + ", ".join(unknown) if unknown else ""),
        }
    if up:
        return {
            "id": "nisi",
            "label": "Nisi gate",
            "state": "partial",
            "version": version,
            "detail": f"Only the {up[0]['id']} lane answers; the gate needs both",
        }
    return {
        "id": "nisi",
        "label": "Nisi gate",
        "state": "partial",
        "version": version,
        "detail": "Gate installed; no lane answers",
    }


# ------------------------------------------------------------ codemode history
CODEMODE_RUNS_MAX = 20
CODEMODE_MANIFEST_MAX = 128_000


def _codemode_run_paths(runs_root: Path):
    complete = True
    unreadable = without_manifest = 0
    if is_link_or_junction(runs_root) or not runs_root.is_dir():
        raise OSError("code-runs root is not a real directory")
    runs = []
    with os.scandir(runs_root) as entries:
        for examined, entry in enumerate(entries):
            if examined >= QUEUE_MAX_ENTRIES:
                complete = False
                unreadable += 1
                break
            if len(entry.name) >= 15 and entry.name[:8].isdigit():
                if not entry.is_dir(follow_symlinks=False) or is_link_or_junction(Path(entry.path)):
                    complete = False
                    unreadable += 1
                    continue
                manifest = Path(entry.path) / "manifest.json"
                try:
                    runs.append((manifest.stat().st_mtime, manifest))
                except FileNotFoundError:
                    without_manifest += 1
                    continue
                except OSError:
                    complete = False
                    unreadable += 1
                    continue
    return runs, complete, unreadable, without_manifest


def codemode_jobs(runs_root: Path, specs: list[dict[str, Any]], now: float) -> tuple[dict[str, Any], dict[str, Any]]:
    """Recent codemode stage calls as dashboard job rows (schemaVersion 1, journal codemode-runs).

    Each stage's rate is completion tokens over the stage's whole request time, prompt included,
    so it is published as approxPerSecond, never as a decode rate (predictedPerSecond stays null).
    """
    ports = {
        spec["port"]: spec["id"]
        for spec in specs
        if isinstance(spec, dict) and not spec.get("undeclared") and type(spec.get("port")) is int
    }
    empty = {
        "schemaVersion": 1,
        "journal": "codemode-runs",
        "complete": False,
        "inFlight": [],
        "recent": [],
        "lastSuccess": None,
        "clientsRecent": {},
        "availability": {"state": "unknown", "reason": "code-runs folder unreadable"},
        "liveAvailable": False,
    }
    unreadable = without_manifest = 0
    complete = True
    try:
        runs, complete, unreadable, without_manifest = _codemode_run_paths(runs_root)
    except OSError:
        return empty, _source("codemode-runs", "codemode runs", "unavailable", "code-runs folder unreadable")
    runs.sort(reverse=True)
    complete = complete and len(runs) <= CODEMODE_RUNS_MAX
    recent: list[dict[str, Any]] = []
    malformed = 0
    truncated = max(0, len(runs) - CODEMODE_RUNS_MAX)
    for mtime, manifest in runs[:CODEMODE_RUNS_MAX]:
        if mtime > now + FILE_FUTURE_SKEW:
            malformed += 1
            continue
        try:
            data = read_json(manifest, CODEMODE_MANIFEST_MAX)
        except (OSError, ValueError, json.JSONDecodeError):
            malformed += 1
            continue
        if not isinstance(data, dict) or not isinstance(data.get("metrics"), list):
            malformed += 1
            continue
        metrics = data["metrics"]
        if any(not isinstance(metric, dict) for metric in metrics):
            malformed += 1
        first_stage = max(0, len(metrics) - 8)
        if first_stage:
            truncated += 1
        run_id = _string(data.get("run_id"), 40) or manifest.parent.name
        certified = data.get("verification") == "CERTIFIED"
        for index, metric in reversed(list(enumerate(metrics[first_stage:], start=first_stage))):
            if not isinstance(metric, dict) or metric.get("kind") != "local":
                continue
            endpoint = _string(metric.get("endpoint"), 80) or ""
            try:
                parts = urlsplit(endpoint)
                lane = ports.get(parts.port) if parts.hostname in ("127.0.0.1", "localhost", "::1") else None
            except ValueError:
                lane = None
            tokens, seconds = _number(metric.get("tok"), 0, 1 << 24), _number(metric.get("sec"), 0, 86400)
            stage = _string(metric.get("stage"), 20)
            model = _string(metric.get("served") or metric.get("model"), 80)
            finish = _string(metric.get("finish"), 40)
            if not stage or not model or tokens is None or seconds is None or not finish:
                complete = False
                continue
            mismatch = metric.get("served_mismatch") is True
            finish = metric.get("finish")
            state = (
                "success"
                if finish == "stop"
                else "error"
                if finish in ("length", "error", "content_filter")
                else "unknown"
            )
            if state == "unknown":
                complete = False
            recent.append(
                {
                    "id": f"{manifest.parent.name}:{run_id}:{stage}:{index}",
                    "lane": lane,
                    "client": "codemode",
                    "stage": stage,
                    "model": _string(metric.get("served") or metric.get("model"), 80),
                    "state": "invalid-result" if mismatch else state,
                    "completionTokens": tokens,
                    "elapsedSeconds": seconds,
                    "approxPerSecond": round(tokens / seconds, 1) if seconds > 0 else None,
                    "predictedPerSecond": None,
                    "promptPerSecond": None,
                    "flags": ["hit-token-limit"] if metric.get("finish") == "length" else [],
                    "runVerification": _string(data.get("verification"), 24),
                    "certified": certified,
                    "ageSeconds": round(max(0.0, now - mtime), 1),
                }
            )
    complete = complete and not malformed and len(recent) <= 40
    recent = recent[:40]
    success = next(
        (row for row in recent if row["state"] == "success" and row["model"] and row["elapsedSeconds"] is not None),
        None,
    )
    available = complete and not (unreadable or malformed or truncated or without_manifest)
    jobs = {
        **empty,
        "recent": recent,
        "complete": available,
        "observationAgeSeconds": 0.0,
        "availability": {
            "state": "available" if available else "unknown",
            "reason": "Completed run manifests read; live jobs not observed"
            if available
            else "Run history incomplete; a manifest was unreadable, malformed or beyond the scan limit",
        },
        "truncated": bool(truncated),
        "lastSuccess": (
            {key: success[key] for key in ("id", "lane", "model", "elapsedSeconds", "ageSeconds", "client")}
            if success
            else None
        ),
    }
    newest = f"; newest run {recent[0]['ageSeconds'] / 86400:.1f} d ago" if recent else ""
    skipped = f"; {malformed} malformed manifest{'s' if malformed != 1 else ''} skipped" if malformed else ""
    if without_manifest:
        skipped += f"; {without_manifest} runs without manifest"
    if truncated:
        skipped += f"; {truncated} manifests exceeded the stage limit"
    return jobs, _source(
        "codemode-runs",
        "codemode runs",
        "live" if available else "unavailable",
        f"{len(runs[:CODEMODE_RUNS_MAX])} recent run manifests read{newest}{skipped}; rates are whole-request, not decode",
    )
