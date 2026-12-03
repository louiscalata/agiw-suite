"""Shared probe limits, parsing and bounded I/O."""

from __future__ import annotations

import http.client
import json
import math
import os
import socket
import subprocess
import sys
import threading
from importlib import import_module
from pathlib import Path
from typing import Any, Callable
from urllib.parse import urlsplit

from .jsonutil import loads_strict


def _setup_shared_root() -> Path:
    # Shared modules sit beside agiw_win in an install and above windows in a checkout.
    # Append so the shared root does not shadow the Windows test package.
    parents = Path(__file__).resolve().parents
    for root in (parents[1], parents[2]):
        if (root / "machine_state.py").is_file():
            if str(root) not in sys.path:
                sys.path.append(str(root))
            break
    return root


_setup_shared_root()
PEER_FUTURE_SKEW = import_module("machine_state").PEER_FUTURE_SKEW
parse_slot_speculative = import_module("speculative_telemetry").parse_slot_speculative

IS_WINDOWS = os.name == "nt"
CREATE_NO_WINDOW = 0x08000000 if IS_WINDOWS else 0

HTTP_TIMEOUT = 0.7
HTTP_MAX_BYTES = 256_000

# A fresh file's mtime can read a few ms ahead of time.time() (NTFS timestamps are coarser than the clock), so a small
# lead is not a future-dated queue entry or codemode manifest.
FILE_FUTURE_SKEW = 2.0

DEFAULT_SHARE_ROOT = Path(r"C:\SharedChami")


def _new_owner_unverified(module: str) -> type[RuntimeError]:
    class OwnerUnverifiedError(RuntimeError):
        """The listener owner changed or could not be rechecked before an endpoint read."""

    OwnerUnverifiedError.__name__ = "OwnerUnverified"
    OwnerUnverifiedError.__qualname__ = "OwnerUnverified"
    OwnerUnverifiedError.__module__ = module
    return OwnerUnverifiedError


OwnerUnverified = _new_owner_unverified(__name__)

Fetch = Callable[[str, float, int], Any]


# --------------------------------------------------------------------- helpers
def _string(value: Any, limit: int = 160) -> str | None:
    if not isinstance(value, str):
        return None
    cleaned = "".join(c for c in value if c.isprintable()).strip()
    return cleaned[:limit] or None


def _number(value: Any, low: float = -1e12, high: float = 1e12) -> int | float | None:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    if isinstance(value, float) and not math.isfinite(value):
        return None
    return value if low <= value <= high else None


def _source(source_id: str, label: str, state: str, detail: str, age: float | None = 0.0) -> dict[str, Any]:
    return {
        "id": source_id,
        "label": label,
        "state": state,
        "ageSeconds": age if state in ("live", "recorded") else None,
        "detail": detail,
    }


def http_get_json(url: str, timeout: float = HTTP_TIMEOUT, max_bytes: int = HTTP_MAX_BYTES) -> Any:
    """GET a fixed URL with a byte cap and a total deadline; JSON when it parses, else a short text prefix.

    The socket timeout bounds each read; the deadline bounds the whole response, so a peer that
    trickles one byte per timeout cannot hold a poller (it fails at 2 x timeout).
    """
    parts = urlsplit(url)
    if parts.scheme != "http" or not parts.hostname:
        raise ValueError("only plain http URLs are probed")
    if parts.username is not None or parts.password is not None:
        raise ValueError("credentials in probe URL refused")
    port = parts.port or 80
    conn = http.client.HTTPConnection(parts.hostname, port, timeout=timeout)
    expired = threading.Event()
    response_socket = None
    response = None

    def expire() -> None:
        # A blocking recv cannot see a deadline; shutting the socket down makes it return at once,
        # whether the peer is stalling the headers or trickling the body.
        expired.set()
        sock = conn.sock
        if sock is None:
            sock = response_socket
        if sock is not None:
            try:
                sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass

    timer = threading.Timer(2 * timeout, expire)
    timer.daemon = True
    timer.start()
    try:
        host = f"[{parts.hostname}]" if ":" in parts.hostname else parts.hostname
        target = (parts.path or "/") + (f"?{parts.query}" if parts.query else "")
        conn.request("GET", target, headers={"Accept": "application/json", "Host": f"{host}:{port}"})
        # A closing response detaches conn.sock while its body still owns the socket.
        response_socket = conn.sock
        response = conn.getresponse()  # http.client never follows redirects
        if response.status >= 300:
            raise OSError(f"HTTP Error {response.status}")
        body = response.read(max_bytes + 1)
    except (OSError, http.client.HTTPException) as error:
        if expired.is_set():
            raise TimeoutError("HTTP response exceeded its total deadline") from error
        raise
    finally:
        timer.cancel()
        if response is not None:
            response.close()
        conn.close()
    if expired.is_set():
        raise TimeoutError("HTTP response exceeded its total deadline")
    if len(body) > max_bytes:
        raise ValueError("oversized HTTP response")
    raw = body.decode("utf-8", errors="replace")
    try:
        return loads_strict(raw)
    except (json.JSONDecodeError, ValueError):
        return raw[:256]


def read_json(path: Path, max_bytes: int = 256_000) -> Any:
    """A capped JSON read that refuses links and oversized files (utf-8 with or without BOM)."""
    if path.is_symlink():
        raise ValueError("linked file refused")
    if path.stat().st_size > max_bytes:
        raise ValueError("oversized file")
    with path.open("rb") as stream:
        payload = stream.read(max_bytes + 1)
    if len(payload) > max_bytes:
        raise ValueError("oversized file")
    return loads_strict(payload.decode("utf-8-sig"))


def run_quiet(args: list[str], timeout: float) -> str:
    """Run a fixed command without a console window; stdout text or an exception."""
    completed = subprocess.run(
        args,
        capture_output=True,
        text=True,
        timeout=timeout,
        stdin=subprocess.DEVNULL,
        creationflags=CREATE_NO_WINDOW,
        encoding="utf-8",
        errors="replace",
    )
    if completed.returncode != 0:
        raise RuntimeError(f"exit {completed.returncode}")
    return completed.stdout


def short_host(name: Any) -> str | None:
    """The first DNS label, case-folded: how a configured name is matched to a report's host."""
    if not isinstance(name, str) or not name.strip():
        return None
    return name.strip().split(".")[0].casefold() or None


# The Mac reader reconciles against chami-dispatch inventory names; lanes serve under their aliases.
INVENTORY_IDS = {"openai/gpt-oss-20b": "gpt-oss-20b", "qwen3.8-27b": "Qwen3.8-27B Q4_K_M"}


def public_id(value: Any) -> str | None:
    """A model identifier fit to publish on the share: path-shaped values keep only their final name."""
    if not isinstance(value, str) or not value:
        return None
    if value not in INVENTORY_IDS and ("\\" in value or "/" in value):
        value = value.replace("\\", "/").rstrip("/").rsplit("/", 1)[-1]
    return value[:120] or None


def source_current(source: Any) -> bool:
    """An explicit degraded read never authorizes retained values from that source."""
    if not isinstance(source, dict) or source.get("state") not in ("live", "recorded"):
        return False
    age = source.get("ageSeconds", 0)  # older source rows omitted the age
    return (
        _number(age, 0, 30) is not None and source.get("complete") is not False and source.get("truncated") is not True
    )


def python_info() -> str:
    return f"Python {sys.version.split()[0]}"
