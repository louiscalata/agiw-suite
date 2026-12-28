"""Configured Mac identity, shared presence and local peer-link evidence."""

from __future__ import annotations

import ctypes
import datetime as dt
import json
import math
import os
import socket
import stat
import sys
from pathlib import Path
from typing import Any

from . import buildinfo
from .jsonutil import loads_strict
from .probes_common import IS_WINDOWS, PEER_FUTURE_SKEW, _number, _source, _string, read_json, short_host
from .probes_publish import _handle_is_reparse, _platform_directory_symlink, is_link_or_junction
from .probes_status import STATUS_LOADED_STATES, pc_status


# --------------------------------------------------------------- Mac identity
# 0.2.0 dropped the LAN probe of the Mac's LM Studio. The Mac's :1234 is NVIDIA PAIR's loopback-only proxy, so the
# probe failed by design and only produced a permanent "LAN check failed" limitation. The Mac now appears from its own
# presence on SharedChami (and the paired peer link when enabled), attributed only to the identity configured in
# llm-lab/mac-reach/hosts.json. Nothing on this PC sends a request to the Mac.
def configured_mac_name(share_root: Path) -> str | None:
    """The configured Mac identity (hostname, else mDNS name) from llm-lab/mac-reach/hosts.json."""
    return configured_mac_identity(share_root)[0]


def configured_mac_identity(share_root: Path) -> tuple[str | None, str]:
    """Mac name plus a reason distinguishing absent configuration from an unreadable identity."""
    try:
        data = read_json(share_root / "llm-lab" / "mac-reach" / "hosts.json")
    except FileNotFoundError:
        return None, "unconfigured"
    except (OSError, ValueError, json.JSONDecodeError):
        return None, "config-unreadable"
    if not isinstance(data, dict):
        return None, "config-unreadable"
    if "mac" not in data:
        return None, "unconfigured"
    mac = data.get("mac") if isinstance(data, dict) else None
    if not isinstance(mac, dict):
        return None, "config-unreadable"
    for key in ("hostname", "mdns"):
        raw = mac.get(key)
        if not isinstance(raw, str) or not raw.isprintable():
            continue
        name = raw.strip()
        labels = (name[:-1] if name.endswith(".") else name).split(".")
        if len(name) <= 253 and all(PEER_HOST.fullmatch(label) for label in labels):
            return name, "configured"
    return None, "config-unreadable"


# ------------------------------------------------------------------ peer link
# Every AGIW instance keeps its observer on loopback, so instances meet on the share instead of the
# network: each writes llm-lab/status/agiw-peers/<host>.json every 10 s and reads the others. Nothing
# here opens a listener, and a peer file is evidence of what that host observed, not a live connection.
PEER_DIR = ("llm-lab", "status", "agiw-peers")
PEER_FRESH_SECONDS = 30.0
# Both editions use machine_state.PEER_FUTURE_SKEW as the clock-lead limit for presence reports.
PEER_MAX_FILES = 16
PEER_MAX_BYTES = 65536
PEER_SCAN_LIMIT = 256
PEER_HOST = __import__("re").compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,62}\Z")


def peer_dir(share_root: Path) -> Path:
    return share_root.joinpath(*PEER_DIR)


def host_id() -> str:
    name = socket.gethostname().split(".")[0].lower()
    return name if PEER_HOST.match(name) else "windows-pc"


def peer_presence(snapshot: dict[str, Any], host: str) -> dict[str, Any]:
    """This instance's presence: who it is and the verified model states it sees. No paths, prompts or keys."""
    status = pc_status(snapshot)
    status_models = status["models"]
    models_total = len(snapshot.get("lanes") or [])
    if models_total > 32:
        status_models = sorted(status_models, key=lambda model: model["loadedState"] != "loaded")[:32]
    models = []
    for model in status_models:
        row = {key: model[key] for key in ("id", "aliases", "loadedState", "activity", "slotsBusy", "slotsTotal")}
        # The Mac can select presence ahead of status from the same sample.
        # Keep its model details, using pc_status's path-safe servedModel.
        for key in ("lane", "servedModel"):
            value = model.get(key)
            if isinstance(value, str) and value.strip() and value.isprintable():
                row[key] = value[:64] if key == "lane" else value
        rate = _number(model.get("liveTokensPerSecond"), low=0, high=sys.float_info.max)
        if rate is not None:
            row["liveTokensPerSecond"] = rate
        models.append(row)
    presence = {
        "schemaVersion": 1,
        "kind": "agiw-peer",
        "host": host,
        "platform": "windows",
        "edition": "windows",
        "version": snapshot.get("observerVersion"),
        "producer": status["producer"],
        "build": buildinfo.build_public(snapshot.get("build")),
        "observedAt": snapshot.get("observedAt"),
        "observedUnix": snapshot.get("sampledAt"),
        "health": status["health"],
        "modelsTotal": models_total,
        "models": models,
        # Complete only when every lane is listed (none cut off) and each one has a known residency.
        "loadedListComplete": (
            models_total <= 32
            and len(models) == models_total
            and all(model["loadedState"] in ("loaded", "inactive") for model in models)
        ),
        "gpus": status["gpus"],
        "memory": status["memory"],
        # D5 hands-off flag: the Mac shows "PC: hands off" with its cause (AGIW lanes vs other processes).
        "handsOff": status["handsOff"],
        "dashboard": {"bind": "loopback", "port": snapshot.get("dashboardPort")},
        "reads": ["agiw-peers", "mac-status.json"],
    }
    if "pair" in status:
        presence["pair"] = status["pair"]
    return presence


PEER_LINK_STATUS_FILE_NAME = "peer-link-status.json"


def peer_link_status_doc(snapshot: dict[str, Any], host: str) -> dict[str, Any]:
    """The private local file the shipped pairing service serves (``peer_link.py run --status-file``): the presence
    document plus the Nisi and Jev rows. peer_link.project_status reduces it to its allowlist before anything leaves
    this PC, and the file lives in the install's private state folder, never on the guest-writable share."""
    doc = peer_presence(snapshot, host)
    doc["components"] = [row for row in pc_status(snapshot)["components"] if row.get("id") in ("nisi", "jev")]
    return doc


def _peer_models(raw_models: Any, legacy: bool = False) -> tuple[list[dict[str, Any]], bool]:
    """Keep a bounded, unique list and distinguish retained rows from a complete inventory."""
    if not isinstance(raw_models, list):
        return [], False
    models, seen = [], set()
    valid = True
    for model in raw_models[:32]:
        if (
            not isinstance(model, dict)
            or not isinstance(model.get("id"), str)
            or not model["id"].strip()
            or legacy
            and model.get("host") != "mac"
        ):
            continue
        model_id = model["id"][:120]
        if model_id in seen:
            continue
        seen.add(model_id)
        loaded = model.get("loadedState")
        if loaded not in STATUS_LOADED_STATES:
            valid = False
            loaded = "unknown"
        models.append(
            {"id": model_id, "loadedState": loaded, "activity": _string(model.get("activity"), 24) or "unknown"}
        )
    complete = valid and len(raw_models) <= 32 and len(models) == len(raw_models)
    return models, complete


RELAYED_PLATFORMS = {"mac": ("linux",)}  # relayer -> platforms it may relay. The Mac relays Linux only.


def _validate_peer(value: Any, now: float) -> dict[str, Any] | None:
    if (
        not isinstance(value, dict)
        or type(value.get("schemaVersion")) is not int
        or value["schemaVersion"] != 1
        or value.get("kind") != "agiw-peer"
    ):
        return None
    host = value.get("host")
    observed = _number(value.get("observedUnix"))
    if not isinstance(host, str) or not PEER_HOST.match(host) or observed is None or observed > now + PEER_FUTURE_SKEW:
        return None
    platform = _string(value.get("platform"), 24) or "unknown"
    # A relayed report (Linux, written by the Mac) keeps the source machine's observedUnix, so its age is the age of
    # the observation itself, never of the relay. Only a known relayer for a platform it may relay is accepted.
    relayed_by = value.get("relayedBy")
    if relayed_by is not None and (
        not isinstance(relayed_by, str)
        or relayed_by not in RELAYED_PLATFORMS
        or platform not in RELAYED_PLATFORMS[relayed_by]
    ):
        return None
    raw_models = value.get("models")
    models, complete = _peer_models(raw_models)
    loaded_complete = (
        complete
        and value.get("loadedListComplete") is True
        and all(model["loadedState"] in ("loaded", "inactive") for model in models)
    )
    # Complete only when the peer sent a model list and every entry survived: a missing list, a dropped row or a cut at
    # 32 is not evidence of fewer loaded models, so the dashboard makes no count claim from it.
    complete = (
        complete
        and value.get("modelsComplete") is not False
        and type(value.get("modelsTotal")) is int
        and value["modelsTotal"] == len(models)
    )
    age = max(0.0, now - observed)
    return {
        "host": host,
        "platform": platform,
        "edition": _string(value.get("edition"), 24),
        "version": _string(value.get("version"), 24),
        "health": _string(value.get("health"), 16) or "unknown",
        "models": models,
        "modelsComplete": complete,
        "loadedListComplete": loaded_complete,
        "ageSeconds": age,
        "fresh": age <= PEER_FRESH_SECONDS,
        "source": "agiw-peers",
        "observedUnix": observed,
        "relayedBy": relayed_by,
    }


def _redirected_share_directory(directory: Path) -> bool:
    return any(
        is_link_or_junction(part) and not _platform_directory_symlink(part)
        for part in (*reversed(directory.parents), directory)
    )


def _legacy_mac_status(share_root: Path, now: float, *, on_refusal=None) -> dict[str, Any] | None:
    """The Mac's on-demand mac-status.json (written by Codex's status script) as a peer record."""
    path = share_root / "llm-lab" / "status" / "mac-status.json"

    def refused(reason):
        if on_refusal is not None:
            on_refusal(reason, "mac")
        return None

    try:
        if _redirected_share_directory(path.parent):
            return refused("linked-folder")
        value = read_json(path, PEER_MAX_BYTES)
        observed_at = dt.datetime.fromisoformat(str(value["observedAt"]).replace("Z", "+00:00"))
        if observed_at.tzinfo is None:
            observed_at = observed_at.replace(tzinfo=dt.timezone.utc)
        observed = observed_at.timestamp()
    except FileNotFoundError:
        return None
    except OSError:
        return refused("report-unreadable")
    except (ValueError, KeyError, TypeError, OverflowError):
        return refused("report-refused")
    if type(value.get("schemaVersion")) is not int or value["schemaVersion"] != 1 or value.get("host") != "mac":
        return refused("report-refused")
    if observed > now + PEER_FUTURE_SKEW:
        return refused("clock-ahead")
    models, complete = _peer_models(value.get("models"), legacy=True)
    age = max(0.0, now - observed)
    return {
        "host": "mac",
        "platform": "macos",
        "edition": "mac-status",
        "version": None,
        "verified": False,
        "health": _string(value.get("health"), 16) or "unknown",
        "models": models,
        "modelsComplete": complete,
        "ageSeconds": age,
        "fresh": age <= PEER_FRESH_SECONDS,
        "source": "mac-status.json",
        "observedUnix": observed,
        "relayedBy": None,
    }


def _peer_report_entries(directory: Path, refused):
    entries, examined, truncated = [], 0, False
    scan_complete = False
    try:
        if _redirected_share_directory(directory):
            refused("linked-folder")
        else:
            with os.scandir(directory) as scan:
                scan_complete = True
                for entry in scan:
                    examined += 1
                    if examined > PEER_SCAN_LIMIT:  # a flooded folder costs a bounded amount of work
                        truncated = True
                        break
                    stem = entry.name[:-5] if entry.name.endswith(".json") else None
                    if stem and PEER_HOST.match(stem) and entry.is_file(follow_symlinks=False):
                        entries.append(entry)
    except FileNotFoundError:
        entries = []
    except OSError:
        refused("peers-unreadable")
        entries = []
        scan_complete = False
    dated_entries = []
    for entry in entries:
        try:
            dated_entries.append((entry.stat(follow_symlinks=False).st_mtime, entry))
        except FileNotFoundError:
            scan_complete = False
            continue  # A peer can remove its file between enumeration and stat.
        except OSError:
            scan_complete = False
            refused("report-unreadable", entry.name[:-5])
    if len(dated_entries) > PEER_MAX_FILES:
        truncated = True
    scan_complete = scan_complete and not truncated and len(dated_entries) <= PEER_MAX_FILES
    entries = [entry for _, entry in sorted(dated_entries, key=lambda pair: pair[0], reverse=True)[:PEER_MAX_FILES]]
    return entries, scan_complete, truncated


def _peer_presence_summary(peers, scan_complete, truncated, refused, refusals, refusal_hosts):
    peers.sort(key=lambda p: p["ageSeconds"])
    fresh = [p for p in peers if p["fresh"]]
    if truncated:
        refused("scan-truncated")
    detail = (
        f"{'at least ' if refusals else ''}{len(fresh)} reported ({', '.join(p['host'] + (' claims relay by ' + p['relayedBy'] if p.get('relayedBy') else '') for p in fresh)}; "
        "unsigned share files, not verified)"
        if fresh
        else "Peer presence unknown; reports could not be fully read"
        if refusals
        else "No AGIW peer has published in the last 30 s"
        if scan_complete
        else "Peer presence unknown; no complete folder scan"
    )
    if truncated:
        detail += f"; folder scan limited to {PEER_SCAN_LIMIT} entries and {PEER_MAX_FILES} reports"
    if refusals:
        detail += "; " + ", ".join(f"{reason}: {count}" for reason, count in refusals.items())
    stale = [p for p in peers if not p["fresh"]]
    if stale:
        detail += f"; {len(stale)} stale ({', '.join(p['host'] + ' ' + str(int(p['ageSeconds'] // 3600)) + ' h' for p in stale)})"
    reason = (
        "peers-unreadable"
        if "peers-unreadable" in refusals or "linked-folder" in refusals
        else "clock-ahead"
        if "clock-ahead" in refusals
        else "report-unreadable"
        if "report-unreadable" in refusals
        else "report-refused"
        if "report-refused" in refusals
        else "scan-truncated"
        if "scan-truncated" in refusals
        else "available"
        if fresh
        else "no-report"
    )
    scan_complete = scan_complete and not bool(refusals)
    return peers, {
        **_source(
            "agiw-peers",
            "AGIW peers",
            "live" if fresh else "recorded" if scan_complete and not peers else "unavailable",
            detail,
        ),
        "scanComplete": scan_complete,
        "observedAgeSeconds": 0,
        "reason": reason,
        "complete": not bool(refusals),
        "truncated": truncated,
        "refusals": refusals,
        "refusalHosts": refusal_hosts,
    }


def _fresh_mac_replaces_legacy(peers: list[dict[str, Any]], share_root: Path) -> bool:
    """Whether a fresh report already stands in for mac-status.json.

    With no configured name, any fresh macOS report does. Otherwise only the
    configured Mac's own report does, compared the same way as the machine row.
    """
    fresh = [peer for peer in peers if peer.get("platform") == "macos" and peer.get("fresh") is True]
    if not fresh:
        return False
    name, reason = configured_mac_identity(share_root)
    want = short_host(name) if reason == "configured" else None
    if want is None:
        return True
    return any(short_host(peer.get("host")) == want for peer in fresh)


def read_peers(share_root: Path, self_host: str, now: float) -> tuple[list[dict[str, Any]], dict[str, Any]]:
    """Every other AGIW instance that has published presence, newest first, plus the Mac's status file."""
    peers: list[dict[str, Any]] = []
    directory = peer_dir(share_root)
    refusals: dict[str, int] = {}
    refusal_hosts: dict[str, str] = {}

    def refused(reason: str, host: str | None = None) -> None:
        refusals[reason] = refusals.get(reason, 0) + 1
        if host:
            refusal_hosts[host.casefold()] = reason

    entries, scan_complete, truncated = _peer_report_entries(directory, refused)
    seen_hosts: set[str] = set()
    for entry in entries:
        try:
            value = read_json(Path(entry.path), PEER_MAX_BYTES)
            peer = _validate_peer(value, now)
            if peer is None:
                observed = _number(value.get("observedUnix")) if isinstance(value, dict) else None
                refused(
                    "clock-ahead" if observed is not None and observed > now + PEER_FUTURE_SKEW else "report-refused",
                    entry.name[:-5],
                )
        except OSError:
            refused("report-unreadable", entry.name[:-5])
            peer = None
        except (ValueError, TypeError, OverflowError, json.JSONDecodeError):
            refused("report-refused", entry.name[:-5])
            peer = None
        if peer is None:
            scan_complete = False
        if peer and entry.name[:-5].casefold() != peer["host"].casefold():
            refused("report-refused", entry.name[:-5])
            scan_complete = False
        # The file name must be the host it claims, and each host counts once (newest wins).
        if (
            peer
            and entry.name[:-5].lower() == peer["host"].lower()
            and peer["host"].lower() not in seen_hosts
            and peer["host"] != self_host
            and peer["host"] != host_id()
        ):
            seen_hosts.add(peer["host"].lower())
            peer["verified"] = False  # unsigned share report; authenticated peers arrive with the pairing protocol
            peers.append(peer)
    if not _fresh_mac_replaces_legacy(peers, share_root):
        legacy = _legacy_mac_status(share_root, now, on_refusal=refused)
        if legacy:
            # Show whichever report with this file's host label is newest. A fresh Mac here is another Mac.
            same = [
                peer
                for peer in peers
                if peer["host"].lower() == legacy["host"].lower()
                and not (peer["fresh"] and peer["platform"] == "macos")
            ]
            if all(legacy["ageSeconds"] <= peer["ageSeconds"] for peer in same):
                peers = [peer for peer in peers if peer not in same]
                peers.append(legacy)
    return _peer_presence_summary(peers, scan_complete, truncated, refused, refusals, refusal_hosts)


PEER_LINK_MAX_BYTES = 65536
PEER_LINK_MAX_ROWS = 32
PEER_LINK_STATES = ("available", "connecting", "connected", "stale", "offline")
PEER_LINK_UUID = __import__("re").compile(r"[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}\Z")


def peer_link_status_path() -> Path:
    """The local pairing service's fixed Windows path; no config-supplied path or service actions."""
    base = Path(os.environ.get("LOCALAPPDATA") or Path.home() / "AppData" / "Local")
    return base / "AGIW" / "peer-link" / "peers.json"


def _peer_link_opened_path(stream, path: Path) -> None:
    if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
        raise ValueError("not a regular file")
    if not IS_WINDOWS:
        return
    import msvcrt

    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    handle = msvcrt.get_osfhandle(stream.fileno())
    if _handle_is_reparse(kernel32, handle):
        raise ValueError("linked file refused")
    final_path = kernel32.GetFinalPathNameByHandleW
    final_path.argtypes = (ctypes.c_void_p, ctypes.c_wchar_p, ctypes.c_uint32, ctypes.c_uint32)
    final_path.restype = ctypes.c_uint32
    buffer = ctypes.create_unicode_buffer(32768)
    length = final_path(handle, buffer, len(buffer), 0)
    if not 0 < length < len(buffer):
        raise ValueError("opened path unavailable")
    actual = buffer.value
    if actual.startswith("\\\\?\\"):
        actual = actual[4:]
    if os.path.normcase(actual) != os.path.normcase(str(path)):
        raise ValueError("opened path redirected")


def _read_peer_link_file(path: Path) -> Any:
    if not path.is_absolute() or path.drive.startswith("\\\\"):
        raise ValueError("local absolute path required")
    for entry in (*path.parents, path):
        if is_link_or_junction(entry) and not _platform_directory_symlink(entry):
            raise ValueError("linked path refused")
    path = Path(os.path.realpath(path))
    if not stat.S_ISREG(path.stat().st_mode):
        raise ValueError("not a regular file")
    with path.open("rb") as stream:
        _peer_link_opened_path(stream, path)
        payload = stream.read(PEER_LINK_MAX_BYTES + 1)
    if len(payload) > PEER_LINK_MAX_BYTES:
        raise ValueError("oversized peer report")

    return loads_strict(payload.decode("utf-8-sig"))


def _peer_link_age(value: Any, now: float) -> float | None:
    if not isinstance(value, str):
        return None
    try:
        observed = dt.datetime.fromisoformat(value.replace("Z", "+00:00"))
        if observed.tzinfo is None:
            return None
        age = now - observed.timestamp()
        return age if math.isfinite(age) else None
    except (ValueError, OverflowError, OSError):
        return None


def _peer_link_status(value: Any, host: str, now: float) -> dict[str, Any] | None:
    if (
        host not in ("mac", "windows", "linux")
        or not isinstance(value, dict)
        or type(value.get("schemaVersion")) is not int
        or value["schemaVersion"] != 1
    ):
        return None
    kind = value.get("platform") if value.get("kind") == "agiw-peer" else value.get("host")
    age = _peer_link_age(value.get("observedAt"), now)
    models = value.get("models")
    if (
        kind != host
        or age is None
        or not -PEER_FUTURE_SKEW <= age <= 30
        or not isinstance(models, list)
        or len(models) > 32
    ):
        return None
    rows = []
    for model in models:
        if (
            not isinstance(model, dict)
            or not isinstance(model.get("id"), str)
            or not model["id"].strip()
            or not model["id"].isprintable()
            or model.get("loadedState") not in STATUS_LOADED_STATES
            or model.get("host") not in (None, host)
        ):
            return None
        row = {"id": model["id"][:256], "loadedState": model["loadedState"]}
        if model.get("activity") in ("idle", "busy", "generating", "unknown"):
            row["activity"] = model["activity"]
        rows.append(row)
    components = value.get("components")
    component_rows = []
    for item in components[:4] if isinstance(components, list) else []:
        if isinstance(item, dict) and item.get("id") in ("nisi", "jev"):
            row = {"id": item["id"]}
            for key in ("label", "state", "detail"):
                text = _string(item.get(key), 128)
                if text is not None:
                    row[key] = text
            component_rows.append(row)
    out = {"schemaVersion": 1, "host": host, "observedAt": value["observedAt"], "models": rows}
    if component_rows:
        out["components"] = component_rows
    return out


def read_peer_link(now: float, *, enabled: bool = False) -> tuple[list[dict[str, Any]], dict[str, Any] | None]:
    """Read the pairing service's report, never start it or independently assert authentication."""
    if enabled is not True:
        return [], None
    unknown = _source("peer-link", "Peer link", "unavailable", "Pairing service status unknown (invalid report)")
    try:
        if _number(now, low=0, high=sys.float_info.max) is None:
            return [], unknown
        doc = _read_peer_link_file(peer_link_status_path())
        identity = doc.get("self") if isinstance(doc, dict) else None
        if (
            not isinstance(doc, dict)
            or type(doc.get("schemaVersion")) is not int
            or doc["schemaVersion"] != 1
            or doc.get("protocol") != "agiw-peer/2"
            or not isinstance(doc.get("peers"), list)
            or not isinstance(identity, dict)
            or identity.get("host") != "windows"
            or not isinstance(identity.get("node"), str)
            or not PEER_LINK_UUID.fullmatch(identity["node"])
        ):
            return [], unknown
        age = _peer_link_age(doc.get("observedAt"), now)
        fresh = age is not None and -5 <= age <= 30
        omitted_rows = max(0, len(doc["peers"]) - PEER_LINK_MAX_ROWS)
        rows, seen = [], set()
        for item in doc["peers"][:PEER_LINK_MAX_ROWS]:
            if (
                not isinstance(item, dict)
                or not isinstance(item.get("node"), str)
                or not PEER_LINK_UUID.fullmatch(item["node"])
                or item["node"] == identity["node"]
            ):
                continue
            if item["node"] in seen:
                for row in rows:
                    if row["node"] == item["node"]:
                        row.update(name=None, host="unknown", paired=None, state="unknown", status=None)
                continue
            seen.add(item["node"])
            paired = item.get("paired") if isinstance(item.get("paired"), bool) else None
            host = item.get("host") if item.get("host") in ("mac", "windows", "linux") else "unknown"
            state = item.get("state") if fresh and item.get("state") in PEER_LINK_STATES else "unknown"
            status = None
            if state == "connected":
                status = _peer_link_status(item.get("status"), host, now) if paired is True else None
                if status is None:
                    state = "unknown"
            rows.append(
                {
                    "node": item["node"],
                    "name": _string(item.get("name"), 64),
                    "host": host,
                    "paired": paired,
                    "state": state,
                    "status": status,
                }
            )
        if not fresh:
            detail = (
                f"Pairing service report stale ({age:.1f} s); status unknown"
                if age is not None and age > 30
                else "Pairing service report clock unknown; status unknown"
            )
            source = _source("peer-link", "Peer link", "unavailable", detail)
        else:
            paired_count = sum(row["paired"] is True for row in rows)
            connected_count = sum(row["state"] == "connected" for row in rows)
            source = _source(
                "peer-link",
                "Peer link",
                "unavailable" if omitted_rows else "live",
                f"Pairing service reports {paired_count} paired, {connected_count} connected "
                "(local pairing service file; not independently verified)",
                round(max(0.0, age), 1),
            )
        if omitted_rows:
            source.update(truncated=True, complete=False, omittedRows=omitted_rows)
            source["detail"] += f"; counts among {len(rows)} retained peers; {omitted_rows} omitted"
        return rows, source
    except FileNotFoundError:
        return [], _source(
            "peer-link", "Peer link", "unavailable", "Pairing service status unavailable (no peers.json)"
        )
    except (OSError, ValueError, TypeError, RecursionError):
        return [], unknown
