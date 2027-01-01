"""Read-only, loopback probes for the local AGIW suite lanes."""

from __future__ import annotations

import concurrent.futures
import http.client
import json
import math
import re
import socket
import threading
import time
import urllib.error
import urllib.parse
import urllib.request

TIMEOUT = 1.5
# Shared wait for the concurrent local probes, after the inline router probe.
PROBE_WAIT_SECONDS = 2.1
_SECRET = re.compile(
    r"(?i)(?:bearer\s+\S+|(?:key|token|password|secret)[=: ]+\S+|[\w.+-]+@[\w.-]+\.[A-Za-z]{2,}|\b(?:\d{1,3}\.){3}\d{1,3}\b|\b(?:[0-9a-f]{1,4}:){2,}[0-9a-f:]*\b)"
)
_IDS = ("linux-5080", "mbp-muse", "mini-ollama", "macpro-router", "winpc-gptoss")
_BASE = {
    "linux-5080": ("Linux RTX 5080", "linux", "http://127.0.0.1:18888", None),
    "mbp-muse": ("MacBook Pro Muse", "mac", "http://127.0.0.1:18901", "muse-glimmer-30b"),
    "mini-ollama": ("Mini Ollama", "mac", "http://127.0.0.1:11434", None),
    "macpro-router": ("Mac Pro Router", "mac", "http://127.0.0.1:18950", None),
    "winpc-gptoss": ("Windows GPT-OSS", "windows", None, "gpt-oss-120b"),
}


def _clean(value):
    if not isinstance(value, str):
        return None
    value = _SECRET.sub("[redacted]", value)
    return value[:160]


def _number(value):
    return value if type(value) in (int, float) and math.isfinite(value) and value >= 0 else None


def _get(url, timeout=TIMEOUT):
    parsed = urllib.parse.urlsplit(url)
    if (
        parsed.scheme != "http"
        or parsed.hostname != "127.0.0.1"
        or parsed.port == 1234
        or parsed.username
        or parsed.password
        or parsed.query
        or parsed.fragment
    ):
        raise ValueError("refused_url")
    request = urllib.request.Request(url, headers={"Accept": "application/json, text/plain"}, method="GET")
    timeout = min(float(timeout), 2.0)
    connection = http.client.HTTPConnection("127.0.0.1", parsed.port, timeout=timeout)
    expired = threading.Event()

    def expire(sock):
        expired.set()
        try:
            sock.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass

    timer = None
    try:
        connection.connect()
        # The socket timeout restarts with every byte, so this timer bounds the whole request.
        timer = threading.Timer(timeout, expire, (connection.sock,))
        timer.daemon = True
        timer.start()
        target = parsed.path or "/"
        if parsed.query:
            target += "?" + parsed.query
        connection.request("GET", target, headers=dict(request.header_items()))
        response = connection.getresponse()
        if response.status == 501:
            return None, 501
        raw = response.read(1024 * 1024 + 1) if 200 <= response.status < 300 else None
    except UnicodeEncodeError as exc:
        raise OSError(str(exc)) from exc
    except http.client.HTTPException as exc:
        if expired.is_set() and (
            isinstance(exc, http.client.IncompleteRead)
            or isinstance(exc, http.client.BadStatusLine)
            and not exc.line.endswith("\n")
        ):
            raise TimeoutError("probe_timeout") from exc
        raise OSError("bad_response") from exc
    except OSError as exc:
        if expired.is_set():
            raise TimeoutError("probe_timeout") from exc
        raise
    finally:
        if timer is not None:
            timer.cancel()
        connection.close()
    if raw is None:
        raise OSError("http_error")
    if expired.is_set():
        raise TimeoutError("probe_timeout")
    if len(raw) > 1024 * 1024:
        raise ValueError("response_too_large")
    try:
        return json.loads(raw.decode("utf-8")), 200
    except (UnicodeError, ValueError):
        return raw.decode("utf-8", "replace"), 200


def _lane(lane_id, now, state="unknown", reason="not observed", model=None, metrics=None):
    label, machine, _, _ = _BASE[lane_id]
    return {
        "id": lane_id,
        "kind": "local",
        "tier": 1,
        "label": label,
        "machine": machine,
        "model": model,
        "state": state,
        "reason": _clean(reason),
        "observed_at": now,
        "age_s": 0.0,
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
        "rate_limit": {"limited": None, "retry_after_s": None, "resets_at": None, "source": None},
        "usage": None,
        "recent": [],
    }


def _slot_counts(slots):
    unknown = None, None
    if isinstance(slots, dict):
        if slots.get("complete") is False or slots.get("truncated") is True:
            return unknown
        busy, total = slots.get("busy"), slots.get("total")
        if type(busy) is not int or type(total) is not int or not (0 <= busy <= total and total > 0):
            return unknown
        if "slots" not in slots:
            return busy, total
        rows = slots["slots"]
    else:
        rows = slots
    if not isinstance(rows, list) or not rows:
        return unknown
    seen = set()
    active = 0
    for row in rows:
        if not isinstance(row, dict) or type(row.get("is_processing")) is not bool:
            return unknown
        if "id" in row:
            key = row["id"]
            if type(key) not in (int, str) or key in seen:
                return unknown
            seen.add(key)
        active += row["is_processing"]
    if isinstance(slots, dict) and (busy, total) != (active, len(rows)):
        return unknown
    return active, len(rows)


def _llama(lane_id, base, now, model):
    metrics = {
        "tok_s": None,
        "prompt_tok_s": None,
        "slots_busy": None,
        "slots_total": None,
        "queue": None,
        "requests": None,
        "errors": None,
        "p95_latency_s": None,
        "latency_ms": None,
    }
    try:
        _, health_code = _get(base + "/health")
        props, _ = _get(base + "/props")
        slots, code = _get(base + "/slots")
        try:
            raw_metrics, metrics_code = _get(base + "/metrics")
        except (OSError, ValueError):
            raw_metrics, metrics_code = None, 0
        busy, total = _slot_counts(slots) if code == 200 else (None, None)
        metrics["slots_busy"], metrics["slots_total"] = busy, total
        if isinstance(raw_metrics, str):
            predicted = generation_seconds = None
            for line in raw_metrics.splitlines():
                match = re.match(
                    r"^(llamacpp:tokens_predicted_total|llamacpp:tokens_predicted_seconds_total|llamacpp:requests_deferred|llamacpp:n_busy_slots)\s+([0-9.eE+-]+)",
                    line,
                )
                if match:
                    value = _number(float(match.group(2)))
                    if match.group(1) == "llamacpp:tokens_predicted_total":
                        predicted = value
                    if match.group(1) == "llamacpp:tokens_predicted_seconds_total":
                        generation_seconds = value
                    if match.group(1) == "llamacpp:requests_deferred" and metrics["queue"] is None:
                        metrics["queue"] = value
            if predicted is not None and generation_seconds:
                metrics["tok_s"] = predicted / generation_seconds
        if metrics["tok_s"] is None and metrics_code != 200 and total is not None:
            rows = slots if isinstance(slots, list) else slots.get("slots", [])
            rates = []
            for row in rows:
                direct = _number(row.get("predicted_per_second"))
                if direct is not None:
                    rates.append(direct)
                    continue
                count = _number(row.get("n_decoded"))
                seconds = _number(row.get("t_token_generation"))
                if count is not None and seconds:
                    rates.append(count / seconds)
            if rates:
                metrics["tok_s"] = sum(rates)
        if metrics["tok_s"] is not None and not math.isfinite(metrics["tok_s"]):
            metrics["tok_s"] = None
        actual = props.get("model_alias") or props.get("model") if isinstance(props, dict) else None
        actual = _clean(actual) if isinstance(actual, str) else model
        if health_code != 200:
            metrics["slots_busy"], metrics["slots_total"] = None, None
            return _lane(lane_id, now, "unknown", "health unavailable", actual, metrics)
        return _lane(
            lane_id,
            now,
            "up",
            "health ok" + (f"; {busy}/{total} slots busy" if busy is not None and total is not None else ""),
            actual,
            metrics,
        )
    except (OSError, TimeoutError, ValueError, urllib.error.URLError):
        return _lane(lane_id, now, "unknown", "probe failed or timed out", model, metrics)


def _ollama(base, now):
    try:
        payload, _ = _get(base + "/api/ps")
        _get(base + "/api/version")
        models = payload.get("models") if isinstance(payload, dict) else None
        if not isinstance(models, list):
            return _lane("mini-ollama", now, reason="loaded models unavailable")
        names = []
        for row in models:
            if isinstance(row, dict):
                for key in ("name", "model"):
                    name = row.get(key)
                    if isinstance(name, str) and name.strip():
                        names.append(name)
                        break
        if models and not names:
            return _lane("mini-ollama", now, reason="loaded models unavailable")
        return _lane(
            "mini-ollama",
            now,
            "up" if names else "idle",
            "loaded model observed" if names else "no models loaded",
            ", ".join(names) if names else None,
        )
    except (OSError, TimeoutError, ValueError, urllib.error.URLError):
        return _lane("mini-ollama", now, reason="probe failed or timed out")


def _backend_stats(stats, backend):
    data = stats.get(backend)
    if (
        isinstance(data, dict)
        and any(key in data for key in ("up", "coherent", "gen_tok_s", "requests", "p95_latency_s"))
        and all(key not in data or isinstance(data[key], bool) for key in ("up", "coherent"))
    ):
        return data
    return None


def collect_local_lanes(now, config):
    """Collect the five fixed lanes concurrently; config contains loopback bases."""
    bases = {}
    supplied = config.get("local_urls", {}) if isinstance(config, dict) else {}
    for lane_id, (_, _, default, _) in _BASE.items():
        bases[lane_id] = supplied.get(lane_id, default) if isinstance(supplied, dict) else default
    work = {}
    pool = concurrent.futures.ThreadPoolExecutor(max_workers=8)
    try:
        for lane_id in ("linux-5080", "mbp-muse"):
            _, _, _, model = _BASE[lane_id]
            work[lane_id] = pool.submit(_llama, lane_id, bases[lane_id], now, model)
        work["mini-ollama"] = pool.submit(_ollama, bases["mini-ollama"], now)
        try:
            stats, status = _get(bases["macpro-router"] + "/stats")
            if not (200 <= status < 300 and isinstance(stats, dict)):
                raise ValueError("invalid router stats")
            mac_data = _backend_stats(stats, "macpro")
            win_data = _backend_stats(stats, "winpc")
            if mac_data is None and win_data is None:
                raise ValueError("invalid router stats")
            router_error = None
        except (OSError, TimeoutError, ValueError, urllib.error.URLError):
            stats, router_error = {}, "router probe failed or timed out"
            mac_data = win_data = None

        def mapped(data):
            if data is None or data.get("up") is False or data.get("coherent") is False:
                return None
            return {
                "tok_s": _number(data.get("gen_tok_s")),
                "prompt_tok_s": None,
                "slots_busy": None,
                "slots_total": None,
                "queue": None,
                "requests": _number(data.get("requests")),
                "errors": None,
                "p95_latency_s": _number(data.get("p95_latency_s")),
                "latency_ms": None,
            }

        mac = mapped(mac_data)
        win = mapped(win_data)
        mac_error = router_error
        if "macpro" in stats and mac is None:
            mac_error = "router backend unavailable"
        work["macpro-router"] = concurrent.futures.Future()
        work["macpro-router"].set_result(
            _lane(
                "macpro-router",
                now,
                "unknown" if mac_error else "up",
                "router active; macpro backend observed"
                if mac
                else mac_error or "router active; no macpro backend",
                metrics=mac,
            )
        )
        work["winpc-gptoss"] = concurrent.futures.Future()
        work["winpc-gptoss"].set_result(
            _lane(
                "winpc-gptoss",
                now,
                "up" if win else "unknown",
                "router backend observed"
                if win
                else "router backend unavailable"
                if not router_error
                else router_error,
                "gpt-oss-120b",
                win,
            )
        )
        result = []
        deadline = time.monotonic() + PROBE_WAIT_SECONDS
        for lane_id in _IDS:
            try:
                result.append(work[lane_id].result(timeout=max(0.0, deadline - time.monotonic())))
            except concurrent.futures.TimeoutError:
                result.append(_lane(lane_id, now, reason="probe failed or timed out"))
    finally:
        pool.shutdown(wait=False, cancel_futures=True)
    return result
