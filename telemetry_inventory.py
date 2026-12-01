"""LM Studio endpoint metadata and model inventory parsing."""

from __future__ import annotations

import os
import re
from typing import Any

from telemetry_records import _finite, _integer, _metadata_label, _text

_API_HOST = "127.0.0.1"
# LM Studio's port comes from AGIW_LMSTUDIO_API_PORT, else from `lms server status --json`,
# else 1234. A present but invalid setting is an error, not a reason to try another port.
_API_PORT = 1234
_API_PORT_ENV = "AGIW_LMSTUDIO_API_PORT"


_MODEL_ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9._:/+-]{0,159}\Z")


def _parse_lms_server_status(value: Any) -> dict[str, Any]:
    """`lms server status --json`: {"running": bool, "port": int}. The port is LM Studio's own
    configured server port; it is reported even when the server is stopped."""
    if not isinstance(value, dict):
        raise ValueError("lms server status is not an object")
    port, running = value.get("port"), value.get("running")
    if type(port) is not int or not 1 <= port <= 65535:
        raise ValueError("lms server status has no valid port")
    if running is not None and type(running) is not bool:
        raise ValueError("lms server status has an invalid running flag")
    return {"port": port, "running": running}


def _native_api_endpoint(lms_status: dict[str, Any] | None = None) -> dict[str, Any]:
    """Loopback native API endpoint: {host, port, portSource}. portSource is "env"
    (AGIW_LMSTUDIO_API_PORT), "lms" (LM Studio's own `lms server status`) or "default" (1234).
    No probing, scanning or fallback between them: a present but invalid setting raises
    ValueError rather than silently reading another port."""
    raw = os.environ.get(_API_PORT_ENV)
    if raw is not None:
        if not re.fullmatch(r"[1-9][0-9]{0,4}", raw) or int(raw) > 65535:
            raise ValueError(f"{_API_PORT_ENV} must be a decimal TCP port from 1 to 65535")
        return {"host": _API_HOST, "port": int(raw), "portSource": "env"}
    if isinstance(lms_status, dict) and type(lms_status.get("port")) is int:
        return {"host": _API_HOST, "port": lms_status["port"], "portSource": "lms"}
    return {"host": _API_HOST, "port": _API_PORT, "portSource": "default"}


def _lmstudio_route(port: int, lms_status: dict[str, Any] | None, listener: tuple | None) -> tuple[str, str]:
    """Route identity needs a fresh local listener owned by LM Studio."""
    if listener is None or listener[1] != "lmstudio":
        return "unknown", "local listener owner is unidentified; inventory identity cannot be told"
    own = lms_status.get("port") if isinstance(lms_status, dict) else None
    if listener[1] == "lmstudio" and port == own and lms_status.get("running") is True:
        return "direct", f"read directly from LM Studio's own port {own} (fresh lms server status and listener owner)"
    return (
        "unknown",
        "fresh lms server status and local listener ownership do not establish a running LM Studio endpoint",
    )


def _api_model_metadata(item: dict[str, Any]) -> dict[str, Any]:
    quantization = item.get("quantization")
    quantization = quantization if isinstance(quantization, dict) else {}
    capabilities = item.get("capabilities")
    capabilities = capabilities if isinstance(capabilities, dict) else {}
    reasoning = capabilities.get("reasoning")
    options: list[str] | None = None
    if isinstance(reasoning, dict) and isinstance(reasoning.get("allowed_options"), list):
        options = [
            label for raw in reasoning["allowed_options"][:16] if (label := _metadata_label(raw, 32)) is not None
        ]
    instances = item.get("loaded_instances")
    loaded_instances: list[dict[str, Any]] | None = None
    if isinstance(instances, list):
        loaded_instances = []
        for raw in instances[:16]:
            if not isinstance(raw, dict):
                continue
            instance_id = _text(raw.get("id")) or _text(raw.get("identifier"))
            if not instance_id or not _MODEL_ID.fullmatch(instance_id):
                continue
            config = raw.get("config")
            config = config if isinstance(config, dict) else {}
            loaded_instances.append(
                {
                    "id": instance_id,
                    "context": _integer(config.get("context_length"), 1),
                    "parallel": _integer(config.get("parallel"), 1, 10000),
                    "remainingTtlSeconds": _integer(raw.get("remaining_ttl_seconds")),
                }
            )
    instance_count = (
        len(instances)
        if isinstance(instances, list)
        and len(instances) <= 16
        and loaded_instances is not None
        and len(loaded_instances) == len(instances)
        and len({row["id"] for row in loaded_instances}) == len(instances)
        else None
    )
    return {
        "type": _metadata_label(item.get("type")),
        "publisher": _metadata_label(item.get("publisher")),
        "architecture": _metadata_label(item.get("architecture")),
        "quantization": _metadata_label(quantization.get("name")),
        "bitsPerWeight": _integer(quantization.get("bits_per_weight"), 1, 128),
        "parameters": _metadata_label(item.get("params_string")),
        "format": _metadata_label(item.get("format")),
        "capabilities": {
            "vision": capabilities.get("vision") if type(capabilities.get("vision")) is bool else None,
            "toolUse": (
                capabilities.get("trained_for_tool_use")
                if type(capabilities.get("trained_for_tool_use")) is bool
                else None
            ),
            "reasoning": (True if isinstance(reasoning, dict) else reasoning if type(reasoning) is bool else None),
            "reasoningOptions": options,
        },
        "loadedInstances": loaded_instances,
        "loadedInstanceCount": instance_count,
    }


def _model_row(
    model_id: str,
    name: str,
    *,
    state: str,
    loaded: bool | None,
    source: str,
    age: float | None,
    raw: dict[str, Any] | None = None,
) -> dict[str, Any]:
    raw = raw or {}
    # Only exact status strings documented/observed by LM Studio are actionable.
    raw_status = raw.get("status")
    if raw_status == "generating":
        state = "generating"
    elif raw_status in ("busy", "processingPrompt"):
        # LM Studio reports this exact phase while evaluating the prompt,
        # before it transitions to generating output tokens.
        state = "busy"
    elif raw_status == "idle":
        state = "idle"
    elif raw_status is not None:
        state = "loaded" if loaded is True else "unknown"
    queued = _integer(raw.get("queued"))
    return {
        "id": model_id,
        "name": name,
        "host": "mac",
        "state": state,
        "loaded": loaded,
        "queued": queued,
        "parallel": _integer(raw.get("parallel"), 1, 10000),
        "context": _integer(raw.get("contextLength"), 1),
        "sizeBytes": _integer(raw.get("sizeBytes"), 1),
        "source": source,
        "ageSeconds": age,
        "role": None,
        "metadata": None,
        "modelKey": None,
        "loadedInstanceIds": None,
        "instanceId": None,
    }


class _IncompleteInventoryError(ValueError):
    pass


def _parse_api(payload: dict[str, Any], now: float) -> list[dict[str, Any]]:
    entries = payload.get("models")
    if not isinstance(entries, list):
        raise ValueError("model list missing")
    if len(entries) > 256:
        raise _IncompleteInventoryError(
            "Local inventory incomplete: model list exceeds 256 entries; this source cannot establish the loaded count"
        )
    rows = []
    seen = set()
    for item in entries:
        if not isinstance(item, dict):
            raise _IncompleteInventoryError(
                "Local inventory incomplete: invalid model row; this source cannot establish the loaded count"
            )
        candidate = _text(item.get("key")) or _text(item.get("id"))
        if not candidate or not _MODEL_ID.fullmatch(candidate) or candidate in seen:
            raise _IncompleteInventoryError(
                "Local inventory incomplete: invalid or duplicate model identifier; this source cannot establish the loaded count"
            )
        seen.add(candidate)
        model_id = candidate
        name = _metadata_label(item.get("display_name")) or model_id
        instances = item.get("loaded_instances")
        loaded = bool(instances) if isinstance(instances, list) else None
        # API v1 is inventory evidence, not evidence that generation is happening.
        row = _model_row(
            model_id,
            name,
            state=("loaded" if loaded is True else "unloaded" if loaded is False else "unknown"),
            loaded=loaded,
            source="lmstudio-api",
            age=0.0,
            raw={"contextLength": item.get("max_context_length"), "sizeBytes": item.get("size_bytes")},
        )
        row["metadata"] = _api_model_metadata(item)
        key = _text(item.get("key"))
        row["modelKey"] = key if key and _MODEL_ID.fullmatch(key) else None
        instances_detail = row["metadata"]["loadedInstances"]
        raw_instances = item.get("loaded_instances")
        row["loadedInstanceIds"] = (
            [instance["id"] for instance in instances_detail]
            if (
                isinstance(raw_instances, list)
                and len(raw_instances) <= 16
                and instances_detail is not None
                and len(instances_detail) == len(raw_instances)
                and len({instance["id"] for instance in instances_detail}) == len(raw_instances)
            )
            else None
        )
        # A catalog row is not a runtime-instance count. Until the CLI accounts
        # for each alias, multiple or unprojectable instances forbid an exact total.
        row["inventoryComplete"] = row["loadedInstanceIds"] is not None and len(row["loadedInstanceIds"]) <= 1
        if loaded is True and not instances_detail:
            row.update(loaded=None, state="unknown")
        rows.append(row)
    return rows


def _parse_lms(payload: dict[str, Any], now: float) -> list[dict[str, Any]]:
    entries = payload.get("models")
    if not isinstance(entries, list):
        raise ValueError("model list missing")
    if len(entries) > 256:
        raise _IncompleteInventoryError(
            "Local inventory incomplete: model list exceeds 256 entries; this source cannot establish the loaded count"
        )
    rows = []
    seen = set()
    for item in entries:
        if not isinstance(item, dict):
            raise _IncompleteInventoryError(
                "Local inventory incomplete: invalid model row; this source cannot establish the loaded count"
            )
        candidate = (
            _text(item.get("identifier"))
            or _text(item.get("modelKey"))
            or _text(item.get("key"))
            or _text(item.get("id"))
        )
        if not candidate or not _MODEL_ID.fullmatch(candidate) or candidate in seen:
            raise _IncompleteInventoryError(
                "Local inventory incomplete: invalid or duplicate model identifier; this source cannot establish the loaded count"
            )
        seen.add(candidate)
        model_id = candidate
        name = _metadata_label(item.get("displayName")) or model_id
        # Restrict generation claims to exact reported values. Unknown enums stay unknown.
        raw = {key: item.get(key) for key in ("status", "queued", "parallel", "contextLength", "sizeBytes")}
        raw["max_context_length"] = item.get("max_context_length")
        row = _model_row(model_id, name, state="loaded", loaded=True, source="lms-ps", age=0.0, raw=raw)
        key = _text(item.get("modelKey")) or _text(item.get("key"))
        row["modelKey"] = key if key and _MODEL_ID.fullmatch(key) else None
        identifier = _text(item.get("identifier"))
        row["instanceId"] = identifier if identifier and _MODEL_ID.fullmatch(identifier) else None
        rows.append(row)
    return rows


def _merge_cli_rows(
    models_by_id: dict[str, dict[str, Any]], cli_rows: list[dict[str, Any]], *, isolate_collisions: bool = False
) -> list[dict[str, Any]]:
    api_by_id = {row["id"]: row for row in models_by_id.values() if row.get("source") == "lmstudio-api"}
    api_by_key = {row["modelKey"]: row for row in api_by_id.values() if row.get("modelKey")}
    api_by_instance = {}
    for api in api_by_id.values():
        for instance in api.get("loadedInstanceIds") or []:
            # Only an unambiguous instance ID can supply a missing CLI model key.
            api_by_instance[instance] = api if instance not in api_by_instance else None
    # Validate all collisions before mutating any row. Inventing a replacement ID
    # would break model_control's exact model-key/instance-ID confirmation contract.
    for row in cli_rows:
        same_id = models_by_id.get(row["id"])
        if (
            not isolate_collisions
            and same_id
            and row.get("modelKey") is not None
            and same_id.get("modelKey") != row["modelKey"]
        ):
            raise _IncompleteInventoryError(
                "Local inventory incomplete: instance identifier conflicts with another model key; "
                "this source cannot establish the loaded count"
            )
    collisions = []
    for row in cli_rows[:256]:
        previous = (
            api_by_key.get(row["modelKey"]) if row["modelKey"] is not None else api_by_instance.get(row["instanceId"])
        )
        coincident = api_by_id.get(row["id"])
        if previous is None and coincident and row["modelKey"] in (None, coincident["modelKey"], coincident["id"]):
            previous = coincident
        if previous:
            if row["context"] is None:
                row["context"] = previous["context"]
            if row["sizeBytes"] is None:
                row["sizeBytes"] = previous["sizeBytes"]
            if row["metadata"] is None:
                row["metadata"] = previous["metadata"]
                if not (_finite(previous.get("ageSeconds")) and 0 <= previous["ageSeconds"] <= 3):
                    row["metadata"] = {**(row["metadata"] or {}), "loadedInstances": None, "loadedInstanceCount": None}
            if row["name"] == row["id"]:
                row["name"] = previous["name"]
            if row["modelKey"] is None:
                row["modelKey"] = previous["modelKey"] or previous["id"]
            # Only the same-ID row may inherit the API's complete instance list.
            if (
                row["loadedInstanceIds"] is None
                and row["id"] == previous["id"]
                and _finite(previous.get("ageSeconds"))
                and 0 <= previous["ageSeconds"] <= 3
            ):
                row["loadedInstanceIds"] = previous["loadedInstanceIds"]
        if coincident and row["modelKey"] != (coincident["modelKey"] or coincident["id"]):
            # Inventory keys and instance IDs are separate namespaces. Preserve the
            # inventory and keep this activity out of flat UI/control row identities.
            collisions.append(
                {
                    key: row[key]
                    for key in (
                        "id",
                        "host",
                        "modelKey",
                        "instanceId",
                        "loadedInstanceIds",
                        "loaded",
                        "state",
                        "source",
                        "ageSeconds",
                    )
                }
            )
            continue
        models_by_id[row["id"]] = row
    for row in models_by_id.values():
        if row.get("source") != "lmstudio-api":
            continue
        instances = row.get("loadedInstanceIds")
        matching = {
            cli["id"]
            for cli in cli_rows
            if cli.get("modelKey") == row.get("modelKey") and cli.get("instanceId") == cli["id"]
        }
        # Keep API confirmation for model_control, but do not count its catalog
        # row as another loaded instance once all instances have CLI evidence.
        if (
            row.get("modelKey")
            and isinstance(instances, list)
            and instances
            and set(instances) == matching
            and not any(c["id"] in matching for c in collisions)
        ):
            row["representedByInstances"] = True
        elif matching and not any(c["id"] in matching for c in collisions):
            row["inventoryComplete"] = False
    # A same-ID CLI row can replace the catalog itself. Preserve contradictory
    # instance evidence in that case too; otherwise the missing aliases vanish.
    for catalog in api_by_key.values():
        matching = {row["id"] for row in cli_rows if row.get("modelKey") == catalog["modelKey"]}
        instances = catalog.get("loadedInstanceIds")
        if catalog.get("loaded") is True and matching and (instances is None or set(instances) != matching):
            for row in cli_rows:
                if row.get("modelKey") == catalog["modelKey"]:
                    row["inventoryComplete"] = False
    return collisions


def _flag_oversized_inventory(sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> None:
    if len(models_by_id) > 256:
        # A complete source can still overflow the projection after API/CLI merging.
        for source in sources:
            if source["id"] in ("lmstudio-api", "lms-ps"):
                source.update(
                    state="error",
                    ageSeconds=None,
                    modelsComplete=False,
                    detail="Local combined inventory incomplete: model list exceeds 256 entries; this source cannot establish the loaded count",
                )


def _inventory_complete(sources: list[dict[str, Any]], models_by_id: dict[str, dict[str, Any]]) -> bool:
    # Independent complete inputs may exceed the shared display/publication budget.
    # Carry that loss through every consumer, including presence and history counts.
    models_complete = len(models_by_id) <= 256
    if not models_complete:
        for source in sources:
            if source["id"] in ("lmstudio-api", "lms-ps") and source["state"] == "live":
                source.update(modelsComplete=False, detail="Combined model inventory truncated; counts unknown")
    return any(
        source.get("state") == "live"
        and (source["id"] == "lms-ps" or source["id"] == "lmstudio-api" and source.get("route") == "direct")
        for source in sources
    ) and all(
        type(row.get("loaded")) is bool and row.get("inventoryComplete") is not False
        for row in models_by_id.values()
        if not row.get("representedByInstances")
    )
