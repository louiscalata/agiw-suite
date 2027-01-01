"""Metadata-only collectors for hosted, agent, and utility lanes."""

from __future__ import annotations

import datetime as dt
import json
import os
import re
import shutil
import threading

try:
    import tomllib
except ImportError:  # Python 3.9/3.10 compatibility
    tomllib = None
from pathlib import Path
from typing import Any

_COLLECT_CANCEL = threading.local()


def install_collect_cancel(event):
    _COLLECT_CANCEL.event = event


def clear_collect_cancel():
    _COLLECT_CANCEL.event = None


def collect_cancelled():
    event = getattr(_COLLECT_CANCEL, "event", None)
    return event is not None and event.is_set()


_TAIL = 256 * 1024
_SECRET = re.compile(
    r"(?i)(sk-[A-Za-z0-9_-]{8,}|Bearer\s+\S+|[A-Z0-9._%+-]+@[A-Z0-9.-]+\.[A-Z]{2,}|(?<![\w.])(?:\d{1,3}\.){3}\d{1,3}(?![\w.]))"
)


def _home(config: dict) -> Path:
    return Path(config.get("home") or Path.home())


def _path(config: dict, key: str, default: str) -> Path:
    value = config
    for part in key.split("."):
        value = value.get(part) if isinstance(value, dict) else None
    value = Path(value if isinstance(value, str) else default).expanduser()
    return value if value.is_absolute() else _home(config) / value


def _safe(value: Any, limit: int = 160) -> str | None:
    if not isinstance(value, str):
        return None
    value = _SECRET.sub("[redacted]", value)
    value = re.sub(r"[\r\n\t]+", " ", value).strip()
    return value[:limit] or None


def _iso(value: Any) -> dt.datetime | None:
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        try:
            return dt.datetime.fromtimestamp(value, dt.timezone.utc)
        except (ValueError, OverflowError, OSError):
            return None
    if isinstance(value, str):
        try:
            parsed = dt.datetime.fromisoformat(value.replace("Z", "+00:00"))
            return (
                parsed.replace(tzinfo=dt.timezone.utc) if parsed.tzinfo is None else parsed.astimezone(dt.timezone.utc)
            )
        except ValueError:
            return None
    return None


def _stamp(value: dt.datetime | None) -> str | None:
    return value.isoformat().replace("+00:00", "Z") if value else None


def _lane(
    lane_id: str,
    kind: str,
    tier: int,
    label: str,
    state: str = "unknown",
    reason: str | None = None,
    observed: str | None = None,
    metrics: dict | None = None,
    rate: dict | None = None,
    usage: dict | None = None,
    recent: list | None = None,
    machine: str = "hosted",
) -> dict:
    return {
        "id": lane_id,
        "kind": kind,
        "tier": tier,
        "label": label,
        "machine": machine,
        "model": None,
        "state": state,
        "reason": _safe(reason),
        "observed_at": observed,
        "age_s": None,
        "metrics": metrics
        or {
            "tok_s": None,
            "prompt_tok_s": None,
            "slots_busy": None,
            "slots_total": None,
            "queue": None,
            "requests": None,
            "errors": None,
            "p95_latency_s": None,
            "latency_ms": None,
        },
        "rate_limit": rate or {"limited": None, "retry_after_s": None, "resets_at": None, "source": None},
        "usage": usage,
        "recent": recent or [],
    }


def _files(path: Path, pattern: str = "*") -> list[Path]:
    try:
        found = []
        for item in path.glob(pattern):
            if collect_cancelled():
                return []
            found.append(item)
        return sorted(found, key=lambda p: p.stat().st_mtime, reverse=True)
    except OSError:
        return []


def _read_tail(path: Path, *, align: bool = False) -> bytes:
    with path.open("rb") as f:
        f.seek(0, os.SEEK_END)
        size = f.tell()
        offset = max(0, size - _TAIL)
        f.seek(offset - 1 if align and offset else offset)
        previous = f.read(1) if align and offset else b""
        data = f.read(_TAIL)
        if previous and previous not in (b"\r", b"\n"):
            # The bounded read began mid-record. Keep only complete lines.
            first_line = re.match(rb"[^\r\n]*(?:\r\n?|\n|$)", data)
            return data[first_line.end() :]
        if previous == b"\r" and data.startswith(b"\n"):
            return data[1:]
        return data


def _tail_covers(path: Path, times: list[dt.datetime], cutoff: dt.datetime) -> bool:
    """True when the tail holds the whole period since cutoff.

    These ledgers are append-only, so older records come first. A tail that mixes them proves nothing.
    """
    try:
        stat = path.stat()
    except OSError:
        return False
    if stat.st_size == 0:
        return True
    # A restored file can carry an old date and still hold today's records.
    if stat.st_mtime < cutoff.timestamp() and all(at < cutoff for at in times):
        return True
    older = [at < cutoff for at in times]
    # No readable time in a file that changed today: it could hold anything.
    return bool(older) and (stat.st_size <= _TAIL or (older[0] and older == sorted(older, reverse=True)))


def _parsed(lines, *, check_tail=None):
    """Yield JSON objects and optionally mark unreadable records."""
    for index, line in enumerate(lines):
        try:
            obj = json.loads(line)
        except (UnicodeError, ValueError):
            obj = None
        if isinstance(obj, dict):
            yield obj
        elif check_tail is not None and line.strip():
            # A bounded read can start mid-record.
            if index or check_tail.stat().st_size <= _TAIL:
                yield None


def _tail_lines(path: Path) -> list[bytes]:
    try:
        return _read_tail(path).splitlines()
    except OSError:
        return []


def _records(path: Path, *, report_invalid=False):
    """Yield parsed JSON objects; callers inspect only known metadata keys."""
    yield from _parsed(_tail_lines(path), check_tail=path if report_invalid else None)


def _record_time(obj: dict) -> dt.datetime | None:
    return _iso(obj.get("timestamp") or obj.get("created_at"))


def _event_type(obj: dict) -> str:
    return str(obj.get("type") or obj.get("event") or obj.get("kind") or "").lower()


def _codex(config: dict, now: dt.datetime, errors: list) -> dict:
    root = _path(config, "codex_dir", ".codex")
    show_project_names = config.get("codex_show_project_names") is True
    files = _files(root / "sessions", "**/*.jsonl")
    if not files:
        files += [path for path in _files(root / "logs", "**/*") if path.is_file()]
    runs_started = 0
    counts_complete = bool(files)
    session_seen = False
    latest_rl = None
    routes = []
    recent = []
    cutoff = now - dt.timedelta(hours=24)
    # Newest first, so only a file past the cap that changed today can hold missed runs.
    if len(files) > 500:
        try:
            counts_complete = files[500].stat().st_mtime < cutoff.timestamp()
        except OSError:
            counts_complete = False
    for path in files[:500]:
        if collect_cancelled():
            counts_complete = False
            break
        try:
            records = list(_records(path, report_invalid=True))
            start = None
            session_start = None
            task_starts = 0
            last = None
            outcome = "unknown"
            outcome_at = None
            cwd = None
            times = []
            for obj in records:
                if obj is None:
                    counts_complete = False
                    continue
                timestamp = _iso(obj.get("timestamp") or obj.get("time") or obj.get("created_at"))
                typ = _event_type(obj)
                if timestamp:
                    times.append(timestamp)
                    last = timestamp
                    if start is None:
                        start = timestamp
                payload = obj.get("payload") if isinstance(obj.get("payload"), dict) else {}
                task_start = typ == "event_msg" and str(payload.get("type") or "").lower() == "task_started"
                if (typ == "session_meta" or task_start) and timestamp is None:
                    counts_complete = False
                if typ == "session_meta" and timestamp and session_start is None:
                    session_start = timestamp
                if task_start and timestamp:
                    task_starts += int(timestamp >= cutoff)
                if show_project_names:
                    cwd = cwd or obj.get("cwd") or payload.get("cwd") or obj.get("working_directory")
                rl = obj.get("rate_limits") or payload.get("rate_limits")
                info = payload.get("info") if isinstance(payload.get("info"), dict) else {}
                if isinstance(rl, dict):
                    rl = info.get("rate_limits", rl)
                elif isinstance(info.get("rate_limits"), dict):
                    rl = info["rate_limits"]
                if isinstance(rl, dict):
                    if timestamp and (latest_rl is None or latest_rl[0] is None or timestamp > latest_rl[0]):
                        latest_rl = (timestamp, rl)
                limited = _rate_limited(obj) or _rate_limited(payload)
                if "error" in typ or limited:
                    if timestamp and (outcome_at is None or timestamp >= outcome_at):
                        outcome = "429" if limited else "error"
                        outcome_at = timestamp
                elif (
                    "fail" in str(payload.get("type") or "").lower()
                    or "error" in str(payload.get("type") or "").lower()
                ):
                    if timestamp and (outcome_at is None or timestamp >= outcome_at):
                        outcome = "error"
                        outcome_at = timestamp
                elif "completed" in typ or typ.endswith("success"):
                    if timestamp and (outcome_at is None or timestamp >= outcome_at):
                        outcome = "ok"
                        outcome_at = timestamp
            counts_complete = counts_complete and _tail_covers(path, times, cutoff)
            session_seen = session_seen or any(at >= cutoff for at in times)
            if start:
                runs_started += (
                    task_starts if task_starts else int(session_start is not None and session_start >= cutoff)
                )
                project = _safe(Path(cwd).name) if isinstance(cwd, str) and cwd else None
                task = project or "Codex run"
                recent.append(
                    {
                        "at": _stamp(start),
                        "task": task,
                        "outcome": outcome,
                        "duration_s": round(max(0, (last - start).total_seconds()), 1) if last else None,
                    }
                )
                route_at = outcome_at or last
                if route_at and route_at >= cutoff:
                    routes.append(
                        {
                            "at": _stamp(route_at),
                            "task": task,
                            "lane": "codex-cli",
                            "tier": 2,
                            "outcome": outcome,
                            "escalated_from": None,
                        }
                    )
        except Exception as exc:  # noqa: BLE001 - per-file collector boundary
            counts_complete = False
            errors.append(
                {
                    "lane": "codex-cli",
                    "error": _safe(f"{type(exc).__name__}: {str(exc).replace(str(Path.home()), '~')}")
                    or type(exc).__name__,
                }
            )
    recent = sorted(recent, key=lambda row: row["at"] or "", reverse=True)[:10]
    resets_at, retry, limited, used = None, None, None, None
    usage = {"runs_started_24h": runs_started if counts_complete else None}
    if latest_rl:
        at, rl = latest_rl
        primary = rl.get("primary") if isinstance(rl.get("primary"), dict) else rl
        secondary = rl.get("secondary") if isinstance(rl.get("secondary"), dict) else None
        resets, blocking = [], []
        reset_unknown = False
        for name, item in (("primary", primary), ("secondary", secondary)):
            if item is None:
                continue
            percent = item.get("used_percent")
            if isinstance(percent, (int, float)):
                usage[name + "_used_percent"] = percent
                used = percent if used is None else max(used, percent)
            reset_dt = _iso(item.get("resets_at"))
            delay = None
            if reset_dt is None and isinstance(item.get("resets_in_seconds"), (int, float)):
                try:
                    delay = max(0, int(item["resets_in_seconds"]))
                    reset_dt = at + dt.timedelta(seconds=delay)
                except (OverflowError, ValueError):
                    pass
            exhausted = isinstance(percent, (int, float)) and percent >= 100
            if reset_dt is not None:
                resets.append((reset_dt, delay))
                if exhausted and reset_dt > now:
                    blocking.append((reset_dt, delay))
            elif exhausted:
                reset_unknown = True
        if resets and not reset_unknown:
            select = max if blocking else min
            reset_dt, delay = select(blocking or resets, key=lambda item: item[0])
            resets_at = _stamp(reset_dt)
            # Keep the reported delay for relative-only snapshots.
            retry = (
                max(0, (reset_dt - now) // dt.timedelta(seconds=1))
                if any(delay is None for _, delay in resets)
                else delay
            )
        limited = bool(blocking or reset_unknown) if used is not None else None
    if limited:
        state, reason = "rate_limited", "Rate limit observed"
    elif session_seen:
        state, reason = "up", "Session activity observed"
    elif counts_complete:
        state, reason = "idle", "No recent session activity"
    else:
        state, reason = "unknown", "incomplete session ledger" if files else "no session ledger found"
    if used is not None:
        usage["used_percent"] = used
    return _lane(
        "codex-cli",
        "frontier",
        2,
        "Codex CLI",
        state,
        reason,
        _stamp(latest_rl[0]) if latest_rl else None,
        rate={
            "limited": limited,
            "retry_after_s": retry,
            "resets_at": resets_at,
            "used_percent": used,
            "source": "Codex session metadata" if latest_rl else None,
        },
        usage=usage,
        recent=recent,
    ), routes


def _calls_24h(
    path: Path, rows: list[dict], now: dt.datetime, *, complete: bool, require_status: bool = False
) -> int | None:
    """Count the last day's rows, or None when the tail does not hold the whole day."""
    cutoff = now - dt.timedelta(hours=24)
    times = [at for row in rows if (at := _iso(row.get("at")))]
    if not complete or not _tail_covers(path, times, cutoff):
        return None
    return sum(
        1
        for row in rows
        if (at := _iso(row.get("at")))
        and at >= cutoff
        and (not require_status or row.get("outcome") or _ledger_status(row))
    )


def _ledger_rows(path: Path, errors: list | None = None):
    """Return rows with valid timestamps and whether every full record was readable."""
    rows = []
    complete = True
    try:
        for line in _read_tail(path, align=True).splitlines():
            try:
                row = json.loads(line)
                if isinstance(row, dict) and _iso(row.get("at")):
                    rows.append(row)
                    continue
            except (UnicodeError, ValueError, OverflowError):
                pass
            complete = False
            if errors is not None:
                errors.append({"lane": "ledger", "error": "ValueError: invalid ledger row"})
    except OSError:
        return [], False
    return rows, complete


_STATUS_FIELDS = ("status", "http_status", "status_code")


def _ledger_status(row):
    return next((row[key] for key in _STATUS_FIELDS if row.get(key)), None)


def _rate_limited(row: dict):
    return any(row.get(key) == 429 for key in _STATUS_FIELDS) or row.get("outcome") == "429"


def _ledger_outcome(row, default="observed"):
    if _rate_limited(row):
        return "429"
    return _safe(row.get("outcome") or str(_ledger_status(row) or default))


def _rate_fields(row: dict, now: dt.datetime):
    limited = _rate_limited(row)
    seconds = row.get("retry_after_s") or row.get("retry_after")
    try:
        seconds = max(0, int(float(seconds))) if seconds is not None else None
        if seconds is not None and seconds > 31_536_000:
            seconds = None
    except (TypeError, ValueError, OverflowError):
        seconds = None
    when = _iso(row.get("at") or row.get("timestamp"))
    return limited, seconds, _stamp(when + dt.timedelta(seconds=seconds)) if when and seconds is not None else None


def _lane_ledger(config: dict, lane_id: str) -> Path:
    default = f".local/state/agiw/lanes/{lane_id}.jsonl"
    return _path(config, f"ledgers.{lane_id}", default)


def _shared_ledger_state(rows: list[dict], now: dt.datetime):
    rows = [row for row in rows if isinstance(row, dict) and _iso(row.get("at"))]
    if not rows:
        return None, None, None, None
    ordered = sorted(rows, key=lambda row: _iso(row.get("at")) or dt.datetime.min.replace(tzinfo=dt.timezone.utc))
    latest = ordered[-1]
    limited_row = next((row for row in reversed(ordered) if _rate_limited(row)), None)
    if limited_row:
        _, retry, reset = _rate_fields(limited_row, now)
        if reset and _iso(reset) > now:
            return "rate_limited", latest, retry, reset
        success = next(
            (
                row
                for row in reversed(ordered)
                if row.get("outcome") == "ok"
                and not _rate_limited(row)
                and _iso(row.get("at"))
                and _iso(row.get("at")) >= (_iso(reset) if reset else (_iso(limited_row.get("at")) or now))
            ),
            None,
        )
        if not success:
            return "rate_limited", latest, retry, reset
        latest = success
    return ("up" if latest.get("outcome") == "ok" else "idle"), latest, None, None


def _recent_ledger_key(row: dict) -> tuple[bool, dt.datetime | None]:
    at = _iso(row.get("at"))
    return at is not None, at


def collect_frontier_lanes(now: dt.datetime, config: dict) -> tuple[list, list, list]:
    errors, routes = [], []
    lanes = []
    try:
        lane, codex_routes = _codex(config, now, errors)
        lanes.append(lane)
        routes.extend(codex_routes)
    except Exception as exc:  # noqa: BLE001 - lane collector boundary
        errors.append(
            {
                "lane": "codex-cli",
                "error": _safe(f"{type(exc).__name__}: {str(exc).replace(str(Path.home()), '~')}")
                or type(exc).__name__,
            }
        )
        lanes.append(_lane("codex-cli", "frontier", 2, "Codex CLI"))
    pool_path = _lane_ledger(config, "codex-free-pool")
    rows, complete = _ledger_rows(pool_path, errors) if pool_path.exists() else ([], False)
    if rows:
        state, latest, retry, resets = _shared_ledger_state(rows, now)
        for row in rows:
            at = _iso(row.get("at") or row.get("timestamp"))
            routes.append(
                {
                    "at": _stamp(at),
                    "task": _safe(row.get("task")) or "Free pool route",
                    "lane": "codex-free-pool",
                    "tier": 2,
                    "outcome": _ledger_outcome(row),
                    "escalated_from": None,
                }
            )
        lanes.append(
            _lane(
                "codex-free-pool",
                "frontier",
                2,
                "Codex Free Pool",
                state,
                "429 observed" if state == "rate_limited" else "ledger metadata observed",
                _stamp(_iso(latest.get("at"))),
                rate={
                    "limited": state == "rate_limited",
                    "retry_after_s": retry,
                    "resets_at": resets,
                    "source": "free-pool ledger",
                },
                usage={"calls_24h": _calls_24h(pool_path, rows, now, complete=complete, require_status=True)},
                recent=[],
            )
        )
    elif pool_path.exists():
        lanes.append(_lane("codex-free-pool", "frontier", 2, "Codex Free Pool", reason="no valid ledger rows"))
    elif not config.get("free_pool_caller"):
        lanes.append(
            _lane("codex-free-pool", "frontier", 2, "Codex Free Pool", "unavailable", "no caller on this machine")
        )
    else:
        lanes.append(_lane("codex-free-pool", "frontier", 2, "Codex Free Pool", reason="no ledger found"))
    for lane_id, label, tier in (("gemini-neon", "Gemini Neon", 2), ("mythos", "Mythos", 3), ("astra", "Astra", 3)):
        ledger = _lane_ledger(config, lane_id)
        rows, complete = _ledger_rows(ledger, errors) if ledger.exists() else ([], False)
        if rows:
            state, latest, retry, reset = _shared_ledger_state(rows, now)
            newest = _iso(latest.get("at"))
            for row in rows:
                at = _iso(row.get("at") or row.get("timestamp"))
                routes.append(
                    {
                        "at": _stamp(at),
                        "task": _safe(row.get("task")) or label,
                        "lane": lane_id,
                        "tier": tier,
                        "outcome": _ledger_outcome(row),
                        "escalated_from": None,
                    }
                )
            reason = (
                "no wrapper or ledger on this machine; reached via Claude Code/Codex model selection"
                if lane_id in ("mythos", "astra") and not rows
                else "ledger metadata observed"
            )
            lanes.append(
                _lane(
                    lane_id,
                    "frontier",
                    tier,
                    label,
                    state,
                    reason,
                    _stamp(newest),
                    rate={
                        "limited": state == "rate_limited",
                        "retry_after_s": retry,
                        "resets_at": reset,
                        "source": "configured ledger",
                    },
                    usage={"calls_24h": _calls_24h(ledger, rows, now, complete=complete)},
                    recent=[
                        {
                            "at": _stamp(_iso(r.get("at"))),
                            "task": _safe(r.get("task")) or "run",
                            "outcome": _ledger_outcome(r, "unknown"),
                            "duration_s": None,
                        }
                        for r in sorted(rows, key=_recent_ledger_key, reverse=True)[:10]
                    ],
                )
            )
        elif ledger.exists():
            lanes.append(_lane(lane_id, "frontier", tier, label, reason="no valid ledger rows"))
        else:
            reason = (
                "no wrapper or ledger on this machine; reached via Claude Code/Codex model selection"
                if lane_id in ("mythos", "astra")
                else "no ledger found"
            )
            lanes.append(_lane(lane_id, "frontier", tier, label, reason=reason))
    return lanes, routes, errors


def _claude(config: dict, now: dt.datetime, errors: list) -> dict:
    base = _path(config, "claude_projects", ".claude/projects")
    files = _files(base, "**/*.jsonl")
    cutoff = now - dt.timedelta(minutes=10)
    active = 0
    checked = 0
    starts = []
    recent_at = []
    for path in files[:1000]:
        if collect_cancelled():
            break
        try:
            mtime = dt.datetime.fromtimestamp(path.stat().st_mtime, dt.timezone.utc)
            checked += 1
            if mtime >= cutoff:
                active += 1
            # Lane time is the first record's own timestamp, not a later one. Recent activity is
            # the last one: transcripts are append-only, so reading from the end finds it at once.
            lines = _tail_lines(path)
            first = _record_time(next(_parsed(lines), {}))
            newest = next(filter(None, map(_record_time, _parsed(reversed(lines)))), None)
            if first is not None:
                starts.append(first)
            if newest is not None:
                recent_at.append(newest)
        except Exception as exc:  # noqa: BLE001 - per-file collector boundary
            errors.append(
                {
                    "lane": "claude-code",
                    "error": _safe(f"{type(exc).__name__}: {str(exc).replace(str(Path.home()), '~')}")
                    or type(exc).__name__,
                }
            )
    if not files:
        state, reason = "unknown", "no session ledger found"
    elif not checked:
        state, reason = "unknown", "no session ledger could be read"
    elif active:
        state, reason = "up", "active session files observed"
    else:
        # Same 10-minute window as active_sessions: an old transcript is not a live session.
        state, reason = "idle", "No recent session activity"
    return _lane(
        "claude-code",
        "agent",
        2,
        "Claude Code",
        state,
        reason,
        _stamp(max(starts)) if starts else None,
        usage={"active_sessions": active if checked else None},
        recent=[
            {"at": _stamp(t), "task": "Claude session", "outcome": "unknown", "duration_s": None}
            for t in sorted(recent_at, reverse=True)[:8]
        ],
    )


def _jev(config: dict, now: dt.datetime, errors: list):
    path = _path(config, "jev_ledger", ".local/state/agiw/lanes/jev.jsonl")
    rows, _ = _ledger_rows(path) if path.exists() else ([], False)
    exists = _path(config, "jev_executable", "bin/agiw-jev").exists()
    recent, routes = [], []
    for row in rows:
        at = _iso(row.get("at") or row.get("timestamp") or row.get("created_at"))
        verb = row.get("verb")
        kind_raw = row.get("kind") or row.get("event") or row.get("phase") or verb or "record"
        kind = (
            "triage"
            if "triage" in str(kind_raw).lower()
            else "pre"
            if "pre" in str(kind_raw).lower()
            else "post"
            if "post" in str(kind_raw).lower()
            else "record"
        )
        result_raw = row.get("outcome") or row.get("result")
        outcome = (
            _safe(result_raw)
            if isinstance(result_raw, str) and result_raw in ("ok", "error", "429", "timeout", "success", "failed")
            else ("error" if row.get("error") else "unknown")
        )
        if at:
            recent.append(
                {"at": _stamp(at), "task": "Jev " + (kind or "record"), "outcome": outcome, "duration_s": None}
            )
        lane = _safe(row.get("lane") or row.get("route"))
        if lane and ("route" in (kind or "").lower() or "triage" in (kind or "").lower()):
            routes.append(
                {
                    "at": _stamp(at),
                    "task": "Jev routing",
                    "lane": lane,
                    "tier": 0,
                    "outcome": outcome,
                    "escalated_from": None,
                }
            )
    recent.sort(key=lambda r: r["at"] or "", reverse=True)
    for row in rows:
        at = _iso(row.get("at") or row.get("timestamp") or row.get("created_at"))
        kind_raw = str(row.get("kind") or row.get("event") or row.get("phase") or row.get("verb") or "").lower()
        if at and ("pre" in kind_raw or "post" in kind_raw):
            flagged = row.get("flagged")
            ok = row.get("ok")
            if (
                isinstance(flagged, (int, float))
                and not isinstance(flagged, bool)
                and isinstance(ok, (int, float))
                and not isinstance(ok, bool)
            ):
                outcome = "error" if flagged > 0 else "ok" if ok > 0 else "observed"
            else:
                outcome = _safe(row.get("outcome") or row.get("result") or "observed")
            routes.append(
                {
                    "at": _stamp(at),
                    "task": _safe(row.get("id")) or "Jev task",
                    "lane": "jev",
                    "tier": 0,
                    "outcome": outcome,
                    "escalated_from": None,
                }
            )
    return _lane(
        "jev",
        "tool",
        0,
        "Jev",
        "unknown" if not rows else "up",
        "ledger observed" if rows else "no ledger found",
        recent[0]["at"] if recent else None,
        usage={"records": len(rows), "executable_present": exists},
        recent=recent[:8],
    ), routes


def _nisi(config: dict, now: dt.datetime, errors: list) -> dict:
    executable = shutil.which("nisi", path=config.get("path"))
    version = None
    if executable:
        try:
            pkg = Path(os.path.realpath(executable)).parent.parent / "package.json"
            data = json.loads(pkg.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            data = None
        raw = data.get("version") if isinstance(data, dict) else None
        if isinstance(raw, str) and re.fullmatch(r"[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}", raw):
            version = raw
    reports = _path(config, "nisi_reports", ".local/state/nisi/reports")
    files = _files(reports, "**/*") if reports.exists() else []
    recent = []
    for path in files[:100]:
        if collect_cancelled():
            break
        if not path.is_file():
            continue
        try:
            records = _records(path)
            row = next(records, None)
            at = _iso(row.get("at") or row.get("timestamp") or row.get("created_at")) if row else None
            if at:
                recent.append(
                    {
                        "at": _stamp(at),
                        "task": "Nisi run",
                        "outcome": _ledger_outcome(row, "unknown"),
                        "duration_s": None,
                    }
                )
        except Exception as exc:  # noqa: BLE001 - per-file collector boundary
            errors.append(
                {
                    "lane": "nisi",
                    "error": _safe(f"{type(exc).__name__}: {str(exc).replace(str(Path.home()), '~')}")
                    or type(exc).__name__,
                }
            )
    return _lane(
        "nisi",
        "tool",
        0,
        "Nisi",
        "unknown",
        "executable found; no recent reports"
        if executable and not recent
        else "report metadata observed"
        if recent
        else "nisi executable not found",
        recent[0]["at"] if recent else None,
        usage={"recent_runs": len(recent), "version": version},
        recent=recent[:8],
    )


def collect_tool_lanes(now: dt.datetime, config: dict) -> tuple[list, list, list]:
    errors, routes = [], []
    lanes = []
    try:
        lanes.append(_nisi(config, now, errors))
    except Exception as exc:  # noqa: BLE001 - lane collector boundary
        errors.append(
            {
                "lane": "nisi",
                "error": _safe(f"{type(exc).__name__}: {str(exc).replace(str(Path.home()), '~')}")
                or type(exc).__name__,
            }
        )
        lanes.append(_lane("nisi", "tool", 0, "Nisi"))
    try:
        lane, found = _jev(config, now, errors)
        lanes.append(lane)
        routes.extend(found)
    except Exception as exc:  # noqa: BLE001 - lane collector boundary
        errors.append(
            {
                "lane": "jev",
                "error": _safe(f"{type(exc).__name__}: {str(exc).replace(str(Path.home()), '~')}")
                or type(exc).__name__,
            }
        )
        lanes.append(_lane("jev", "tool", 0, "Jev"))
    try:
        lanes.append(_claude(config, now, errors))
    except Exception as exc:  # noqa: BLE001 - lane collector boundary
        errors.append(
            {
                "lane": "claude-code",
                "error": _safe(f"{type(exc).__name__}: {str(exc).replace(str(Path.home()), '~')}")
                or type(exc).__name__,
            }
        )
        lanes.append(_lane("claude-code", "agent", 2, "Claude Code"))
    try:
        version = "1.1.0"
        if tomllib:
            repo_dir = Path(config.get("repo_dir") or Path(__file__).resolve().parent).expanduser()
            project = tomllib.loads((repo_dir / "pyproject.toml").read_text()).get("project", {})
            version = project.get("version") if isinstance(project.get("version"), str) else version
        lanes.append(
            _lane("agiw-suite", "tool", 0, "AGIW Suite", "up", "observer source version", usage={"version": version})
        )
    except Exception as exc:  # noqa: BLE001 - lane collector boundary
        errors.append(
            {
                "lane": "agiw-suite",
                "error": _safe(f"{type(exc).__name__}: {str(exc).replace(str(Path.home()), '~')}")
                or type(exc).__name__,
            }
        )
        lanes.append(_lane("agiw-suite", "tool", 0, "AGIW Suite"))
    return lanes, routes, errors
