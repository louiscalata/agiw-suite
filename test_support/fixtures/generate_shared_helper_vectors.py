#!/usr/bin/env python3
"""Regenerate language-neutral shared helper contract fixtures."""

import datetime as dt
import json
import math
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

TIMESTAMP_INPUTS = [
    ("none", {"type": "null"}),
    ("false", {"type": "bool", "value": False}),
    ("true", {"type": "bool", "value": True}),
    ("zero", {"type": "int", "value": "0"}),
    ("positive integer", {"type": "int", "value": "1"}),
    ("negative integer", {"type": "int", "value": "-1"}),
    ("negative fraction", {"type": "float", "value": "-1.5"}),
    ("negative submillisecond", {"type": "float", "value": "-0.000001"}),
    ("zero float", {"type": "float", "value": "0.0"}),
    ("submicrosecond", {"type": "float", "value": "0.0000001"}),
    ("microseconds", {"type": "float", "value": "0.123456"}),
    ("millisecond boundary", {"type": "float", "value": "1.999999"}),
    ("current-scale epoch", {"type": "float", "value": "1700000000.123456"}),
    ("huge integer", {"type": "int", "value": "1" + "0" * 400}),
    ("huge negative integer", {"type": "int", "value": "-" + "1" + "0" * 400}),
    ("huge float", {"type": "float", "value": "1e300"}),
    ("nan", {"type": "float", "value": "nan"}),
    ("positive infinity", {"type": "float", "value": "inf"}),
    ("negative infinity", {"type": "float", "value": "-inf"}),
    ("numeric string", {"type": "string", "value": "0"}),
    ("empty string", {"type": "string", "value": ""}),
    ("odd string", {"type": "string", "value": "2026-11-15T17:00:00Z\u0000?"}),
    ("numeric bytes", {"type": "bytes-hex", "value": "30"}),
    ("empty bytes", {"type": "bytes-hex", "value": ""}),
    ("naive datetime", {"type": "datetime", "value": "2026-11-15T17:00:00", "timezone": "naive"}),
    ("aware datetime", {"type": "datetime", "value": "2026-11-15T17:00:00+00:00", "timezone": "UTC"}),
    ("offset datetime", {"type": "datetime", "value": "2026-11-15T17:00:00-08:00", "timezone": "offset"}),
    ("integer subclass", {"type": "int-subclass", "value": "1"}),
    ("float subclass", {"type": "float-subclass", "value": "0.123456"}),
]

# These expected strings are calculated from epoch decomposition, rather than
# copied from either legacy implementation. They pin the rounding contract.
INDEPENDENT = {
    "zero": ("1970-01-01T00:00:00Z", "1970-01-01T00:00:00.000Z"),
    "positive integer": ("1970-01-01T00:00:01Z", "1970-01-01T00:00:01.000Z"),
    "negative integer": ("1969-12-31T23:59:59Z", "1969-12-31T23:59:59.000Z"),
    "negative submillisecond": ("1969-12-31T23:59:59.999999Z", "1969-12-31T23:59:59.999Z"),
    "microseconds": ("1970-01-01T00:00:00.123456Z", "1970-01-01T00:00:00.123Z"),
    "millisecond boundary": ("1970-01-01T00:00:01.999999Z", "1970-01-01T00:00:01.999Z"),
}

CONTRACT_IDS = (
    "datetime_format_matches_old_body_for_every_edge_input",
    "peer_format_matches_old_body_for_every_edge_input",
    "formats_keep_their_existing_differences",
    "peer_local_copy_and_shared_formatter_agree_for_every_edge_input",
    "peer_feed_uses_the_shared_formatter",
    "peer_link_keeps_its_local_formatter_and_stdlib_only_imports",
    "inference_wrapper_uses_shared_datetime_formatter",
    "private_keyword_arguments_remain_accepted",
    "lookup_layout_table_and_both_caller_anchors",
    "source_symlink_uses_resolved_caller_directory",
    "symlinked_jaryo_directory_is_returned_unresolved",
    "relative_empty_odd_and_invalid_source_values",
    "each_wrapper_passes_its_own_source_file",
)


def _decode(value):
    kind = value["type"]
    raw = value.get("value")
    if kind == "null":
        return None
    if kind == "bool":
        return raw
    if kind == "int":
        return int(raw)
    if kind == "int-subclass":
        return type("IntSubclass", (int,), {})(int(raw))
    if kind == "float":
        return float(raw)
    if kind == "float-subclass":
        return type("FloatSubclass", (float,), {})(float(raw))
    if kind == "string":
        return raw
    if kind == "bytes-hex":
        return bytes.fromhex(raw)
    if kind == "datetime":
        return dt.datetime.fromisoformat(raw)
    raise ValueError(f"unknown timestamp descriptor: {kind}")


def _error_code(value, error):
    if isinstance(value, float) and not math.isfinite(value):
        return "non_finite_timestamp"
    if isinstance(error, OSError):
        return "platform_timestamp_error"
    if isinstance(error, (OverflowError, ValueError)):
        return "out_of_range"
    if isinstance(error, TypeError):
        return "unsupported_input_type"
    raise error


def _outcome(function, value):
    try:
        return {"kind": "value", "value": function(value)}
    except (TypeError, ValueError, OverflowError, OSError) as error:
        return {"kind": "error", "code": _error_code(value, error)}


def _utc_iso(when):
    return dt.datetime.fromtimestamp(when, dt.timezone.utc).isoformat().replace("+00:00", "Z")


def _peer_iso(ts):
    return time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(ts)) + f".{int(ts % 1 * 1000):03d}Z"


def generate():
    cases = []
    for name, descriptor in TIMESTAMP_INPUTS:
        value = _decode(descriptor)
        expected = {"utc_iso": _outcome(_utc_iso, value), "peer_iso": _outcome(_peer_iso, value)}
        row = {"name": name, "input": descriptor, "expected": expected}
        if name in INDEPENDENT:
            utc, peer = INDEPENDENT[name]
            row["expected"] = {
                "utc_iso": {"kind": "value", "value": utc},
                "peer_iso": {"kind": "value", "value": peer},
            }
            row["independently_derived"] = True
        cases.append(row)
    timestamps = {
        "schema_version": 1,
        "description": "Timestamp formatter vectors use language-neutral typed inputs and outcomes.",
        "cases": cases,
    }
    contracts = {
        "schema_version": 1,
        "source": "test_shared_helpers.py",
        "contracts": [{"id": name, "test_method": name} for name in CONTRACT_IDS],
    }
    return timestamps, contracts


def render():
    timestamps, contracts = generate()
    return (
        json.dumps(timestamps, indent=2, ensure_ascii=False) + "\n",
        json.dumps(contracts, indent=2) + "\n",
    )


def main():
    timestamps, contracts = render()
    (ROOT / "test_support/fixtures/shared-helper-timestamps.json").write_text(timestamps, encoding="utf-8")
    (ROOT / "test_support/fixtures/shared-helper-frozen-contracts.json").write_text(contracts, encoding="utf-8")


if __name__ == "__main__":
    main()
