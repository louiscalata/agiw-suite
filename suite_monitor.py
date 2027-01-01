"""Aggregate read-only suite lane observations."""

from __future__ import annotations

import argparse
import copy
import datetime as dt
import heapq
import json
import os
import re
import sys
import threading
import time
from concurrent.futures import Future
from itertools import chain
from pathlib import Path
from time import monotonic as _wait_clock

import suite_lanes_local

try:
    import suite_lanes_frontier
    from suite_lanes_frontier import _lane as _frontier_lane
    from suite_lanes_frontier import collect_frontier_lanes, collect_tool_lanes
except ImportError:
    suite_lanes_frontier = None

    def _missing(now, config):
        return [], [], [{"lane": "frontier", "error": "collector missing"}]

    collect_frontier_lanes = collect_tool_lanes = _missing

DEFAULT_ORDER = [
    ["agiw-suite", "nisi", "jev"],
    ["linux-5080", "mini-ollama", "mbp-muse", "winpc-gptoss", "macpro-router"],
    ["codex-cli", "codex-free-pool", "gemini-neon"],
    ["mythos", "astra"],
]
DEFAULT_TIERS = [
    "AGIW suite + Nisi + Jev",
    "Machine LLMs",
    "Codex / free pool / Gemini Neon",
    "Mythos / Astra (only if needed)",
]
LANE_TIERS = {lane: tier for tier, group in enumerate(DEFAULT_ORDER) for lane in group}
LANE_TIERS.update({"claude-code": 2, "gemini-neon": 2})
# A timed-out collector drops its whole group. These are the lanes that group
# would have returned, so each one stays on the board.
_TOOL_TIMEOUT_LANES = (
    ("nisi", "tool", 0, "Nisi"),
    ("jev", "tool", 0, "Jev"),
    ("claude-code", "agent", 2, "Claude Code"),
    ("agiw-suite", "tool", 0, "AGIW Suite"),
)
_FRONTIER_TIMEOUT_LANES = (
    ("codex-cli", "frontier", 2, "Codex CLI"),
    ("codex-free-pool", "frontier", 2, "Codex Free Pool"),
    ("gemini-neon", "frontier", 2, "Gemini Neon"),
    ("mythos", "frontier", 3, "Mythos"),
    ("astra", "frontier", 3, "Astra"),
)
_CACHE = {"at": 0.0, "value": None}
_LOCK = threading.Lock()
_COLLECT_TIMEOUT_SECONDS = 2.5
_COLLECTING = (threading.Lock(), threading.Lock())
_COLLECT_CANCEL = (threading.Event(), threading.Event())


def load_config():
    path = Path(os.environ.get("AGIW_SUITE_CONFIG", str(Path.home() / ".config/agiw/suite-monitor.json")))
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
        return data if isinstance(data, dict) else {}
    except (OSError, ValueError, UnicodeError):
        return {}


def _iso(now):
    if isinstance(now, str):
        parsed = dt.datetime.fromisoformat(now.replace("Z", "+00:00"))
        now = parsed
    if isinstance(now, dt.datetime):
        stamp = now if now.tzinfo else now.replace(tzinfo=dt.timezone.utc)
        return stamp.astimezone(dt.timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z")
    return dt.datetime.fromtimestamp(float(now), dt.timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z")


def _redact(value):
    if isinstance(value, str):
        return suite_lanes_local._clean(value)
    if isinstance(value, list):
        return [_redact(item) for item in value]
    if isinstance(value, dict):
        return {key: _redact(item) for key, item in value.items()}
    return value


def _collector_errors(lane_id, exc):
    home = str(Path.home())
    message = str(exc).replace(home, "~")
    return {"lane": lane_id, "error": f"{type(exc).__name__}: {suite_lanes_local._clean(message)}"}


_MAX_ROUTE_BYTES = 64 * 1024


def _route(raw):
    try:
        row = json.loads(raw.decode("utf-8"))
    except (ValueError, RecursionError):
        return None
    lane = row.get("lane") if isinstance(row, dict) else None
    if (
        not isinstance(lane, str)
        or lane not in LANE_TIERS
        or not all(isinstance(row.get(key), str) for key in ("at", "task", "outcome"))
        or (row.get("escalated_from") is not None and not isinstance(row.get("escalated_from"), str))
    ):
        return None
    return {
        "at": row["at"],
        "task": row["task"],
        "lane": lane,
        "tier": LANE_TIERS[lane],
        "outcome": row["outcome"],
        "escalated_from": row.get("escalated_from"),
    }


def _ledger_routes(config, errors):
    invalid = 0
    try:
        route_path = Path(config.get("routes_ledger", "~/.local/state/agiw/lanes/routes.jsonl")).expanduser()
        if not route_path.is_absolute():
            route_path = Path(config.get("home") or Path.home()) / route_path
        with route_path.open("rb") as stream:
            while raw := stream.readline(_MAX_ROUTE_BYTES + 1):
                if len(raw) > _MAX_ROUTE_BYTES and not raw.endswith(b"\n"):
                    # Drain the same line without parsing fragments as routes.
                    while raw and not raw.endswith(b"\n"):
                        raw = stream.readline(_MAX_ROUTE_BYTES)
                    invalid += 1
                elif (row := _route(raw)) is None:
                    invalid += 1
                else:
                    yield row
    except UnicodeEncodeError:
        errors.append({"lane": "routes", "error": "UnicodeEncodeError: cannot encode route ledger path"})
    except OSError:
        pass
    if invalid:
        error = {"lane": "routes", "error": "ValueError: invalid route row"}
        if invalid > 1:
            error["count"] = invalid
        errors.append(error)


def collect_suite(now=None, config=None):
    config = load_config() if config is None else config
    when = dt.datetime.now(dt.timezone.utc) if now is None else now
    local_now = _iso(when)
    local_config = config if isinstance(config, dict) else {}
    lanes = suite_lanes_local.collect_local_lanes(local_now, local_config)
    routes, errors = [], []
    # Threads are daemonized because an OS probe can hang beyond its deadline;
    # a normal executor context manager would wait for that worker on exit.
    results = [None, None]
    failures = [None, None]
    done = [threading.Event(), threading.Event()]
    collectors = (collect_tool_lanes, collect_frontier_lanes)

    def run_collector(index, collector):
        if suite_lanes_frontier is not None:
            suite_lanes_frontier.install_collect_cancel(_COLLECT_CANCEL[index])
        try:
            results[index] = collector(when, local_config)
        except Exception as exc:  # noqa: BLE001 - collector boundary
            failures[index] = exc
        finally:
            if suite_lanes_frontier is not None:
                suite_lanes_frontier.clear_collect_cancel()
            _COLLECTING[index].release()
            done[index].set()

    workers = [
        threading.Thread(target=run_collector, args=(i, collector), daemon=True, name=f"suite-lane-{i}")
        for i, collector in enumerate(collectors)
    ]
    for index, worker in enumerate(workers):
        if not _COLLECTING[index].acquire(blocking=False):
            continue
        _COLLECT_CANCEL[index].clear()
        try:
            worker.start()
        except BaseException:
            _COLLECTING[index].release()
            raise
    deadline = time.monotonic() + _COLLECT_TIMEOUT_SECONDS
    for index, collector in enumerate(collectors):
        if workers[index].ident is not None:
            done[index].wait(max(0, deadline - time.monotonic()))
        lane_id = "claude-code" if collector is collect_tool_lanes else "frontier"
        if not done[index].is_set():
            _COLLECT_CANCEL[index].set()
            errors.append({"lane": lane_id, "error": "collector timed out"})
            group = _TOOL_TIMEOUT_LANES if collector is collect_tool_lanes else _FRONTIER_TIMEOUT_LANES
            for spec in group:
                lanes.append(_frontier_lane(*spec, reason="collector timed out"))
            continue
        if failures[index] is not None:
            errors.append(_collector_errors(lane_id, failures[index]))
            continue
        extra_lanes, extra_routes, extra_errors = results[index] or ([], [], [])
        lanes.extend(extra_lanes or [])
        routes.extend(extra_routes or [])
        errors.extend(extra_errors or [])
    order = (
        config.get("pipeline", {}).get("order", DEFAULT_ORDER)
        if isinstance(config.get("pipeline", {}), dict)
        else DEFAULT_ORDER
    )
    if (
        not isinstance(order, (list, tuple))
        or any(not isinstance(group, (list, tuple)) for group in order)
        or any(not isinstance(lane, str) for group in order for lane in group)
    ):
        order = DEFAULT_ORDER
    else:
        # JSON configs can contain arrays, while downstream pipeline consumers expect
        # a nested list. Normalize accepted tuples without retaining caller objects.
        order = [list(group) for group in order]
    positions = {lane: index for index, lane in enumerate(item for group in order for item in group)}
    for lane in lanes:
        lane["tier"] = LANE_TIERS.get(lane.get("id"), lane.get("tier", 99))
    lanes.sort(key=lambda lane: (lane.get("tier", 99), positions.get(lane.get("id"), 999)))
    routes = heapq.nlargest(50, chain(routes, _ledger_routes(config, errors)), key=lambda row: row.get("at") or "")
    tier_labels = (
        config.get("pipeline", {}).get("tier_labels", DEFAULT_TIERS)
        if isinstance(config.get("pipeline", {}), dict)
        else DEFAULT_TIERS
    )
    tier_labels = list(tier_labels) if isinstance(tier_labels, (list, tuple)) else list(DEFAULT_TIERS)
    if len(tier_labels) > 3 and isinstance(tier_labels[3], str):
        tier_labels[3] = re.sub(r"\s*\(only if needed\)\s*", "", tier_labels[3], flags=re.I).strip()
    pipeline = {
        "order": order,
        "tier_labels": tier_labels,
        "routes": routes,
    }
    return _redact(
        {
            "schema": "agiw-suite-monitor/1",
            "generated_at": local_now,
            "lanes": lanes,
            "pipeline": pipeline,
            "errors": errors,
        }
    )


def suite_request_deadline_seconds():
    """How long /api/suite may run before the connection cap closes the socket.

    collect_suite waits out the inline router probe, the other local probes, and
    both remote collectors. The ordinary 2s cap is shorter than that, so a slow
    tree disconnects before the body is written.
    """
    return suite_lanes_local.TIMEOUT + suite_lanes_local.PROBE_WAIT_SECONDS + _COLLECT_TIMEOUT_SECONDS + 1.0


def _finish_collection(cache, flight, value=None, finished=None):
    with _LOCK:
        if value is not None:
            cache.update(value=value, at=finished)
        del cache["flight"]
        flight.set_result(value)


def _collect_cached(cache, flight):
    try:
        value = collect_suite()
        finished = time.monotonic()
    except BaseException:  # noqa: BLE001 - wake every waiter even if the collector exits the worker
        _finish_collection(cache, flight)
    else:
        _finish_collection(cache, flight, value, finished)


def cached_suite():
    # Reserve half a second for the HTTP reply. A timeout leaves the worker
    # in place so even a later request cannot start a second collection.
    deadline = _wait_clock() + suite_request_deadline_seconds() - 0.5
    flight = None
    start = False
    with _LOCK:
        cache = _CACHE
        now = time.monotonic()
        value = cache["value"]
        if value is None or now - cache["at"] >= 2:
            flight = cache.get("flight")
            if flight is None:
                cache["flight"] = flight = Future()
                start = True
    if start:
        try:
            threading.Thread(target=_collect_cached, args=(cache, flight), daemon=True, name="suite-cache").start()
        except BaseException:
            _finish_collection(cache, flight)
            raise
    if flight is not None:
        value = flight.result(timeout=max(0, deadline - _wait_clock()))
        # Publication can win the race to reacquire the condition after timeout.
        if _wait_clock() >= deadline:
            raise TimeoutError()
        if value is None:
            raise OSError("collector failed")
    result = copy.deepcopy(value)
    if _wait_clock() >= deadline:
        raise TimeoutError()
    return result


def _table(data):
    print("TIER  LANE             STATE         MODEL                  TOK/S  SLOTS  RATE LIMIT  REASON")
    for lane in data["lanes"]:
        metrics = lane.get("metrics") or {}
        slots = (
            "?"
            if metrics.get("slots_busy") is None or metrics.get("slots_total") is None
            else f"{metrics['slots_busy']}/{metrics['slots_total']}"
        )
        rate = lane.get("rate_limit") or {}
        rate = {**rate, "used_percent": (lane.get("usage") or {}).get("used_percent")}
        tok_s = metrics.get("tok_s") if metrics.get("tok_s") is not None else "?"
        print(
            f"{lane.get('tier', '?'):<5} {lane.get('id', '?'):<16} "
            f"{lane.get('state', 'unknown'):<13} {(lane.get('model') or '?'):<22} "
            f"{tok_s!s:<6} {slots:<6} {_format_retry(rate):<11} {lane.get('reason') or '?'}"
        )


def _format_retry(rate):
    if rate.get("limited") is True:
        if isinstance(rate.get("retry_after_s"), (int, float)):
            seconds = max(0, int(rate["retry_after_s"]))
            return f"429 retry {_human_duration(seconds)}"
        return "429"
    used = rate.get("used_percent")
    if isinstance(used, (int, float)):
        label = f"ok {used:g}%"
        if rate.get("resets_at"):
            reset = dt.datetime.fromisoformat(_iso(rate["resets_at"]).replace("Z", "+00:00"))
            delta = max(0, int((reset - dt.datetime.now(dt.timezone.utc)).total_seconds()))
            days, rem = divmod(delta, 86400)
            label += f" (resets {days}d {rem // 3600}h)" if days else f" (resets {rem // 3600}h)"
        return label
    return "?"


def _human_duration(seconds):
    if seconds < 60:
        return f"{seconds}s"
    if seconds < 3600:
        return f"{seconds // 60}m"
    if seconds < 86400:
        return f"{seconds // 3600}h {seconds % 3600 // 60}m"
    days, remainder = divmod(seconds, 86400)
    return f"{days}d {remainder // 3600}h"


def main(argv=None):
    parser = argparse.ArgumentParser()
    sub = parser.add_subparsers(dest="command")
    route = sub.add_parser("route")
    route.add_argument("--task", required=True)
    route.add_argument("--lane", required=True)
    route.add_argument("--outcome", default="ok")
    route.add_argument("--from", dest="from_lane")
    record = sub.add_parser("record")
    record.add_argument("--lane", required=True)
    record.add_argument("--model")
    record.add_argument("--exit-code", type=int)
    record.add_argument("--stderr-file")
    record.add_argument("--duration", type=float)
    record.add_argument("--task")
    parser.add_argument("--once", action="store_true")
    parser.add_argument("--json", action="store_true")
    parser.add_argument("--watch", type=float, metavar="N")
    try:
        args = parser.parse_args(argv)
    except SystemExit as exc:
        return int(exc.code or 0)
    if args.command == "route":
        if args.lane not in LANE_TIERS or (args.from_lane and args.from_lane not in LANE_TIERS):
            parser.error("unknown lane id")
        cfg = load_config()
        path = Path(cfg.get("routes_ledger", "~/.local/state/agiw/lanes/routes.jsonl")).expanduser()
        if not path.is_absolute():
            path = Path(cfg.get("home") or Path.home()) / path
        record = _redact(
            {
                "at": _iso(dt.datetime.now(dt.timezone.utc)),
                "task": suite_lanes_local._clean(args.task),
                "lane": args.lane,
                "tier": LANE_TIERS[args.lane],
                "outcome": suite_lanes_local._clean(args.outcome),
                "escalated_from": args.from_lane,
            }
        )
        try:
            path.parent.mkdir(parents=True, exist_ok=True)
            with path.open("a", encoding="utf-8") as stream:
                stream.write(json.dumps(record, separators=(",", ":")) + "\n")
        except OSError as exc:
            print(
                f"suite_monitor: route write failed: {type(exc).__name__}: {suite_lanes_local._clean(str(exc).replace(str(Path.home()), '~'))}",
                file=sys.stderr,
            )
            return 1
        return 0
    if args.command == "record":
        allowed = {"gemini-neon", "codex-free-pool", "mythos", "astra"}
        if args.lane not in allowed:
            print("suite_monitor: record failed: unknown lane", file=sys.stderr)
            return 1
        try:
            stderr_text = ""
            if args.stderr_file is not None:
                try:
                    with open(args.stderr_file, "rb") as stream:
                        stderr_text = stream.read(65536).decode("utf-8", "replace")
                except OSError as exc:
                    print(f"suite_monitor: stderr file unreadable: {type(exc).__name__}", file=sys.stderr)
                    return 1
            throttled = args.exit_code not in (None, 0) and bool(
                re.search(r"\b429\b|RESOURCE_EXHAUSTED", stderr_text, re.I)
            )
            delay = None
            patterns = (
                r'"retryDelay"\s*:\s*"([0-9]+(?:\.[0-9]+)?)s"',
                r"retry\s+after\s+([0-9]+(?:\.[0-9]+)?)\s*s",
                r"Retry-After\s*:\s*([0-9]+(?:\.[0-9]+)?)",
            )
            for pattern in patterns:
                match = re.search(pattern, stderr_text, re.I)
                if match:
                    delay = float(match.group(1))
                    break
            outcome = (
                "429"
                if throttled
                else "empty"
                if args.exit_code == 5
                else "ok"
                if args.exit_code in (None, 0)
                else "error"
            )
            home = Path.home()
            cfg = load_config()
            ledgers = cfg.get("ledgers") if isinstance(cfg.get("ledgers"), dict) else {}
            default = home / ".local/state/agiw/lanes" / f"{args.lane}.jsonl"
            path = Path(ledgers.get(args.lane, default)).expanduser()
            if not path.is_absolute():
                path = home / path
            record_data = {
                "at": _iso(dt.datetime.now(dt.timezone.utc)),
                "lane": args.lane,
                "model": suite_lanes_local._clean(args.model) if args.model else None,
                "exit_code": args.exit_code,
                "outcome": outcome,
                "http_status": 429 if throttled else None,
                "retry_after_s": delay,
                "duration_s": args.duration,
                "task": suite_lanes_local._clean(args.task) if args.task else None,
            }
            path.parent.mkdir(parents=True, exist_ok=True)
            with path.open("a", encoding="utf-8") as stream:
                stream.write(json.dumps(record_data, separators=(",", ":"), allow_nan=False) + "\n")
        except Exception as exc:  # noqa: BLE001 - this recorder is a best-effort boundary
            print(f"suite_monitor: record write failed: {type(exc).__name__}", file=sys.stderr)
            return 1
        return 0
    while True:
        try:
            data = collect_suite()
        except Exception:
            if not args.watch:
                raise
            time.sleep(max(0.1, args.watch))
            continue
        print(
            json.dumps(data, separators=(",", ":"), allow_nan=False) if args.json else "", end="\n" if args.json else ""
        ) if args.json else _table(data)
        if not args.watch or args.once:
            return 0
        time.sleep(max(0.1, args.watch))


if __name__ == "__main__":
    raise SystemExit(main())
