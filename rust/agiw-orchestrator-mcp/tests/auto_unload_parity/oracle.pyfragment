import json
import os
import stat
import sys
from pathlib import Path

assert sys.implementation.name == "cpython" and sys.version_info[:3] == (3, 13, 18)
sys.path.insert(0, sys.argv[1])
import auto_unload as au


def call(fn, *args):
    try:
        return ["ok", fn(*args)]
    except Exception as exc:
        return [type(exc).__name__.upper(), str(exc)]


def pure(name, *args):
    args = list(args)
    if name == "_strict_json":
        args[0] = args[0].encode() if isinstance(args[0], str) else bytes(args[0])
    if name == "_accepted":
        return call(au.AutoUnloader._accepted, *args)
    if name in ("_config_signature", "_private_dir", "read_config"):
        args[0] = Path(args[0])
    return call(getattr(au, name), *args)


def config(path, value):
    if value is None:
        path.unlink(missing_ok=True)
    else:
        data = value if isinstance(value, str) else json.dumps(value, separators=(",", ":"))
        temp = path.with_suffix(".edit")
        temp.write_text(data)
        temp.replace(path)


def plant(path, kind):
    path.unlink(missing_ok=True)
    if kind == "fifo":
        os.mkfifo(path)
    elif kind == "symlink":
        path.symlink_to("other")
    elif kind == "link":
        (path.parent / "other").write_text("")
        os.link(path.parent / "other", path)
    elif kind == "directory":
        path.mkdir()
    elif kind == "shared":
        path.write_text("{}")
        path.chmod(0o666)


def fixture(root, case):
    root.mkdir()
    cfg = root / "config"
    config(cfg, case.get("config", {"enabled": True, "idleMinutes": 5, "tightIdleMinutes": 1}))
    if "unsafeConfig" in case:
        plant(cfg, case["unsafeConfig"])
    state = root / "state"
    if "dir" in case:
        if case["dir"] == "shared":
            state.mkdir(mode=0o700)
            state.chmod(0o777)
        elif case["dir"] == "symlink":
            (root / "real").mkdir()
            state.symlink_to("real")
        else:
            state.touch()
    if "journal" in case or "lock" in case or "seed" in case:
        state.mkdir(exist_ok=True, mode=0o700)
        if "seed" in case:
            (state / "journal").write_text(case["seed"])
        for key, path in [("journal", "journal"), ("lock", au.LOCK_NAME)]:
            if key in case:
                plant(state / path, case[key])


def contents(path):
    try:
        info = path.lstat()
    except (FileNotFoundError, NotADirectoryError):
        return None
    return [info.st_mode, path.read_bytes().decode() if stat.S_ISREG(info.st_mode) else None]


def scenario(root, case):
    cfg = root / "config"
    journal = root / "state/journal"
    mono, wall = 100.0, 1700000000.0
    results = []
    step = {}

    def clock(name):
        if step.get("clockError") == name:
            raise RuntimeError(name)
        return mono if name == "clock" else wall

    def callback(name, *args):
        entry = [name, *args]
        if step.get("inspect"):
            entry.append(current.state())
        trace.append(entry)
        if name == "status" and "rawStatus" in step:
            return json.loads(step["rawStatus"])
        value = step.get(name, sample if name == "route" else None)
        if isinstance(value, dict) and "throw" in value:
            error = {"RuntimeError": RuntimeError, "ValueError": ValueError}[value["throw"]]()
            error.status, error.message = value.get("status"), value.get("message")
            raise error
        return value

    def make():
        bad = root / "state/bad\0name"
        field = case.get("badPath")
        return au.AutoUnloader(
            clock=lambda: clock("clock"), now=lambda: clock("now"),
            config_path=bad if field == "config" else cfg,
            journal_path=bad if field == "journal" else journal,
            lock_path=bad if field == "lock" else None,
            journal_cap=case.get("cap", au.JOURNAL_CAP_BYTES),
            unload_fn=lambda model: callback("unload", model),
            busy_fn=None if case.get("noBusy") else lambda: callback("busy"),
            status_fn=None if case.get("noStatus") else lambda: callback("status"),
            route_check_fn=None if case.get("noRoute") else lambda: callback("route"),
        )

    current, other = make(), None
    if case.get("collision"):
        journal.with_name(f".journal.{os.getpid()}.compact.tmp").touch(exist_ok=False)
    try:
        for step in case["steps"]:
            for _ in range(step.get("repeat", 1)):
                trace = []
                mono = step.get("mono", mono + step.get("dt", 0))
                wall += step.get("dt", 0)
                wall += step.get("wallDelta", 0)
                if "config" in step:
                    config(cfg, step["config"])
                if "obstruct" in step:
                    if step["obstruct"]:
                        journal.rename(journal.with_suffix(".held"))
                        journal.mkdir()
                    else:
                        journal.rmdir()
                        journal.with_suffix(".held").rename(journal)
                action = step.get("action", "tick")
                if action == "tick":
                    sample = step["snapshot"]
                    if isinstance(sample, dict) and not step.get("literal"):
                        sample = dict(sample, sampledAt=wall - step.get("age", 0))
                    result = call(current.tick, sample)
                elif action == "enable":
                    result = call(current.set_enabled, step["value"])
                else:
                    if action == "close":
                        current.close()
                    elif action == "restart":
                        current.close()
                        current = make()
                    elif action == "second":
                        other, current = current, make()
                    elif action == "switch":
                        other, current = current, other
                    else:
                        assert action == "state"
                    result = call(current.state)
                results.append([result, trace, contents(cfg), contents(journal)])
        results.append([contents(journal.parent), contents(journal.parent / au.LOCK_NAME)])
    finally:
        current.close()
        if other is not None:
            other.close()
    return results


with open("requests") as requests, open("answers", "w") as answers:
    for index, line in enumerate(requests):
        case = json.loads(line)
        if isinstance(case, dict):
            root = Path(str(index))
            root.mkdir()
            fixture(root / "rust", case)
            fixture(root / "python", case)
            answer = scenario(root / "python", case)
        else:
            answer = pure(*case)
        answers.write(json.dumps(answer, sort_keys=True, separators=(",", ":")) + "\n")
