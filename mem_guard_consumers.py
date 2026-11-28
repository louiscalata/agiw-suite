"""Process consumer grouping and model-aware memory suggestions."""

from __future__ import annotations

from typing import TYPE_CHECKING, Any, Iterable, Optional

if TYPE_CHECKING:
    import mem_guard as _guard

GROUP_LABELS = {
    "ios-simulator": "iOS Simulators",
    "llm-server": "Local LLM server",
    "codex": "Codex",
    "claude": "Claude",
    "browser": "Browsers",
}
_LLM_TOKENS = ("lm studio", "lmstudio", "bionic", "llama", "mlx")
_BROWSER_TOKENS = ("safari", "webkit", "chrome", "firefox")


def group_of(comm: str) -> str:
    _browser_tokens = _guard._BROWSER_TOKENS
    _llm_tokens = _guard._LLM_TOKENS

    low = comm.lower()
    base = low.rsplit("/", 1)[-1]
    if "/coresimulator/" in low:
        return "ios-simulator"
    if base == "lms" or any(token in low for token in _llm_tokens):
        return "llm-server"
    if "codex" in low:
        return "codex"
    if "claude" in low:
        return "claude"
    if any(token in low for token in _browser_tokens):
        return "browser"
    return "other"


def _weight(row: dict) -> int:
    return max(row.get("residentBytes") or 0, row.get("loadedModelBytes") or 0, row.get("gpuAllocBytes") or 0)


def _loaded_model_ids(models: Optional[Iterable[dict]]) -> list[str]:
    _clean_text = _guard._clean_text

    ids = []
    for model in models or []:
        if (
            isinstance(model, dict)
            and model.get("loaded") is True
            and not model.get("representedByInstances")
            and model.get("host", "mac") == "mac"
        ):
            name = _clean_text(model.get("id"), 120)
            if name:
                ids.append(name)
    return ids[:8]


def _loaded_mac_models(models: Iterable[dict]) -> tuple[int, Optional[int]]:
    """(count, total sizeBytes) of the loaded Mac models. The total is None when any of them has no
    valid size: LM Studio inventory file sizes, never a measured amount of memory."""
    _bytes_or_none = _guard._bytes_or_none

    count, total = 0, 0
    for model in models or []:
        if (
            isinstance(model, dict)
            and model.get("loaded") is True
            and not model.get("representedByInstances")
            and model.get("host", "mac") == "mac"
        ):
            count += 1
            size = _bytes_or_none(model.get("sizeBytes"))
            total = total + size if total is not None and size else None
    return count, total


def group_consumers(
    rows: list[tuple[int, int, str]],
    *,
    models: Optional[list] = None,
    simulators: Optional[list[str]] = None,
    gpu_alloc_bytes: Optional[int] = None,
    top_other: int = 3,
) -> list[dict]:
    """Processes grouped into named consumers, largest first. residentBytes is approximate:
    shared pages are counted once per process."""
    _group_rows = _guard._group_rows
    decorate_consumers = _guard.decorate_consumers

    return decorate_consumers(
        _group_rows(rows, top_other), models=models, simulators=simulators, gpu_alloc_bytes=gpu_alloc_bytes
    )


def decorate_consumers(
    base: list[dict],
    *,
    models: Optional[list] = None,
    simulators: Optional[list[str]] = None,
    gpu_alloc_bytes: Optional[int] = None,
) -> list[dict]:
    """Grouped rows (from _group_rows, never modified) plus simulator names and loaded models,
    largest first. Cheap: it touches only the few group rows.

    The LLM server row: with a model list (the observer path, `models is not None`) it carries
    loadedModelCount and, when any model is loaded, loadedModelBytes (the inventory file sizes of
    the loaded Mac models; None when one of them has no valid size). It never carries the GPU
    allocation there: IOGPU's allocated figure counts every app on the Mac, not the server. Without
    a model list (the CLI and the hook) it keeps that Mac-wide allocation as gpuAllocBytes, which
    describe_consumer labels as the whole Mac's."""
    _bytes_or_none = _guard._bytes_or_none
    _loaded_mac_models = _guard._loaded_mac_models
    _loaded_model_ids = _guard._loaded_model_ids
    _weight = _guard._weight

    out = []
    for source in base:
        row = dict(source)
        if row["group"] == "ios-simulator" and simulators:
            row["devices"] = list(simulators)
            row["label"] = f"iOS Simulators ({', '.join(simulators[:3])})"[:80]
        elif row["group"] == "llm-server":
            loaded = _loaded_model_ids(models)
            if loaded:
                row["models"] = loaded
            if models is not None:
                count, total = _loaded_mac_models(models)
                row["loadedModelCount"] = count
                if count:
                    row["loadedModelBytes"] = total
            elif _bytes_or_none(gpu_alloc_bytes):
                row["gpuAllocBytes"] = gpu_alloc_bytes
        out.append(row)
    return sorted(out, key=_weight, reverse=True)


def _group_rows(rows: list[tuple[int, int, str]], top_other: int = 3) -> list[dict]:
    group_labels = _guard.GROUP_LABELS
    _clean_text = _guard._clean_text
    _weight = _guard._weight
    group_of = _guard.group_of

    groups: dict[str, dict] = {}
    others: dict[str, dict] = {}
    for _pid, rss, comm in rows:
        group = group_of(comm)
        if group == "other":
            name = _clean_text(comm.rsplit("/", 1)[-1], 60) or "unknown"
            row = others.setdefault(name, {"group": "other", "label": name, "residentBytes": 0, "processCount": 0})
        else:
            row = groups.setdefault(
                group, {"group": group, "label": group_labels[group], "residentBytes": 0, "processCount": 0}
            )
        row["residentBytes"] += rss
        row["processCount"] += 1
    top = sorted(others.values(), key=lambda r: r["residentBytes"], reverse=True)[: max(0, top_other)]
    return sorted(list(groups.values()) + top, key=_weight, reverse=True)


def describe_consumer(row: dict) -> str:
    _bytes_or_none = _guard._bytes_or_none
    _int_in = _guard._int_in
    gb = _guard.gb

    text = f"{row.get('label')} about {gb(row.get('residentBytes'))}"
    count = _int_in(row.get("loadedModelCount"), 1, 1 << 16)
    if count:
        size = _bytes_or_none(row.get("loadedModelBytes"))
        models = f"{count} loaded model{'s' if count != 1 else ''}"
        text += f" ({models}, {gb(size)} file size)" if size is not None else f" ({models}, size unknown)"
    if row.get("gpuAllocBytes"):
        text += f" (+ Mac GPU allocation {gb(row['gpuAllocBytes'])}, all apps)"
    return text


_ROUTE_ROLES = {"author": "Nisi author", "reviewer": "Nisi reviewer"}
_ROUTE_LIVE_TAG = " (a Nisi route is running: unloading can stop it)"
_ROUTE_STOP = "Mac edit routes stop until it is reloaded"
_ROUTE_SWITCH = "Mac edit routes switch to another loaded model"


def _route_roles(route_pair: Any) -> dict[str, str]:
    """{casefolded model id: 'author' | 'reviewer'} from a route_pair mapping; anything else is dropped."""
    route_role_labels = _guard._ROUTE_ROLES
    _clean_text = _guard._clean_text

    roles: dict[str, str] = {}
    if isinstance(route_pair, dict):
        for name, role in route_pair.items():
            key = _clean_text(name, 120).casefold()
            if key and isinstance(role, str) and role in route_role_labels:
                roles[key] = role
    return roles


def _route_candidates(models: Optional[Iterable[dict]]) -> set[str]:
    """Ids of the loaded, non-embedding Mac models: the set telemetry._route_components (which
    mirrors the router) picks the Nisi edit pair from. Edit routes stay 'ready' while two of them
    are loaded; with a third, unloading one of the pair makes the router pick a new pair instead."""
    ids: set[str] = set()
    for model in models or []:
        if (
            isinstance(model, dict)
            and model.get("loaded") is True
            and not model.get("representedByInstances")
            and model.get("host", "mac") == "mac"
        ):
            model_id = model.get("modelKey") or model.get("id")
            if "embed" not in str(model_id).lower():
                ids.add(str(model_id))
    return ids


def suggestions(
    consumers: Optional[list],
    models: Optional[list] = None,
    paused_count: int = 0,
    *,
    route_pair: Optional[dict] = None,
    route_live: bool = False,
) -> list[str]:
    """Text only, never executed. Untagged tips come first, ordered by the size of what each would
    free: the iOS Simulators and idle Mac models outside the Nisi pair. Then the pair's own idle
    models (route_pair maps a model id to 'author' or 'reviewer'; ids match exactly, ignoring case),
    by size, each tagged with its role and what unloading it does to the Mac edit routes: they stop
    until it is reloaded only when fewer than two other loaded non-embedding Mac models would remain
    (the pair are the only two); otherwise the router picks a new pair from those, so the routes
    switch to another loaded model. While a Nisi route is running (route_live), every loaded-model
    tip instead says that unloading can stop it, and those tips come last. The paused-jobs note is
    always last. With no route context the output is the plain size order (the CLI, the hook and
    check())."""
    _route_live_tag = _guard._ROUTE_LIVE_TAG
    route_role_labels = _guard._ROUTE_ROLES
    _route_stop = _guard._ROUTE_STOP
    _route_switch = _guard._ROUTE_SWITCH
    _bytes_or_none = _guard._bytes_or_none
    _clean_text = _guard._clean_text
    _route_candidates = _guard._route_candidates
    _route_roles = _guard._route_roles
    _weight = _guard._weight

    roles = _route_roles(route_pair)
    untagged: list[tuple[int, str]] = []
    tagged: list[tuple[int, str]] = []
    for row in consumers or []:
        if row.get("group") == "ios-simulator":
            untagged.append((_weight(row), "Shut down unused iOS Simulators (`xcrun simctl shutdown all`)"))
    for model in models or []:
        if (
            isinstance(model, dict)
            and model.get("loaded") is True
            and not model.get("representedByInstances")
            and model.get("host", "mac") == "mac"
            and model.get("state") == "idle"
        ):
            name = _clean_text(model.get("id"), 120)
            if name:
                size = _bytes_or_none(model.get("sizeBytes")) or 0
                text = f"Unload idle model {name} from the monitor"
                role = roles.get(name.casefold())
                if route_live:
                    tagged.append((size, text + _route_live_tag))
                elif role:
                    remaining = _route_candidates(other for other in models or [] if other is not model)
                    effect = _route_switch if len(remaining) >= 2 else _route_stop
                    tagged.append((size, f"{text} ({route_role_labels[role]}: {effect})"))
                else:
                    untagged.append((size, text))
    untagged.sort(key=lambda item: item[0], reverse=True)
    tagged.sort(key=lambda item: item[0], reverse=True)
    tips = [text for _size, text in untagged + tagged]
    if paused_count:
        tips.append(f"{paused_count} background job{'s' if paused_count != 1 else ''} paused")
    return tips
