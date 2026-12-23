"""Machine rows derived from lane and peer evidence."""

from __future__ import annotations

import datetime as dt
from importlib import import_module
from typing import Any

from .probes_common import _number, short_host
from .probes_lanes import LANE_UP, lanes_health
from .probes_peers import PEER_FRESH_SECONDS
from .probes_status import MACHINE_REASON_CODES

# ------------------------------------------------------------------- machines
# One row per machine (this PC, the Mac, the Linux node): up / down / unknown plus a named reason and how the evidence
# arrived. A missing, stale or unattributable report is unknown, never down; "down" comes only from a fresh report
# that says nothing is serving, and a share report is labelled share-reported (unsigned) rather than verified.
MACHINE_REASONS = {
    ("local", "ok"): ("up", "serving"),
    ("local", "degraded"): ("up", "partly-serving"),
    ("local", "down"): ("down", "no-lane-serving"),
    ("local", "unknown"): ("unknown", "lane-state-unknown"),
    ("peer", "ok"): ("up", "reported-serving"),
    ("peer", "degraded"): ("up", "reported-partly-serving"),
    ("peer", "down"): ("down", "reported-down"),
}
MACHINE_LABELS = {"windows": "PC", "macos": "Mac", "linux": "Linux"}

# This PC's own row is judged by the sample cadence (1 Hz) like the Mac's own row; a peer's report is judged by
# PEER_FRESH_SECONDS. Without a fresh sample the row's slot activity is not live, so it turns unknown.
LOCAL_ROW_FRESH_SECONDS = 3.0


def _machine_platform(platform: str) -> str:
    """The shared schema names the Mac "mac"; the share reports it as "macos" (peers[] keeps that word)."""
    return "mac" if platform == "macos" else platform


def _shared_row_fields(
    host: Any, reason: str, observed_unix: Any, loaded_count: Any, busy_count: Any, fresh: float = PEER_FRESH_SECONDS
) -> dict[str, Any]:
    """The shared-schema fields of one machines[] row. Counts stay null unless the PC knows them (callers pass None
    for a row that is not up); the PC reads no token rates for a machine, so those are null too."""
    complete = loaded_count is not None
    return {
        "host": host,
        "reasonCode": MACHINE_REASON_CODES.get(reason, "unavailable"),
        "observedAt": _iso_utc(observed_unix, millis=True),
        "freshForSeconds": fresh,
        "modelsComplete": complete,
        "busyCount": busy_count if complete else None,
        "promptTokensPerSecond": None,
        "generationTokensPerSecond": None,
    }


RELAYER_LABELS = {"mac": "Mac"}


def _iso_utc(unix: Any, *, millis: bool = False) -> str | None:
    value = _number(unix, low=0, high=4e9)
    if value is None:
        return None
    if millis:
        return import_module("machine_state").utc_iso_milliseconds(value)
    return dt.datetime.fromtimestamp(value, dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def _age_words(age: float) -> str:
    return f"{age:.0f} s" if age < 120 else f"{age / 60:.0f} min" if age < 7200 else f"{age / 3600:.1f} h"


def _peer_machine(record: dict[str, Any], platform: str, paired: list[dict[str, Any]] | None) -> dict[str, Any]:
    relayed = record.get("relayedBy")
    trust = "relayed" if relayed else "legacy-share" if record.get("source") == "mac-status.json" else "share-reported"
    age = record.get("ageSeconds")
    observed = record.get("observedUnix")
    health = record.get("health") if record.get("health") in ("ok", "degraded", "down") else "unknown"
    models = record.get("models") if isinstance(record.get("models"), list) else []
    # As everywhere else: a count only from a complete, non-empty list with every residency known.
    known = (
        record.get("modelsComplete") is True
        and bool(models)
        and all(isinstance(m, dict) and m.get("loadedState") in ("loaded", "inactive") for m in models)
    )
    how = (
        f"relayed by the {RELAYER_LABELS.get(relayed, relayed)} (unsigned share file, not verified)"
        if relayed
        else f"reported through SharedChami ({record.get('source')}; unsigned, not verified)"
    )
    if record.get("fresh") is True:
        state, reason = MACHINE_REASONS.get(("peer", health), ("unknown", "health-unknown"))
        detail = f"{MACHINE_LABELS.get(platform, platform)} {how}, observed {_age_words(age)} ago; health {health}"
        if health == "degraded" and not any(isinstance(m, dict) and m.get("loadedState") == "loaded" for m in models):
            state, reason = "unknown", "reported-service-unknown"
            detail += "; no model reported serving"
        if state == "up" and record.get("verified") is not True:
            state, reason = "unknown", "unverified-report"
            detail += "; machine health unverified"
    else:
        state, reason = "unknown", "stale"
        since = _iso_utc(observed)
        detail = (
            f"Not observed since {since} ({_age_words(age)}); state unknown"
            if since and isinstance(age, (int, float))
            else "Last report too old; state unknown"
        )
    # The paired link names only a host kind, so it can annotate the one Mac and the one Linux row, not other PCs.
    kind = {"macos": "mac", "linux": "linux"}.get(platform)
    link = next(
        (
            row
            for row in paired or []
            if isinstance(row, dict) and kind and row.get("host") == kind and row.get("paired") is True
        ),
        None,
    )
    loaded_count = sum(m["loadedState"] == "loaded" for m in models) if known and record.get("fresh") is True else None
    if state != "up":
        loaded_count = None  # as on the Mac: a down or unknown machine makes no count claim
    loaded = [m for m in models if isinstance(m, dict) and m.get("loadedState") == "loaded"]
    busy_count = (
        sum(m.get("activity") in ("busy", "generating") for m in loaded)
        if loaded_count is not None and all(m.get("activity") in ("idle", "busy", "generating") for m in loaded)
        else None
    )
    return {
        "id": record.get("host"),
        "name": record.get("host"),
        "platform": _machine_platform(platform),
        "label": MACHINE_LABELS.get(platform, platform),
        "role": "peer",
        "state": state,
        "reason": reason,
        "detail": detail,
        "trust": trust,
        "relayedBy": relayed,
        "source": record.get("source"),
        "ageSeconds": age if isinstance(age, (int, float)) else None,
        "observedUnix": observed,
        "health": health if record.get("fresh") is True else "unknown",
        "loadedCount": loaded_count,
        "version": record.get("version"),
        "handsOff": None,
        "peerLink": link.get("state") if link else None,
        **_shared_row_fields(record.get("host"), reason, observed, loaded_count, busy_count),
    }


def _missing_machine(platform: str, name: str | None, reason: str, detail: str) -> dict[str, Any]:
    row_id = short_host(name) or {"macos": "mac"}.get(platform, platform)
    return {
        "id": row_id,
        "name": name,
        "platform": _machine_platform(platform),
        "label": MACHINE_LABELS.get(platform, platform),
        "role": "peer",
        "state": "unknown",
        "reason": reason,
        "detail": detail,
        "trust": None,
        "relayedBy": None,
        "source": None,
        "ageSeconds": None,
        "observedUnix": None,
        "health": "unknown",
        "loadedCount": None,
        "version": None,
        "handsOff": None,
        "peerLink": None,
        **_shared_row_fields(row_id, reason, None, None, None),
    }


def _mac_report_groups(peers, want: str) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    named: list[dict[str, Any]] = []
    legacy: list[dict[str, Any]] = []
    for peer in peers or []:
        if not isinstance(peer, dict) or peer.get("platform") != "macos":
            continue
        if short_host(peer.get("host")) == want:
            named.append(peer)
        elif peer.get("source") == "mac-status.json":
            legacy.append(peer)
    return named, legacy


def _newest_report(reports: list[dict[str, Any]]) -> dict[str, Any] | None:
    return min(reports, key=lambda peer: peer.get("ageSeconds") or 0) if reports else None


def configured_mac_reports(peers, want: str) -> list[dict[str, Any]]:
    """Name-matched macOS reports, then mac-status.json.

    The legacy file's host label is the fixed word mac, not the hosts.json name.
    """
    named, legacy = _mac_report_groups(peers, want)
    return named + legacy


def chosen_mac_report(peers, want: str | None) -> dict[str, Any] | None:
    """The one report both Mac readers describe.

    A fresh name match wins, then a fresh legacy file. Otherwise the newest
    report is the last one, so the two readers do not cite different ages.
    """
    if not want:
        return None
    named, legacy = _mac_report_groups(peers, want)
    fresh_named = [peer for peer in named if peer.get("fresh") is True]
    if fresh_named:
        return _newest_report(fresh_named)
    fresh_legacy = [peer for peer in legacy if peer.get("fresh") is True]
    if fresh_legacy:
        return _newest_report(fresh_legacy)
    return _newest_report(named + legacy)


def machine_rows(
    *,
    host: str,
    sampled_at: Any,
    lanes: list[dict[str, Any]],
    hands: dict[str, Any] | None,
    version: str,
    peers: list[dict[str, Any]],
    mac_name: str | None,
    paired: list[dict[str, Any]] | None = None,
    peers_source: dict[str, Any] | None = None,
    mac_config_reason: str | None = None,
) -> list[dict[str, Any]]:
    """machines[]: this PC and the configured Mac, then any other PCs.

    Linux is retired. A share file that claims to be Linux stays in peers[] for
    diagnosis and does not become a machine row, so an unsigned relay cannot
    supply health, age or a loaded count.
    """
    health = lanes_health(lanes)
    state, reason = MACHINE_REASONS[("local", health)]
    statuses = [lane.get("status") for lane in lanes]
    serving = sum(status in LANE_UP for status in statuses)
    loaded_count = serving if lanes and serving == len(lanes) else None
    if state != "up":
        loaded_count = None
    # Busy lanes are counted only when every lane's slot activity is known.
    busy_count = (
        sum(status == "busy" for status in statuses)
        if lanes and all(status in ("idle", "busy") for status in statuses)
        else None
    )
    rows = [
        {
            "id": host,
            "name": host,
            "platform": "windows",
            "label": "This PC",
            "role": "this-machine",
            "state": state,
            "reason": reason,
            "detail": {
                "serving": "Every lane answers as declared",
                "partly-serving": f"{serving} of {len(lanes)} lanes answer as declared",
                "no-lane-serving": "No lane serves as declared (loading, identity mismatch or port held by PAIR)",
                "lane-state-unknown": "Lane state unknown (not configured, pending, stale or unreadable)",
            }[reason],
            "trust": "local",
            "relayedBy": None,
            "source": "local",
            "ageSeconds": 0.0,
            "observedUnix": _number(sampled_at, low=0),
            "health": health,
            # Residency is known only when every lane answered; otherwise a count would hide unknown lanes.
            "loadedCount": loaded_count,
            "version": version,
            "handsOff": hands.get("active") if isinstance(hands, dict) else None,
            "peerLink": None,
            **_shared_row_fields(
                host, reason, _number(sampled_at, low=0), loaded_count, busy_count, LOCAL_ROW_FRESH_SECONDS
            ),
        }
    ]
    records = sorted((p for p in peers or [] if isinstance(p, dict)), key=lambda p: p.get("ageSeconds") or 0)
    want = short_host(mac_name)
    if want is None:
        reason = "config-unreadable" if mac_config_reason == "config-unreadable" else "unconfigured"
        detail = (
            "Mac identity unknown; hosts.json unreadable or invalid"
            if reason == "config-unreadable"
            else "No Mac configured in llm-lab/mac-reach/hosts.json; Mac reports are not attributed"
        )
        rows.append(_missing_machine("macos", None, reason, detail))
    else:
        mac = chosen_mac_report(records, want)
        reason = (peers_source or {}).get("refusalHosts", {}).get(want) or (peers_source or {}).get(
            "reason", "no-report"
        )
        if reason not in ("clock-ahead", "report-refused", "peers-unreadable", "report-unreadable", "scan-truncated"):
            reason = "no-report"
        detail = (
            ((peers_source or {}).get("detail") or "Mac presence report could not be read")
            if reason != "no-report"
            else "No report from the configured Mac on SharedChami; state unknown"
        )
        if mac and mac.get("source") == "mac-status.json":
            # That file always says "mac"; the row keeps the configured Mac's own name.
            mac = {**mac, "host": want}
        rows.append(_peer_machine(mac, "macos", paired) if mac else _missing_machine("macos", mac_name, reason, detail))
    for record in records:
        if record.get("platform") == "windows" and short_host(record.get("host")) != short_host(host):
            rows.append(_peer_machine(record, "windows", paired))
    return rows
