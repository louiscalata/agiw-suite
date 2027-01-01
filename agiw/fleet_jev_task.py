"""Bounded jev-task CLI adapter for the fleet repo-patch analyzers.

The adapter is injected, never auto-discovered: nothing runs at import, and ``auto`` (explicit path or
``AGIW_JEV_TASK=auto``) is the only way PATH is consulted. Each call writes the already-projected text
from ``fleet_repo_patch`` to a 0600 temp file, runs ``jev-task pre`` or ``jev-task post`` with
``--driver never``, parses the markdown brief / optional JSON / summary line, and deletes the temp tree.

The child gets a minimal environment (PATH, temp directories, and on Windows SYSTEMROOT/WINDIR plus
COMSPEC/PATHEXT when present), so keys, tokens and .env contents are not forwarded. SYSTEMROOT is
always set on Windows (from the host, or C:\\Windows if missing), matching repo-patch git's env. The tool's personal ledger is never read or written by
this module; nothing from its stderr, command line or the input file is returned.
"""

from __future__ import annotations

import atexit
import json
import os
import re
import selectors
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import uuid

import bounded_child

DISABLED = ("", "off", "0", "false")
DEFAULT_TIMEOUT = 30.0
_VERDICT_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]*")
_SUMMARY_RE = re.compile(r"^\[(?:pre|post)\b[^\]]*\]$")
_FLAGGED_RE = re.compile(r"(\d+)\s*/\s*\d+\s+flagged")
_UNAVAILABLE_RE = re.compile(r"\[unavailable\s+\S+\s+[^:\]]*:\s*(?P<code>[^;\]]+?)\s+at\s+(?P<stage>[^;\]]+?)\s*;")


def _unavailable(code="JEV_UNAVAILABLE", stage="no_analyzer"):
    return {"status": "unavailable", "stage": stage, "errorCode": code}


def resolve_jev_task_bin(configured=None, env=None):
    """Resolve the configured binary to a filesystem path, or None when disabled/missing.

    None and the strings "", "off", "0" and "false" disable the adapter. "auto" is the only value
    that calls ``shutil.which``; anything else is an explicit path (``~`` expanded) that must exist.
    """
    environ = os.environ if env is None else env
    value = configured if configured is not None else environ.get("AGIW_JEV_TASK")
    if not isinstance(value, str):
        return None
    value = value.strip()
    if value.lower() in DISABLED:
        return None
    if value.lower() == "auto":
        return shutil.which("jev-task") or None
    path = os.path.expanduser(value)
    return path if os.path.isfile(path) else None


def _timeout_seconds(timeout):
    if timeout is None:
        raw = os.environ.get("AGIW_JEV_TASK_TIMEOUT", "")
        try:
            timeout = float(raw)
        except ValueError:
            timeout = DEFAULT_TIMEOUT
    try:
        value = float(timeout)
    except (TypeError, ValueError, OverflowError):
        return DEFAULT_TIMEOUT
    return value if 0 < value <= (2**31 - 1) / 1000 else DEFAULT_TIMEOUT


def make_analyzers(bin_path, timeout=30):
    """Return ``(pre, post)`` callables taking one projected string and returning a small dict.

    A missing binary yields the established no-analyzer result instead of raising, so a worker can
    build the pair unconditionally and repo-patch records ``no_analyzer`` as before.
    """
    if not bin_path or not isinstance(bin_path, str) or not os.path.isfile(bin_path):
        return (lambda _text: _unavailable(stage="no_analyzer"),) * 2
    bin_path = os.path.abspath(bin_path)  # the child runs with cwd set to its temp dir
    seconds = _timeout_seconds(timeout)
    state = {}

    def pre(text):
        job_id = uuid.uuid4().hex[:12]
        state["pre_id"] = job_id
        return _invoke(bin_path, "pre", text, seconds, job_id)

    def post(text):
        job_id = uuid.uuid4().hex[:12]
        # Link to the pre run from this pair when there was one; a standalone post links to itself.
        return _invoke(bin_path, "post", text, seconds, job_id, state.get("pre_id"))

    return pre, post


def _command(bin_path, args):
    if bin_path.lower().endswith(".py"):
        return [sys.executable, bin_path] + list(args)
    return [bin_path] + list(args)


def _child_env(workdir=None, name=os.name, environ=os.environ):
    """Minimal process env, aligned with repo-patch's Windows git env (#213).

    PATH is always set. Temp directories point at the call's workdir when one is given.
    On Windows, SYSTEMROOT is required to start a process: use the host value, or C:\\Windows
    if it is missing. WINDIR follows SYSTEMROOT when unset. COMSPEC and PATHEXT are copied
    only when present. Keys, tokens and other host variables are not forwarded.
    """
    env = {"PATH": environ.get("PATH", "")}
    if name == "nt":
        root = environ.get("SYSTEMROOT") or r"C:\Windows"
        env["SYSTEMROOT"] = root
        env["WINDIR"] = environ.get("WINDIR") or root
        if workdir:
            env["TEMP"] = workdir
            env["TMP"] = workdir
            env["USERPROFILE"] = workdir
        else:
            for key in ("TEMP", "TMP"):
                if key in environ:
                    env[key] = environ[key]
        for key in ("COMSPEC", "PATHEXT"):
            if key in environ:
                env[key] = environ[key]
    elif workdir:
        env["TMPDIR"] = workdir
    else:
        if "TMPDIR" in environ:
            env["TMPDIR"] = environ["TMPDIR"]
    return env


def _workdir():
    return tempfile.mkdtemp(prefix="agiw-jev-")


def _write_text(workdir, text):
    path = os.path.join(workdir, "input.txt")
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8", errors="surrogateescape", newline="") as handle:
        handle.write(text)
    return path


def _cleanup(workdir):
    def retry(func, path, _exc_info):
        try:
            os.chmod(path, 0o700)
        except OSError:
            pass
        try:
            func(path)
        except OSError:
            pass

    if sys.version_info >= (3, 12):
        shutil.rmtree(workdir, onexc=lambda func, path, exc: retry(func, path, exc))
    else:
        shutil.rmtree(workdir, onerror=retry)


def _read_analyzer(proc, timeout):
    # Drain both pipes without communicate() reaping the group leader.
    deadline = time.monotonic() + timeout
    streams = (proc.stdout, proc.stderr)
    buffers = [bytearray(), bytearray()]
    with selectors.DefaultSelector() as selector:
        for stream, data in zip(streams, buffers):
            selector.register(stream, selectors.EVENT_READ, data)
        while selector.get_map():
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise subprocess.TimeoutExpired(proc.args, timeout)
            for key, _ in selector.select(remaining):
                chunk = os.read(key.fd, 65536)
                if chunk:
                    key.data.extend(chunk)
                else:
                    selector.unregister(key.fileobj)
    code = bounded_child.wait_for_exit(proc, deadline - time.monotonic())
    if proc.text_mode:
        buffers = [
            data.decode(proc.encoding, proc.errors).replace("\r\n", "\n").replace("\r", "\n") for data in buffers
        ]
    else:
        buffers = list(map(bytes, buffers))
    return code, *buffers


def _run_analyzer(argv, *, timeout, **kwargs):
    if os.name != "posix":
        return subprocess.run(argv, timeout=timeout, capture_output=True, check=False, **kwargs)
    with subprocess.Popen(
        argv, start_new_session=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE, **kwargs
    ) as proc:
        active = True
        lock = threading.Lock()

        def stop():
            with lock:
                if active and proc.returncode is None:
                    try:
                        os.killpg(proc.pid, signal.SIGINT)
                    except ProcessLookupError:
                        pass

        # The worker can exit on Ctrl-C while a daemon thread is waiting.
        code = None
        atexit.register(stop)
        try:
            code, stdout, stderr = _read_analyzer(proc, timeout)
        finally:
            with lock:
                active = False
            atexit.unregister(stop)
            if code != 0:
                try:
                    bounded_child.kill_group(proc, exited=code is not None)
                except ProcessLookupError:
                    pass
        return subprocess.CompletedProcess(argv, code, stdout, stderr)


def _invoke(bin_path, phase, text, timeout, job_id, pre_id=None):
    workdir = _workdir()
    try:
        text_path = _write_text(workdir, text)
        args = [
            phase,
            "--id",
            job_id,
            "--text",
            text_path,
            "--driver",
            "never",
            "--kind",
            "draft" if phase == "pre" else "review",
        ]
        if phase == "post":
            args.extend(["--pre-id", pre_id or job_id])
        try:
            proc = _run_analyzer(
                _command(bin_path, args),
                cwd=workdir,
                env=_child_env(workdir),
                stdin=subprocess.DEVNULL,
                text=True,
                encoding="utf-8",
                errors="surrogateescape",
                timeout=timeout,
            )
        except subprocess.TimeoutExpired:
            return _unavailable("JEV_TIMEOUT", phase)
        except (OSError, OverflowError):
            return _unavailable("JEV_UNAVAILABLE", phase)
        return _interpret(phase, proc.returncode, proc.stdout or "", proc.stderr or "", text_path)
    finally:
        _cleanup(workdir)


def _json_object(stdout):
    """The whole output, then its last/first non-empty line, as a JSON object."""
    text = stdout.strip()
    lines = [line.strip() for line in text.splitlines() if line.strip()]
    candidates = [text] + ([lines[-1], lines[0]] if lines else [])
    for candidate in candidates:
        try:
            data = json.loads(candidate)
        except (TypeError, ValueError):
            continue
        if isinstance(data, dict):
            return data
    return None


def _ok_value(phase, value):
    if phase == "pre":
        return {"status": "ok", "plan": value}
    token = value.strip()[:64]
    if not _VERDICT_RE.fullmatch(token):
        return _unavailable("JEV_INVALID_OUTPUT", phase)
    return {"status": "ok", "verdict": token}


def _last_line(stdout):
    lines = stdout.rstrip().splitlines()
    while lines and not lines[-1].strip():
        lines.pop()
    return lines[-1].strip() if lines else ""


def _strip_summary(stdout):
    lines = stdout.rstrip().splitlines()
    while lines and not lines[-1].strip():
        lines.pop()
    if lines and _SUMMARY_RE.match(lines[-1].strip()):
        lines.pop()
    return "\n".join(lines).strip()


def _sibling_paths(text_path):
    """Paths jev-task may write: historical `input.txt.jevpost.json`, and Path.with_suffix."""
    paths = [text_path + ".jevpost.json"]
    root, _ext = os.path.splitext(text_path)
    alt = root + ".jevpost.json"
    if alt != paths[0]:
        paths.append(alt)
    return paths


def _sibling_verdict(text_path):
    """Return a stated READY/NOT_READY verdict. `none` means no stated verdict, not a token."""
    for path in _sibling_paths(text_path):
        try:
            if not os.path.isfile(path) or os.path.getsize(path) > 65536:
                continue
            with open(path, encoding="utf-8", errors="surrogateescape") as handle:
                data = json.load(handle)
        except (OSError, TypeError, ValueError):
            continue
        if not isinstance(data, dict):
            continue
        value = data.get("statedVerdict")
        if not isinstance(value, str):
            continue
        token = value.strip()
        if not token or token.lower() == "none":
            continue
        if token in ("READY", "NOT_READY"):
            return token
        if _VERDICT_RE.fullmatch(token[:64] if len(token) > 64 else token):
            return token[:64]
    return None


def _stderr_unavailable(phase, stderr):
    match = _UNAVAILABLE_RE.search(stderr)
    if match:
        code = match.group("code").strip() or "JEV_UNAVAILABLE"
        stage = match.group("stage").strip() or phase
        return _unavailable(code, stage)
    return _unavailable("JEV_UNAVAILABLE", phase)


def _interpret(phase, code, stdout, stderr, text_path):
    field = "plan" if phase == "pre" else "verdict"
    data = _json_object(stdout)
    if data is not None:
        status = data.get("status")
        if status == "unavailable":
            error = data.get("errorCode")
            stage = data.get("stage")
            return _unavailable(
                error.strip() if isinstance(error, str) and error.strip() else "JEV_UNAVAILABLE",
                stage.strip() if isinstance(stage, str) and stage.strip() else phase,
            )
        if status != "ok":
            return _unavailable("JEV_INVALID_OUTPUT", phase)
        value = data.get(field)
        if isinstance(value, str) and value.strip():
            return _ok_value(phase, value)
        if phase == "pre" or code != 0:
            return _unavailable("JEV_INVALID_OUTPUT", phase)
    if code in (2, 3):
        return _stderr_unavailable(phase, stderr)
    if code != 0:
        return _unavailable("JEV_INVALID_OUTPUT", phase)
    if data is None and stdout.lstrip().startswith("{"):
        return _unavailable("JEV_INVALID_OUTPUT", phase)  # a JSON result that did not parse
    if phase == "pre":
        plan = _strip_summary(stdout)
        return {"status": "ok", "plan": plan} if plan else _unavailable("JEV_INVALID_OUTPUT", phase)
    verdict = _sibling_verdict(text_path)
    if verdict is None:
        match = _FLAGGED_RE.search(_last_line(stdout))
        if match:
            verdict = "FLAGGED" if int(match.group(1)) > 0 else "OK"
    if verdict is None:
        return _unavailable("JEV_INVALID_OUTPUT", phase)
    return _ok_value(phase, verdict)
