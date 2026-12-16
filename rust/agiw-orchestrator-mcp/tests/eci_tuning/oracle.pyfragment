import builtins
import contextlib
import io
import json
import os
import sys
from datetime import datetime
from itertools import groupby
from pathlib import Path
from unittest.mock import patch

if sys.implementation.name != "cpython" or sys.version_info[:3] != (3, 13, 18):
    sys.exit(f"Expected CPython 3.13.18, got {sys.implementation.name} {sys.version.split()[0]} at {sys.executable}")
sys.path.insert(0, sys.argv[1])
sys.argv = ["eci_tuning.py"]
import eci_tuning as e
import test_eci_tuning_correctness as fixtures

class Frozen(datetime):
    @classmethod
    def now(cls, tz=None):
        return cls(2026, 12, 16, 12, 0, 0, 123456, tzinfo=tz)

e.datetime = Frozen
e.CATALOG = Path.cwd() / e.CATALOG.name
e.DEFAULT_POLICY = Path.cwd() / e.DEFAULT_POLICY.name
print(os.environ["PYTHONHASHSEED"], flush=True)

def component_keys(name, value):
    if name == "normalize_run":
        runs = [value]
    elif name in ("ingest", "_read_dataset"):
        runs = value["runs"]
    else:
        if name == "_configured_view":
            value = value[0]
        assert name in ("rank", "status", "_configured_view")
        rankings = value if name == "rank" else value["rankings"]
        runs = list(value.get("pending", []))
        for label in e.CLASSES:
            section = rankings[label]
            runs.extend(section["eci"])
            groups = section["components"]
            section["components"] = {
                key: groups[key]
                for _, keys in groupby(groups, lambda k: groups[k][0]["run_id"])
                for key in sorted(keys, key=lambda k: json.loads(k)[0])
            }
    for run in runs:
        run["components"] = dict(sorted(run["components"].items()))

def component_reply(name, args, result):
    assert result[0] == "ok"
    if name == "main":
        command = args[0][0]
        code, written = result[1]
        assert code == 0
        output = result[2] if written is None else written
        document = json.loads(output)
        assert json.dumps(document, indent=2, allow_nan=False) + "\n" == output
        component_keys(command, document)
        assert document == json.loads(output)
        ordered = json.dumps(document, indent=2, allow_nan=False) + "\n"
        if written is None:
            result[2] = ordered
        else:
            result[1][1] = ordered
    else:
        component_keys(name, result[1])

def invoke(name, args):
    if name == "rank_normalized":
        return e.rank({"runs": [e.normalize_run(row) for row in args], "items": []})
    if name == "interpreter":
        return f"{sys.implementation.name} {sys.version.split()[0]}"
    if name == "codepoint":
        return ord(getattr(e, args[0])(args[1]))
    if name == "fixture":
        key = args[0]
        if key in ("left", "right"):
            return fixtures.comparable_run(key)
        if key in ("left_items", "right_items"):
            return fixtures.observations(key.split("_")[0])
        if key == "item":
            return fixtures.observations("left")[0]
        if key == "cross_class":
            return dict(schema_version=1, runs=[fixtures.comparable_run(), dict(fixtures.comparable_run("right"), comparability_class="pipeline_configured")], items=[], ingested_at="2026-01-01T00:00:00Z")
        if key == "rejected":
            from test_eci_tuning_rejected import entry
            return [entry(i) for i in range(37)]
        if key == "proposed":
            proposed = e.recommend({})
            for route in proposed["routes"].values():
                route.update(model="fixture", run_id="source-run", status="PROVISIONAL", basis="Fixture comparison evidence")
            return proposed
        if key == "fast":
            from test_eci_fast_check import datasets, run, rehash
            from test_eci_fast_check_legacy import FROZEN_V1
            from copy import deepcopy
            clean = run(datasets(6))
            bound = run(datasets(6), baseline=clean)
            forged = deepcopy(bound)
            forged["baseline"]["outcomes_sha256"] = "0" * 64
            rehash(forged)
            broken = deepcopy(FROZEN_V1)
            broken["benchmarks"][0]["unknown_finish"] = 0
            rehash(broken)
            oversized = deepcopy(clean)
            oversized["alpha"] = "0." + "1" * 4301
            rehash(oversized)
            unresolved = deepcopy(bound)
            unresolved["baseline"]["record"] = None
            rehash(unresolved)
            unverified = deepcopy(unresolved)
            unverified["comparison"] = e.fast.comparisons(unverified, unverified["baseline"], unverified["alpha"])
            rehash(unverified)
            return [FROZEN_V1, broken, clean, bound, forged, oversized, unresolved, unverified]
        raise AssertionError(key)
    if name.startswith("_") or name == "status":
        return dataset_call(name, args)
    if name == "rejection_reason":
        cls, message, fast = args
        kind = e.fast.ValidationError if fast else e.ValidationError if cls == "ValidationError" else getattr(builtins, cls)
        return e.rejection_reason(kind(message))
    if name == "policy_path":
        with patch.dict(os.environ):
            if len(args) > 1:
                del os.environ["HOME"]
            if args[0] is None:
                del os.environ["AGIW_ECI_TUNING_CONFIG"]
            else:
                os.environ["AGIW_ECI_TUNING_CONFIG"] = args[0]
            return str(e.policy_path())
    if name == "apply_policy":
        target = Path(args[1])
        with contextlib.ExitStack() as stack:
            if len(args) == 4:
                stack.enter_context(patch.object(e, "recommend", return_value=args[3]))
            diff = e.apply_policy(*args[:3])
        return [diff, target.read_bytes().decode() if target.is_file() else None]
    if name == "main":
        argv, columns = args[:2]
        with patch.dict(os.environ, COLUMNS=columns):
            if len(args) > 2:
                os.environ["AGIW_ECI_TUNING_CONFIG"] = args[2]
            try:
                code = e.main(argv)
            except SystemExit as exit:
                code = exit.code
        written = None
        if "--output" in argv[:-1]:
            path = Path(argv[argv.index("--output")+1])
            if path.is_file():
                written = path.read_bytes().decode()
                path.unlink()
        return [code, written]
    return getattr(e, name)(*args)

for line in sys.stdin:
    request, parameters = json.loads(line)
    if request == "component_reply":
        component_reply(name, args, result)
    else:
        name, args = request, parameters
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            try:
                result = ["ok", invoke(name, args)]
            except Exception as error:
                result = [type(error).__name__, type(error).__name__.upper(), str(error)]
        result.extend([out.getvalue(), err.getvalue()])
    print(json.dumps(result, ensure_ascii=True, separators=(",", ":")), flush=True)
