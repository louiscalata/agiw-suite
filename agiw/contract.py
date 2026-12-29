"""Adapt authenticated peer-link snapshots to machine_state.machine_summary rows (what the monitor reads).

HEALTH_WORDS below maps each producer's health words onto machine_state's vocabulary; tests_cli checks every
cell of it. Transport acceptance belongs to peer_link; health and freshness belong to machine_state. Neither
connection time nor receipt time is evidence of a new observation.
"""

from __future__ import annotations

import datetime as dt
import re
import time

import machine_state
import peer_link as pl

HEALTH_WORDS = {
    "mac_local": {"ok": {"health": "ok"}},
    "windows_observer": {
        "ok": {"health": "ok"},
        "degraded": {"health": "degraded"},
        "down": {"health": "down"},
        "unknown": {"reason": "unavailable"},
    },
    "peer_feed": {
        "ok": {"health": "ok"},
        "degraded": {"health": "degraded"},
        "down": {"health": "down"},
    },
    "linux_observer": {
        "up": {"health": "ok"},
        "down": {"health": "down"},
        "unknown": {"reason": "unavailable"},
    },
    "cli_peer_link": {
        "ok": {"health": "ok"},
        "degraded": {"health": "degraded"},
        "down": {"health": "down"},
        "unknown": {"reason": "unavailable"},
    },
}
# The machines AGIW expects; a paired Linux peer still gets its own row, but a missing one is not invented.
PLATFORMS = ("mac", "windows")
REMOTE_FRESH_SECONDS = 30.0
CONTRACT = "machine-state/1"  # the envelope's name for the row format; the help text and docs/cli.md use it too


def _text(value, fallback):
    return value if isinstance(value, str) and value else fallback


# Same rule as peer_feed.PEER_HOST and the Windows observer's reader (copied: peer_feed is not in the wheel).
# A peer chooses its reported host, so it is printed only when it looks like a host name.
_PEER_HOST = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,62}\Z")


def _host(value, fallback):
    return value if isinstance(value, str) and _PEER_HOST.fullmatch(value) else fallback


def producer_table(producer):
    if producer == "agiw-linux-observer":
        return "linux_observer"
    # buildinfo.producer() appends a version and optional build provenance.
    if isinstance(producer, str) and producer.startswith("agiw-win-observer "):
        return "windows_observer"
    return "cli_peer_link"


def _platform(document):
    return document.get("platform") if document.get("kind") == "agiw-peer" else document.get("host")


def _accepted(document):
    """Recheck the control input; leave observation age to the core.

    The peer link has already authenticated peer reports. Revalidating with a
    receipt clock here would discard their original freshness/skew evidence.
    """
    if not isinstance(document, dict) or "error" in document:
        return None
    try:
        return pl.validate_status(document, _platform(document))
    except (ValueError, TypeError, KeyError, OverflowError):
        return None


def _report(document):
    raw = document.get("models")
    models = []
    ids = pl.PublicIds()
    for model in raw if isinstance(raw, list) else []:
        if isinstance(model, dict):
            name = ids.project(model.get("id"), published=True)
            if name is not None:
                row = dict(model, id=name)
                if "servedModel" in row:
                    row["servedModel"] = pl.served_model(row["servedModel"])
                models.append(row)
    complete = (
        document.get("loadedListComplete") is True
        and isinstance(raw, list)
        and len(models) == len(raw)
        and all(model.get("loadedState") in ("loaded", "inactive") for model in models)
        and not ids.collision
        and (
            "modelsTotal" not in document
            or (type(document["modelsTotal"]) is int and document["modelsTotal"] == len(models))
        )
    )
    report = {
        "observedAt": document.get("observedAt"),
        "health": document.get("health"),
        "models": models,
        "modelsComplete": complete,
        "handsOff": document.get("handsOff"),
    }
    word = report["health"]
    table = HEALTH_WORDS[producer_table(document.get("producer"))]
    rule = table.get(word, {"reason": "schema_invalid"}) if isinstance(word, str) else {"reason": "schema_invalid"}
    if "health" in rule:
        report["health"] = rule["health"]
    return report, rule.get("reason")


def _row(node, name, platform, document, *, now, trust, reason=None):
    # Legacy status.host is a platform kind, not a machine identity.
    host = _host(document.get("host"), node) if document is not None and document.get("kind") == "agiw-peer" else node
    report = None
    if document is not None:
        report, reason = _report(document)
    # Signed peer-link status is polled every few seconds, so a remote report keeps a 30 s window;
    # the local row keeps its platform cadence (Mac 3 s).
    fresh = None if trust == "local" else REMOTE_FRESH_SECONDS
    row = machine_state.machine_summary(
        host, platform, report, now=now, trust=trust, reason=reason, fresh_seconds=fresh
    )
    row["id"] = node
    if isinstance(name, str) and name:
        row["label"] = name
    return row


def status_document(snapshot, *, now=None, full=False, local=None, protocol=pl.PROTOCOL, link_error=None):
    """Schema-2 CLI envelope. None means no usable local control snapshot.

    With no snapshot, link_error (timeout or read_error) means unreachable;
    without an error the local peer link is not running.

    No previous signed documents are retained by this adapter. In particular,
    a stale connection is unknown/not_connected rather than a stale report.
    """
    now = time.time() if now is None else now
    running = snapshot is not None
    snapshot = snapshot or {}
    me = snapshot.get("self") or local or {}
    kind = machine_state.platform_name(me.get("host"))
    node = _text(me.get("node"), kind or "local")
    identity = {"node": node, "name": _text(me.get("name"), node), "host": me.get("host")}
    documents = {}

    def accept(node_id, value):
        document = _accepted(value)
        if document is not None:
            try:
                documents[node_id] = pl.project_status(document)
            except ValueError:
                return None
        return document

    self_status = snapshot.get("selfStatus")
    local_doc = accept(node, self_status) if running else None
    local_reason = "unavailable"
    if isinstance(self_status, dict) and "error" in self_status and self_status.get("code") == "timeout":
        local_reason = "timeout"
    machines = [
        _row(
            node,
            me.get("name"),
            kind,
            local_doc,
            now=now,
            trust="local",
            reason=(link_error or local_reason) if local_doc is None else None,
        )
    ]
    seen_nodes = {node}
    for peer in snapshot.get("peers", []):
        if not peer.get("paired"):
            continue
        peer_node = _text(peer.get("node"), _text(peer.get("name"), "peer"))
        if peer_node in seen_nodes:
            continue
        seen_nodes.add(peer_node)
        document = accept(peer_node, peer.get("status")) if peer.get("state") == "connected" else None
        platform = _platform(document) if document is not None else peer.get("host")
        reason = None
        if document is None:
            if peer.get("state") == "connected":
                # Connected, but its signed status was missing or rejected.
                reason = "unavailable"
            elif ("lastHello" in peer and peer["lastHello"] is None) or peer.get("state") == "connecting":
                # Never heard, or hellos but never a status: nothing about it was ever observed.
                reason = "not_observed"
            else:
                # It answered or was heard before and went silent. This is exactly peer_feed's rule, so the
                # CLI and the monitor give the same word. A peer's last fetch error and the link's sticky
                # pollError are diagnostics; they never pick the reason.
                reason = "not_connected"
        machines.append(
            _row(peer_node, peer.get("name"), platform, document, now=now, trust="authenticated", reason=reason)
        )
    present = {row["platform"] for row in machines}
    for platform in PLATFORMS:
        if platform not in present:
            machines.append(machine_state.machine_summary(platform, platform, now=now))
    result = {
        "schemaVersion": 2,
        "contract": CONTRACT,
        "sampledAt": now,
        "observedAt": dt.datetime.fromtimestamp(now, dt.timezone.utc).isoformat(),
        "protocol": snapshot.get("protocol", protocol),
        "linkState": "running" if running else "unreachable" if link_error else "not_running",
        "self": identity,
        "machines": machines,
        "signed": True,
        "encrypted": False,
    }
    if full:
        result["documents"] = documents
    return result
