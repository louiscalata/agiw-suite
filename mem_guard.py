#!/usr/bin/env python3
"""mem-guard: the memory safeguard rail for this Mac (AGIW suite / Inference Monitor).

  mem-guard status [--json]          level, reasons, numbers, consumers, paused jobs
                                     (exit 0 ok/watch, 10 tight, 11 critical, 3 unknown)
  mem-guard admit --need-gb N [--kind light|heavy] [--wait SECONDS] [--label TEXT]
                                     exit 0 admitted, 75 refused
  mem-guard register --pid PID --label TEXT [--json] / unregister --pid PID
  mem-guard resume-all               SIGCONT everything it paused (identity-checked); always safe
  mem-guard resume-overdue           SIGCONT paused jobs past their limit or whose pauser is gone
  mem-guard watch [--interval 2]     foreground watchdog (for use without the monitor)
  mem-guard hook                     Claude Code PreToolUse hook: exit 2 refuses, 0 allows

It never kills a process, never unloads a model and only pauses (SIGSTOP) work that registered
itself; everything it stopped is recorded so it can be resumed after a crash.
Stdlib only, Python 3.9+. Every probe, clock, path, runner, signal sender and notifier is injectable.
Config: ~/.config/agiw/mem-guard.json (closed reader, see DEFAULTS); state: ~/.local/state/agiw/mem-guard/.

Inside an agent sandbox (2026-09-27): /bin/ps and the memorystatus/swap sysctls are refused, so the
process table is read through libproc (ctypes; ps stays the fallback) and the memory level comes from
level.json (written by a process that can read the sysctls: the monitor's sampler or an unsandboxed
`mem-guard status`; owner-checked, 0600, at most `level_file_max_age_seconds` old), then from
`memory_pressure -Q` (availability only).
"""

from __future__ import annotations

import argparse
import calendar
import contextlib
import dataclasses
import errno as errno
import importlib
import importlib.machinery
import importlib.util
import json
import logging
import math
import os
import re
import secrets as secrets
import shlex
import signal
import stat
import struct as struct
import subprocess
import sys
import threading
import time
from collections.abc import Iterable, Iterator
from pathlib import Path
from typing import Any, Callable, Optional

try:
    import fcntl
except ImportError:
    fcntl = None


@contextlib.contextmanager
def _hook_startup(failure: str) -> Iterator[None]:
    try:
        yield
    except (Exception, KeyboardInterrupt):
        if __name__ != "__main__" or sys.argv[1:2] != ["hook"]:
            raise
        with contextlib.suppress(OSError):
            sys.stderr.write(f"mem-guard: hook refused because {failure}\n")
        raise SystemExit(2) from None


with _hook_startup("the source path could not be resolved"):
    _source_path = Path(__file__).resolve()
    _source_dir = _source_path.parent
    _canonical = __name__ == "mem_guard" and (
        getattr(__spec__, "_initializing", False) or globals().get("_canonical", False)
    )
    if _canonical:
        _import_spec = importlib.machinery.PathFinder.find_spec(__name__)
        _canonical = bool(_import_spec and _import_spec.origin and Path(_import_spec.origin).resolve() == _source_path)


class _GuardNamespace:
    """Read live bindings from this execution of the facade."""

    def __getattr__(self, name: str) -> Any:
        try:
            return globals()[name]
        except KeyError:
            raise AttributeError(name) from None


_guard = _GuardNamespace()


@contextlib.contextmanager
def _load_sibling(name: str) -> Iterator[Any]:
    """Share normal imports and keep by-path and script executions isolated."""
    with _hook_startup(f"{name}.py could not be loaded"):
        path = _source_dir / f"{name}.py"
        if _canonical:
            spec = importlib.util.find_spec(name)
            if spec is None or spec.origin is None or Path(spec.origin).resolve() != path.resolve():
                raise ImportError(f"expected {name}.py alongside mem_guard.py")
            module = importlib.import_module(name)
        else:
            spec = importlib.util.spec_from_file_location(__name__, path)
            module = importlib.util.module_from_spec(spec)
            module._guard = _guard
            spec.loader.exec_module(module)
        yield module


with _load_sibling("mem_guard_common") as _common:
    _PID_MAX = _common._PID_MAX
    GiB = _common.GiB
    RegistryError = _common.RegistryError
    _bytes_or_none = _common._bytes_or_none
    _clean_text = _common._clean_text
    _dumps = _common._dumps
    _ensure_private_dir = _common._ensure_private_dir
    _int_in = _common._int_in
    _number_in = _common._number_in
    _read_small_json = _common._read_small_json
    _write_all = _common._write_all
    _write_file = _common._write_file
    gb = _common.gb


with _load_sibling("mem_guard_consumers") as _consumers:
    _BROWSER_TOKENS = _consumers._BROWSER_TOKENS
    _LLM_TOKENS = _consumers._LLM_TOKENS
    _ROUTE_LIVE_TAG = _consumers._ROUTE_LIVE_TAG
    _ROUTE_ROLES = _consumers._ROUTE_ROLES.copy()
    _ROUTE_STOP = _consumers._ROUTE_STOP
    _ROUTE_SWITCH = _consumers._ROUTE_SWITCH
    GROUP_LABELS = _consumers.GROUP_LABELS.copy()
    _group_rows = _consumers._group_rows
    _loaded_mac_models = _consumers._loaded_mac_models
    _loaded_model_ids = _consumers._loaded_model_ids
    _route_candidates = _consumers._route_candidates
    _route_roles = _consumers._route_roles
    _weight = _consumers._weight
    decorate_consumers = _consumers.decorate_consumers
    describe_consumer = _consumers.describe_consumer
    group_consumers = _consumers.group_consumers
    group_of = _consumers.group_of
    suggestions = _consumers.suggestions


with _load_sibling("mem_guard_events") as _events:
    _APPLESCRIPT = _events._APPLESCRIPT
    JOURNAL_MAX = _events.JOURNAL_MAX
    BackgroundNotifier = _events.BackgroundNotifier
    Journal = _events.Journal
    OsascriptNotifier = _events.OsascriptNotifier


with _load_sibling("mem_guard_policy") as _policy:
    _BOUNDS = _policy._BOUNDS.copy()
    _RANK = _policy._RANK.copy()
    CONFIG_MAX = _policy.CONFIG_MAX
    DEFAULTS: dict[str, Any] = _policy.DEFAULTS.copy()
    HEAVY_BYTES = _policy.HEAVY_BYTES
    PRESSURE_LABEL = _policy.PRESSURE_LABEL.copy()
    SWAP_TREND_MAX_AGE_SECONDS = _policy.SWAP_TREND_MAX_AGE_SECONDS
    SWAP_TREND_MAX_SECONDS = _policy.SWAP_TREND_MAX_SECONDS
    SWAP_TREND_MAX_SWAPINS_BYTES = _policy.SWAP_TREND_MAX_SWAPINS_BYTES
    SWAP_TREND_MIN_AVAILABLE_PERCENT = _policy.SWAP_TREND_MIN_AVAILABLE_PERCENT
    SWAP_TREND_MIN_SECONDS = _policy.SWAP_TREND_MIN_SECONDS
    SWAP_TREND_MIN_VM_FREE_GIB = _policy.SWAP_TREND_MIN_VM_FREE_GIB
    Decision = _policy.Decision
    SwapEvidence = _policy.SwapEvidence
    _admit = _policy._admit
    _cfg = _policy._cfg
    _kind_and_need = _policy._kind_and_need
    _quiet_swap_evidence = _policy._quiet_swap_evidence
    _rule_available = _policy._rule_available
    _rule_compressor = _policy._rule_compressor
    _rule_pressure = _policy._rule_pressure
    _rule_swap = _policy._rule_swap
    _rule_vm_free = _policy._rule_vm_free
    _source_reason = _policy._source_reason
    _swap_only_tight = _policy._swap_only_tight
    _swap_sample_eligible = _policy._swap_sample_eligible
    admit = _policy.admit
    classify = _policy.classify
    default_config = _policy.default_config
    load_config = _policy.load_config


with _load_sibling("mem_guard_probes") as _probes:
    _LEVEL_FIELDS = _probes._LEVEL_FIELDS
    _MEMORY_PRESSURE = _probes._MEMORY_PRESSURE
    _PROC_PIDPATHINFO_MAXSIZE = _probes._PROC_PIDPATHINFO_MAXSIZE
    _PROC_PIDT_SHORTBSDINFO = _probes._PROC_PIDT_SHORTBSDINFO
    _PROC_PIDTBSDINFO = _probes._PROC_PIDTBSDINFO
    _PS_ROW = _probes._PS_ROW
    _SWAP_TEXT = _probes._SWAP_TEXT
    _UNIT = _probes._UNIT.copy()
    _VM_LINE = _probes._VM_LINE
    _VM_PAGE = _probes._VM_PAGE
    LEVEL_FILE_MAX = _probes.LEVEL_FILE_MAX
    SSTOP = _probes.SSTOP
    STATE_KEYS = _probes.STATE_KEYS
    VM_PATH = _probes.VM_PATH
    LevelFile = _probes.LevelFile
    LibProc = _probes.LibProc
    Probes = _probes.Probes
    _level_fields = _probes._level_fields
    parse_ps = _probes.parse_ps
    parse_simctl_booted = _probes.parse_simctl_booted
    parse_swapusage_text = _probes.parse_swapusage_text
    parse_vm_stat = _probes.parse_vm_stat
    parse_xsw_usage = _probes.parse_xsw_usage


LEVELS = ("ok", "watch", "tight", "critical")
SWAP_CONFIRM_SECONDS = 5.1  # longer than the vm_stat cache's five-second refresh interval
STATUS_EXIT = {"ok": 0, "watch": 0, "tight": 10, "critical": 11, "unknown": 3}
EXIT_REFUSED = 75

STATE_ROOT = Path.home() / ".local/state/agiw/mem-guard"
CONFIG_PATH = Path.home() / ".config/agiw/mem-guard.json"
HOOK_MAX = 1 << 20
_ENTRY_MAX = 4 << 10
_PAUSED_MAX = 256 << 10
_MAX_ENTRIES = 256
_OUTPUT_MAX = 8 << 20
# TZ=UTC0: `ps -o lstart` prints local time, so a time-zone change (travel, a manual change) would
# otherwise change every recorded start time and make paused jobs unrecognisable.
_PS_ENV = {"LC_ALL": "C", "TZ": "UTC0", "PATH": "/usr/bin:/bin:/usr/sbin:/sbin"}


_LOG = logging.getLogger("mem_guard")
_LOGGED: set[str] = set()


def _debug_once(key: str, exc: BaseException) -> None:
    """Log a swallowed best-effort failure once per key at debug level (exception type only).
    Never raises and never changes control flow: the caller still takes its fail-safe path."""
    try:
        if key in _LOGGED:
            return
        _LOGGED.add(key)
        _LOG.debug("mem_guard: %s failed (%s); fail-safe path taken", key, type(exc).__name__)
    except Exception:  # noqa: BLE001 - logging must never break the guard
        pass


def _run(runner: Callable[..., Any], args: list[str], timeout: float, env: Optional[dict] = None) -> Optional[str]:
    """stdout of a bounded command, or None on any failure (never raises)."""
    try:
        kwargs: dict[str, Any] = {"capture_output": True, "text": True, "timeout": timeout, "check": False}
        if env is not None:
            kwargs["env"] = env
        result = runner(args, **kwargs)
        out = result.stdout if isinstance(result.stdout, str) else ""
        if result.returncode != 0 or len(out) > _OUTPUT_MAX:
            return None
        return out
    except (OSError, subprocess.SubprocessError, ValueError, TypeError, AttributeError) as exc:
        _debug_once("run-cmd", exc)
        return None


_MEMBERS_MAX = 512  # processes per paused job (root included): the writer and the reader share it


# ---------------------------------------------------------------------------------------------
# Probes


_LIBC: Any = None


def _ctypes_sysctl(name: str, size: int) -> Optional[bytes]:
    """sysctlbyname(3) through ctypes; None whenever it cannot answer."""
    global _LIBC
    if _LIBC is False:
        return None
    try:
        if _LIBC is None:
            import ctypes

            try:
                lib = ctypes.CDLL(None, use_errno=True)
                fn = lib.sysctlbyname
            except (OSError, AttributeError):
                lib = ctypes.CDLL("/usr/lib/libSystem.B.dylib", use_errno=True)
                fn = lib.sysctlbyname
            fn.argtypes = [
                ctypes.c_char_p,
                ctypes.c_void_p,
                ctypes.POINTER(ctypes.c_size_t),
                ctypes.c_void_p,
                ctypes.c_size_t,
            ]
            fn.restype = ctypes.c_int
            _LIBC = (ctypes, fn)
        ctypes, fn = _LIBC
        buf = ctypes.create_string_buffer(size)
        length = ctypes.c_size_t(size)
        if fn(name.encode("ascii"), buf, ctypes.byref(length), None, 0) != 0:
            return None
        return buf.raw[: length.value]
    except Exception as exc:  # noqa: BLE001 - libc/ctypes failures of any kind read as unknown
        _debug_once("sysctl-ctypes", exc)
        _LIBC = False if _LIBC is None else _LIBC
        return None


_LIBPROC: Any = None


def default_procs() -> Optional[LibProc]:
    """The process-wide LibProc, or None where libproc is unavailable (then callers use ps)."""
    global _LIBPROC
    if _LIBPROC is None:
        try:
            _LIBPROC = LibProc()
        except Exception as exc:  # noqa: BLE001 - libproc unavailable; callers fall back to ps
            _debug_once("libproc-init", exc)
            _LIBPROC = False
    return _LIBPROC or None


def check(
    need_bytes: Any,
    kind: Optional[str] = None,
    *,
    probes: Optional[Probes] = None,
    cfg: Optional[dict] = None,
    models: Optional[list] = None,
) -> Decision:
    """admit() against a fresh probe read; a refusal carries the top suggestion. Never raises."""
    try:
        probes = probes or Probes()
        state = probes.read()
        decision = admit(need_bytes, kind, state, cfg)
    except Exception as exc:  # noqa: BLE001 - probe failure falls back to admit() with unknown state
        _debug_once("admit-probe", exc)
        return admit(need_bytes, kind, None, cfg)
    if not decision.allowed:
        # Optional diagnostics cannot replace a decision from an established memory reading.
        with contextlib.suppress(Exception):
            consumers = probes.consumers(models=models) or []
            tips = suggestions(consumers, models)
            if tips:
                decision = dataclasses.replace(decision, suggestion=tips[0])
    return decision


_LSTART = r"[A-Z][a-z]{2}\s+[A-Z][a-z]{2}\s+\d{1,2}\s+\d{1,2}:\d{2}:\d{2}\s+\d{4}"
_ID_ROW = re.compile(r"^\s*(\d{1,10})\s+(\d{1,10})\s+(\d{1,10})\s+(" + _LSTART + r")(?:\s+(.*?))?\s*$")
_WDAYS = ("Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun")
_MONTHS = ("Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec")


def _start_epoch(text: str) -> Optional[int]:
    """A normalised `ps -o lstart` string read under TZ=UTC0 -> epoch seconds (None if malformed)."""
    parts = text.split() if isinstance(text, str) else []
    if len(parts) != 5 or parts[1] not in _MONTHS:
        return None
    try:
        hour, minute, second = (int(part) for part in parts[3].split(":"))
        return calendar.timegm((int(parts[4]), _MONTHS.index(parts[1]) + 1, int(parts[2]), hour, minute, second))
    except (ValueError, OverflowError):
        return None


def _lstart_text(moment: time.struct_time) -> str:
    return (
        f"{_WDAYS[moment.tm_wday]} {_MONTHS[moment.tm_mon - 1]} {moment.tm_mday} "
        f"{moment.tm_hour:02d}:{moment.tm_min:02d}:{moment.tm_sec:02d} {moment.tm_year}"
    )


def same_start(recorded: Any, current: Any) -> bool:
    """Is `recorded` the start time that ps (TZ=UTC0) reports now as `current`? Records written
    before ps ran in UTC hold local time; they still match while the time zone is unchanged."""
    if not isinstance(recorded, str) or not isinstance(current, str):
        return False
    if recorded == current:
        return True
    epoch = _start_epoch(current)
    if epoch is None:
        return False
    try:
        return recorded == _lstart_text(time.localtime(epoch))
    except (OverflowError, OSError, ValueError):
        return False


_TREE_ROW = re.compile(r"^\s*(\d{1,10})\s+(\d{1,10})\s+(\d{1,10})\s*$")
_ENTRY_NAME = re.compile(r"^(\d{1,10})\.json$")


def _valid_pid(pid: Any) -> int:
    if type(pid) is not int or not 1 < pid <= _PID_MAX:
        raise RegistryError("pid must be an integer greater than 1")
    return pid


class Registry:
    """Jobs WE started that may be paused under critical memory. Only registered pids and their
    live same-user descendants are ever signalled, and only after an identity check.

    Process facts come from libproc (`procs`, default LibProc) and fall back to /bin/ps when libproc
    is unavailable or cannot answer for one of our own processes. An explicitly injected ps `runner`
    without `procs` keeps the registry on ps alone (the ps-based tests). Both sources give the same
    identity: start time as `ps -o lstart` prints it under TZ=UTC0, comm the executable's basename
    (libproc: proc_pidpath; ps: the comm column); a process that renamed its argv[0] reads
    differently under the two and is then treated as a different process (dropped, never signalled)."""

    def __init__(
        self,
        root: Optional[os.PathLike] = None,
        *,
        runner: Optional[Callable[..., Any]] = None,
        kill: Optional[Callable[[int, int], None]] = None,
        uid: Optional[int] = None,
        pid: Optional[int] = None,
        clock: Optional[Callable[[], float]] = None,
        procs: Any = None,
    ):
        self.root = Path(root) if root is not None else STATE_ROOT
        self.pausable_dir = self.root / "pausable"
        self.paused_path = self.root / "paused.json"
        self._procs = procs if procs is not None else (None if runner is not None else default_procs())
        self._runner = runner or subprocess.run
        self._kill = kill or os.kill
        self._uid = os.getuid() if uid is None else uid
        self._pid = os.getpid() if pid is None else pid
        self._clock = clock or time.time
        # The signal fence covers the callback itself, including an in-flight shutdown race.
        self._closing = threading.Event()
        self._signal_lock = threading.Lock()

    def stop_pausing(self, timeout: float = 2.0) -> None:
        """Fence SIGSTOP callbacks before waiting for the recovery record's file lock.
        A file-lock timeout cannot permit a later signal; a started callback finishes first."""
        self._closing.set()
        with self._signal_lock:
            pass
        if os.path.isdir(self.root):  # no state directory: no pause can be inside the lock
            with contextlib.suppress(Exception):
                with self._lock(timeout):
                    pass

    # -- process facts ------------------------------------------------------------------------
    def identities(self, pids: Iterable[int]) -> Optional[dict[int, dict]]:
        """{pid: {ppid, uid, startTime, comm, path}} for live pids; None when neither libproc nor ps
        can answer. startTime is `lstart` in UTC; comm is the executable's basename (never empty).
        Another user's process that libproc may not read in full is reported with its ppid and uid
        and an empty startTime (every caller rejects it on the uid first)."""
        wanted = sorted({p for p in pids if type(p) is int and 1 < p <= _PID_MAX})
        if not wanted:
            return {}
        if self._procs is not None:
            try:
                found = self._identities_libproc(wanted)
            except Exception as exc:  # noqa: BLE001 - libproc read failed; fall back to ps
                _debug_once("identities-libproc", exc)
                found = None
            if found is not None:
                return found
        return self._identities_ps(wanted)

    def _identities_libproc(self, wanted: list[int]) -> Optional[dict[int, dict]]:
        procs = self._procs
        found: dict[int, dict] = {}
        for pid in wanted:
            state, info = procs.bsd(pid)
            if state == "gone":
                continue
            if state == "ok":
                ppid, uid, start, kernel_comm = info
                path = _clean_text(procs.path(pid) or "", 1024)
                comm = _clean_text(path.rsplit("/", 1)[-1], 255) or _clean_text(kernel_comm, 255) or "?"
                try:
                    start_text = _lstart_text(time.gmtime(start))
                except (OverflowError, OSError, ValueError):
                    return None
                found[pid] = {"ppid": int(ppid), "uid": int(uid), "startTime": start_text, "comm": comm, "path": path}
                continue
            short_state, short = procs.short(pid)
            if short_state == "gone":
                continue
            if short_state != "ok" or short[1] == self._uid:
                return None  # one of ours that libproc cannot read in full: ask ps instead
            found[pid] = {"ppid": int(short[0]), "uid": int(short[1]), "startTime": "", "comm": "?", "path": ""}
        return found

    def _identities_ps(self, wanted: list[int]) -> Optional[dict[int, dict]]:
        try:
            result = self._runner(
                ["/bin/ps", "-o", "pid=,ppid=,uid=,lstart=,comm=", "-p", ",".join(map(str, wanted))],
                capture_output=True,
                text=True,
                timeout=2.0,
                check=False,
                env=_PS_ENV,
            )
        except (OSError, subprocess.SubprocessError, ValueError, TypeError, AttributeError) as exc:
            _debug_once("identities-ps", exc)
            return None
        out = result.stdout if isinstance(result.stdout, str) else ""
        # ps exits 1 when some pid is gone; that is an answer, not a failure.
        if result.returncode not in (0, 1) or (result.returncode == 1 and (result.stderr or "").strip()):
            return None
        found = {}
        for line in out.splitlines()[:4096]:
            match = _ID_ROW.match(line)
            if match and int(match.group(1)) in wanted:
                path = _clean_text(match.group(5) or "", 1024)
                comm = _clean_text(path.rsplit("/", 1)[-1], 255) or path[-255:] or "?"
                found[int(match.group(1))] = {
                    "ppid": int(match.group(2)),
                    "uid": int(match.group(3)),
                    "startTime": " ".join(match.group(4).split()),
                    "comm": comm,
                    "path": path,
                }
        return found

    def tree(self) -> Optional[dict[int, tuple[int, int]]]:
        """{pid: (ppid, uid)} for every process; None when neither libproc nor ps can list the
        process table with our own pid in it."""
        if self._procs is not None:
            try:
                rows = self._tree_libproc()
            except Exception as exc:  # noqa: BLE001 - libproc read failed; fall back to ps
                _debug_once("tree-libproc", exc)
                rows = None
            if rows is not None:
                return rows
        out = _run(self._runner, ["/bin/ps", "-axo", "pid=,ppid=,uid="], 2.0, env=_PS_ENV)
        if out is None:
            return None
        rows = {}
        for line in out.splitlines()[:50000]:
            match = _TREE_ROW.match(line)
            if match:
                rows[int(match.group(1))] = (int(match.group(2)), int(match.group(3)))
        return rows if self._pid in rows else None

    def _tree_libproc(self) -> Optional[dict[int, tuple[int, int]]]:
        pids = self._procs.pids()
        if not pids:
            return None
        rows = {}
        for pid in pids[:50000]:
            state, short = self._procs.short(pid)
            if state == "ok" and 0 < pid <= _PID_MAX:
                rows[pid] = (int(short[0]), int(short[1]))
        return rows if self._pid in rows else None

    def _protected(self, tree: dict[int, tuple[int, int]]) -> set[int]:
        """Our own pid, every ancestor of it, and pids 0 and 1."""
        protected = {0, 1, self._pid}
        if self._pid == os.getpid():
            protected.add(os.getppid())
        current = self._pid
        for _ in range(128):
            parent = tree.get(current, (0, 0))[0]
            protected.add(parent)
            if parent <= 1 or parent == current:
                break
            current = parent
        return protected

    @staticmethod
    def _descends_from(tree: dict[int, tuple[int, int]], pid: int, anchor: int) -> bool:
        """Is `pid` the process `anchor` or one of its descendants?"""
        current = pid
        for _ in range(256):
            if current == anchor:
                return True
            parent = tree.get(current, (0, 0))[0]
            if parent <= 1 or parent == current:
                return False
            current = parent
        return False

    @staticmethod
    def _descendants(tree: dict[int, tuple[int, int]], root: int, limit: int = _MEMBERS_MAX - 1) -> list[int]:
        children: dict[int, list[int]] = {}
        for pid, (ppid, _uid) in tree.items():
            children.setdefault(ppid, []).append(pid)
        found, queue, seen = [], [root], {root}
        while queue and len(found) < limit:
            for child in sorted(children.get(queue.pop(0), [])):
                if child not in seen:
                    seen.add(child)
                    found.append(child)
                    queue.append(child)
        return found

    # -- locking and files -----------------------------------------------------------------
    @contextlib.contextmanager
    def _lock(self, timeout: float = 2.0) -> Iterator[None]:
        _ensure_private_dir(self.root, self._uid)
        fd = os.open(self.root / ".lock", os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600)
        try:
            deadline = time.monotonic() + max(0.0, timeout)
            while True:
                try:
                    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    break
                except BlockingIOError:
                    if time.monotonic() >= deadline:
                        raise RegistryError("mem-guard state is busy") from None
                    time.sleep(0.02)
            yield
        finally:
            os.close(fd)

    @staticmethod
    def _valid_entry(obj: Any) -> Optional[dict]:
        if not isinstance(obj, dict) or obj.get("schemaVersion") != 1:
            return None
        pid, start, comm = obj.get("pid"), obj.get("startTime"), obj.get("comm")
        if type(pid) is not int or not 1 < pid <= _PID_MAX:
            return None
        if (
            not isinstance(start, str)
            or not 0 < len(start) <= 64
            or not isinstance(comm, str)
            or not 0 < len(comm) <= 255
        ):
            return None
        entry = {
            "schemaVersion": 1,
            "pid": pid,
            "startTime": start,
            "comm": comm,
            "label": _clean_text(obj.get("label"), 80) or f"pid {pid}",
            "registeredAt": obj.get("registeredAt") if type(obj.get("registeredAt")) in (int, float) else None,
        }
        hold = obj.get("noRepauseUntil")
        if type(hold) in (int, float) and math.isfinite(hold):
            entry["noRepauseUntil"] = hold
        return entry

    @staticmethod
    def _valid_member(obj: Any) -> Optional[dict]:
        """A paused member exactly as pause_all writes it. comm is informational (a process may
        exec between the ps read and SIGSTOP), so any string up to 255 characters is accepted."""
        if not isinstance(obj, dict):
            return None
        pid, start, comm = obj.get("pid"), obj.get("startTime"), obj.get("comm")
        if type(pid) is not int or not 1 < pid <= _PID_MAX or not isinstance(start, str) or not 0 < len(start) <= 64:
            return None
        return {"pid": pid, "startTime": start, "comm": comm[:255] if isinstance(comm, str) else ""}

    @contextlib.contextmanager
    def _pausable_fd(self) -> Iterator[Optional[int]]:
        """pausable/ opened without following a symlink, or None when it is missing, a symlink or
        not a directory of ours: entries are then neither read nor deleted."""
        try:
            fd = os.open(self.pausable_dir, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        except OSError:
            yield None
            return
        try:
            info = os.fstat(fd)
            yield fd if stat.S_ISDIR(info.st_mode) and info.st_uid == self._uid else None
        finally:
            os.close(fd)

    def _entries(self, fd: int) -> list[tuple[str, Optional[dict], Optional[int]]]:
        """(name, entry or None, inode) for each `<pid>.json` in the pausable directory `fd`."""
        try:
            with os.scandir(fd) as entries:
                names = sorted(entry.name for entry in entries)
        except OSError:
            return []
        found = []
        for name in names:
            match = _ENTRY_NAME.match(name)
            if not match:
                continue
            inode: list = []
            entry = self._valid_entry(_read_small_json(name, _ENTRY_MAX, self._uid, dir_fd=fd, inode=inode))
            if entry is not None and entry["pid"] != int(match.group(1)):
                entry = None
            found.append((name, entry, inode[0] if inode else None))
            if len(found) >= _MAX_ENTRIES:
                break
        return found

    @staticmethod
    def _unlink_if_same(fd: int, name: str, inode: Optional[int]) -> None:
        """Delete an entry only if it is still the file that was read (a concurrent register()
        may have replaced it)."""
        with contextlib.suppress(OSError):
            if inode is None or os.stat(name, dir_fd=fd, follow_symlinks=False).st_ino == inode:
                os.unlink(name, dir_fd=fd)

    def has_entries(self) -> bool:
        with self._pausable_fd() as fd:
            if fd is None:
                return False
            try:
                with os.scandir(fd) as entries:
                    return any(_ENTRY_NAME.match(entry.name) for entry in entries)
            except OSError:
                return False

    def _read_paused(self) -> list[dict]:
        data = _read_small_json(self.paused_path, _PAUSED_MAX, self._uid)
        if not isinstance(data, dict) or data.get("schemaVersion") != 1 or not isinstance(data.get("jobs"), list):
            return []
        jobs = []
        for job in data["jobs"][:_MAX_ENTRIES]:
            entry = self._valid_entry({**job, "schemaVersion": 1}) if isinstance(job, dict) else None
            members = job.get("members") if isinstance(job, dict) else None
            paused_at = job.get("pausedAt") if isinstance(job, dict) else None
            if (
                entry is None
                or not isinstance(members, list)
                or type(paused_at) not in (int, float)
                or not math.isfinite(paused_at)
            ):
                continue
            clean_members = [m for m in (self._valid_member(member) for member in members[:_MEMBERS_MAX]) if m]
            resume_by = job.get("resumeBy")
            if type(resume_by) not in (int, float) or not math.isfinite(resume_by):
                resume_by = float(paused_at) + DEFAULTS["max_pause_seconds"]  # records from before resumeBy
            pauser = job.get("pauser")
            if not (
                isinstance(pauser, dict)
                and type(pauser.get("pid")) is int
                and isinstance(pauser.get("startTime"), str)
                and 0 < len(pauser["startTime"]) <= 64
            ):
                pauser = None
            jobs.append(
                {
                    "pid": entry["pid"],
                    "startTime": entry["startTime"],
                    "comm": entry["comm"],
                    "label": entry["label"],
                    "pausedAt": float(paused_at),
                    "resumeBy": float(resume_by),
                    "pauser": {"pid": pauser["pid"], "startTime": pauser["startTime"]} if pauser else None,
                    "members": clean_members,
                }
            )
        return jobs

    def _write_paused(self, jobs: list[dict]) -> None:
        if not jobs:
            with contextlib.suppress(FileNotFoundError):
                os.unlink(self.paused_path)
            return
        _write_file(self.root, self.paused_path.name, {"schemaVersion": 1, "jobs": jobs}, exclusive=False)

    def _signal(self, pid: int, sig: int) -> str:
        """'sent', 'gone' (no such process) or 'failed' (refused, e.g. EPERM)."""
        if type(pid) is not int or pid <= 1 or pid == self._pid:
            return "failed"  # never a process group, never init, never ourselves
        try:
            self._kill(pid, sig)
            return "sent"
        except ProcessLookupError:
            return "gone"
        except OSError:
            return "failed"

    def _sources_failed(self) -> str:
        return "libproc and ps both failed" if self._procs is not None else "ps failed"

    # -- public API ------------------------------------------------------------------------
    def register(self, pid: Any, label: Any) -> dict:
        """Make a job pausable. Only work the caller started itself: the pid must be the process
        that ran mem-guard (a script's `$$`) or one of its descendants (a script's `$!`), must not
        have been started by launchd and must not be an app's main executable."""
        pid = _valid_pid(pid)
        if pid == self._pid:
            raise RegistryError("refusing to register mem-guard itself")
        tree = self.tree()
        if tree is None:
            raise RegistryError(f"cannot read the process table ({self._sources_failed()})")
        if pid not in tree:
            raise RegistryError(f"no process {pid}")
        caller = tree[self._pid][0]
        if caller <= 1:
            raise RegistryError("run `mem-guard register` from the job's own script")
        if not self._descends_from(tree, pid, caller):
            raise RegistryError(
                f"process {pid} was not started by the calling script; a job may register "
                "only itself ($$) or what it started ($!)"
            )
        if pid != caller and pid in self._protected(tree):
            raise RegistryError("refusing to register mem-guard or one of its ancestors")
        if tree[pid][0] <= 1:
            raise RegistryError(f"process {pid} was started by launchd (an app or a daemon); refusing")
        ids = self.identities([pid])
        if ids is None:
            raise RegistryError(f"cannot read the process identity ({self._sources_failed()})")
        ident = ids.get(pid)
        if ident is None:
            raise RegistryError(f"no process {pid}")
        if ident["uid"] != self._uid:
            raise RegistryError(f"process {pid} belongs to another user")
        if ".app/Contents/MacOS/" in ident["path"]:
            raise RegistryError(f"process {pid} is an app ({ident['comm']}); refusing")
        entry = {
            "schemaVersion": 1,
            "pid": pid,
            "startTime": ident["startTime"],
            "comm": ident["comm"],
            "label": _clean_text(label, 80) or f"pid {pid}",
            "registeredAt": round(self._clock(), 3),
        }
        with self._lock():
            _ensure_private_dir(self.pausable_dir, self._uid)
            path = self.pausable_dir / f"{pid}.json"
            if os.path.lexists(path):
                existing = self._valid_entry(_read_small_json(path, _ENTRY_MAX, self._uid))
                if (
                    existing
                    and same_start(existing["startTime"], entry["startTime"])
                    and existing["comm"] == entry["comm"]
                ):
                    return existing
                os.unlink(path)  # stale entry from a reused pid, or an invalid file
            try:
                _write_file(self.pausable_dir, path.name, entry, exclusive=True)
            except FileExistsError:
                raise RegistryError(f"process {pid} is already registered") from None
        return entry

    def _has_entry(self, name: str) -> bool:
        with self._pausable_fd() as fd:
            if fd is None:
                return False
            try:
                os.stat(name, dir_fd=fd, follow_symlinks=False)
                return True
            except OSError:
                return False

    def unregister(self, pid: Any) -> bool:
        """Forget a job and, if it is paused, resume it (identity-checked). The registration goes
        first, so no watchdog can pause the job again in between."""
        pid = _valid_pid(pid)
        name = f"{pid}.json"
        removed = False
        if self._has_entry(name):
            with self._lock(), self._pausable_fd() as fd:
                if fd is not None:
                    with contextlib.suppress(FileNotFoundError):
                        os.unlink(name, dir_fd=fd)
                        removed = True
        if any(job["pid"] == pid for job in self._read_paused()):
            self.resume({pid})
        return removed

    def list_pausable(self) -> list[dict]:
        """Registered jobs whose identity still matches; dead or reused pids are dropped (never
        signalled). An unreadable process table returns [] and deletes nothing; a pausable/
        that is a symlink or not our own directory is never listed or cleaned."""
        with self._pausable_fd() as fd:
            if fd is None:
                return []
            entries = self._entries(fd)
            if not entries:
                return []
            ids = self.identities(entry["pid"] for _name, entry, _ino in entries if entry)
            if ids is None:
                return []
            valid = []
            for name, entry, inode in entries:
                current = ids.get(entry["pid"]) if entry else None
                if (
                    entry is None
                    or current is None
                    or current["uid"] != self._uid
                    or not same_start(entry["startTime"], current["startTime"])
                    or current["comm"] != entry["comm"]
                ):
                    self._unlink_if_same(fd, name, inode)
                    continue
                valid.append(entry)
            return valid

    def hold(self, keys: Iterable[tuple[int, str]], seconds: float) -> None:
        """Keep these registered jobs (pid, startTime) from being paused again for `seconds`.
        Stored in their registration, so a restarted or a second watchdog respects it."""
        keys = set(keys)
        if not keys:
            return
        until = round(self._clock() + seconds, 3)
        with self._lock():
            _ensure_private_dir(self.pausable_dir, self._uid)
            with self._pausable_fd() as fd:
                entries = self._entries(fd) if fd is not None else []
            for name, entry, _inode in entries:
                if entry is not None and (entry["pid"], entry["startTime"]) in keys:
                    _write_file(self.pausable_dir, name, {**entry, "noRepauseUntil": until}, exclusive=False)

    def paused(self) -> list[dict]:
        """What is paused now (read-only)."""
        return [
            {
                "pid": j["pid"],
                "label": j["label"],
                "comm": j["comm"],
                "pausedAt": j["pausedAt"],
                "members": len(j["members"]),
            }
            for j in self._read_paused()
        ]

    def paused_jobs(self) -> list[dict]:
        return self._read_paused()

    def pause_all(
        self, exclude: Iterable[tuple[int, str]] = (), *, max_pause_seconds: Optional[float] = None
    ) -> list[dict]:
        """SIGSTOP every registered job not yet paused (and its live same-user descendants).
        The initial process table is read before taking the lock. Under the lock paused.json is
        re-read, written and verified before each member's identity is refreshed and signalled.
        Shutdown fences later signals even on a file-lock timeout. A job whose recovery record
        would not fit the reader's limit is never paused."""
        if self._closing.is_set():
            return []
        skip = set(exclude)
        now = self._clock()
        limit = max_pause_seconds if max_pause_seconds is not None else DEFAULTS["max_pause_seconds"]
        already = {(job["pid"], job["startTime"]) for job in self._read_paused()}
        todo = [
            e
            for e in self.list_pausable()
            if (e["pid"], e["startTime"]) not in already
            and (e["pid"], e["startTime"]) not in skip
            and not e.get("noRepauseUntil", 0) > now
        ]
        if not todo:
            return []
        tree = self.tree()
        if tree is None:
            return []
        protected = self._protected(tree)
        plans = []
        for entry in todo:
            if entry["pid"] in protected:
                continue
            pids = [entry["pid"]] + self._descendants(tree, entry["pid"])
            pids = [p for p in pids if p > 1 and p not in protected and tree.get(p, (0, -1))[1] == self._uid]
            plans.append((entry, pids))
        # One ps for every member plus ourselves (the pauser, so a later CLI call can tell when it
        # is gone). ppid is re-read: a descendant that exited after the tree walk and whose pid was
        # reused by an unrelated process no longer has the parent the walk saw, and is skipped.
        ids = self.identities([self._pid] + [p for _entry, pids in plans for p in pids])
        if ids is None:
            return []
        me = ids.get(self._pid)
        pauser = {"pid": self._pid, "startTime": me["startTime"]} if me else None
        jobs = []
        for entry, pids in plans:
            root = ids.get(entry["pid"])
            if (
                root is None
                or root["uid"] != self._uid
                or not same_start(entry["startTime"], root["startTime"])
                or root["comm"] != entry["comm"]
            ):
                continue
            members = []
            for p in pids:
                ident = ids.get(p)
                if ident is None or ident["uid"] != self._uid:
                    continue
                if p != entry["pid"] and ident["ppid"] != tree[p][0]:
                    continue
                members.append({"pid": p, "startTime": ident["startTime"], "comm": ident["comm"]})
            jobs.append(
                {
                    "pid": entry["pid"],
                    "startTime": entry["startTime"],
                    "comm": entry["comm"],
                    "label": entry["label"],
                    "pausedAt": round(now, 3),
                    "resumeBy": round(now + limit, 3),
                    "pauser": pauser,
                    "members": members[:_MEMBERS_MAX],
                }
            )
        if not jobs:
            return []
        with self._lock():
            if self._closing.is_set():
                return []
            record = self._read_paused()
            keys = {(job["pid"], job["startTime"]) for job in record}
            added = []
            for job in jobs:
                if (job["pid"], job["startTime"]) in keys or len(record) >= _MAX_ENTRIES:
                    continue
                if not self._has_entry(f"{job['pid']}.json"):
                    continue  # unregistered while the process table was read
                if len(_dumps({"schemaVersion": 1, "jobs": record + [job]})) > _PAUSED_MAX:
                    continue  # the reader would drop the whole file: never stop what cannot be recorded
                record.append(job)
                added.append(job)
            if not added:
                return []
            self._write_paused(record)
            pruned = False
            for job in added:
                stopped = [member for member in job["members"] if self._stop_member(member, job["pid"], tree)]
                pruned = pruned or len(stopped) != len(job["members"])
                job["members"] = stopped
            if pruned:
                self._write_paused([job for job in record if job["members"]])
            return [job for job in added if job["members"]]

    def _stop_member(self, member: dict, root_pid: int, tree: dict[int, tuple[int, int]]) -> bool:
        with self._signal_lock:
            if self._closing.is_set():
                return False
            fresh = self.identities([member["pid"]])
            current = fresh.get(member["pid"]) if fresh is not None else None
            if (
                self._closing.is_set()
                or current is None
                or current["uid"] != self._uid
                or not same_start(member["startTime"], current["startTime"])
                or current["comm"] != member["comm"]
                or (member["pid"] != root_pid and current["ppid"] != tree[member["pid"]][0])
            ):
                return False
            # Retain recovery intent after a refused/uncertain attempt; only proven exit is gone.
            return self._signal(member["pid"], signal.SIGSTOP) != "gone"

    def resume(self, pids: Optional[Iterable[int]] = None, *, timeout: float = 2.0) -> list[dict]:
        """SIGCONT paused jobs (all, or those whose root pid is in `pids`), re-checking every
        member's identity (pid, uid, start time) first. A member stays recorded until it is
        continued or verifiably gone: unverifiable (ps failed) jobs and members whose SIGCONT
        failed are kept for a retry and reported under 'failed'."""
        wanted = set(pids) if pids is not None else None
        targets = [job for job in self._read_paused() if wanted is None or job["pid"] in wanted]
        if not targets:
            return []  # nothing to do: stay read-only (no lock, no state directory)
        # ps runs before the lock so a slow process table never holds up other writers.
        fetched = {m["pid"] for job in targets for m in job["members"]}
        ids = self.identities(fetched)
        if ids is None:
            return []
        with self._lock(timeout):
            return self._resume_locked(wanted, ids, fetched)

    def _resume_locked(self, pids: Optional[set[int]], ids: dict[int, dict], fetched: set[int]) -> list[dict]:
        jobs = self._read_paused()
        targets = [job for job in jobs if pids is None or job["pid"] in pids]
        if not targets:
            return []
        missing = {m["pid"] for job in targets for m in job["members"]} - fetched
        if missing:  # a job paused between the ps read and the lock
            more = self.identities(missing)
            if more is None:
                return []
            ids = {**ids, **more}
        resumed, keep = [], []
        for job in jobs:
            if not any(job is target for target in targets):
                keep.append(job)
                continue
            sent, left = [], []
            for member in reversed(job["members"]):
                now = ids.get(member["pid"])
                if now is None or now["uid"] != self._uid or not same_start(member["startTime"], now["startTime"]):
                    continue  # gone, or the pid now belongs to another process: nothing to continue
                outcome = self._signal(member["pid"], signal.SIGCONT)
                if outcome == "sent":
                    sent.append(member["pid"])
                elif outcome == "failed":
                    left.append(member)
            resumed.append({**job, "resumed": sent, "failed": [m["pid"] for m in left]})
            if left:
                keep.append({**job, "members": [m for m in job["members"] if m in left]})
        self._write_paused(keep)
        return resumed

    def resume_overdue(self) -> list[dict]:
        """SIGCONT jobs whose pause deadline (resumeBy) has passed or whose pauser is gone, so the
        pause limit holds even when no watchdog is running. Read-only when nothing is paused."""
        jobs = self._read_paused()
        if not jobs:
            return []
        now = self._clock()
        pausers = {job["pauser"]["pid"] for job in jobs if job["pauser"]}
        ids = self.identities(pausers) if pausers else {}
        due = set()
        for job in jobs:
            pauser = job["pauser"]
            if now >= job["resumeBy"]:
                due.add(job["pid"])
            elif pauser and ids is not None and pauser["pid"] != self._pid:
                current = ids.get(pauser["pid"])
                if current is None or not same_start(pauser["startTime"], current["startTime"]):
                    due.add(job["pid"])
        return self.resume(due) if due else []


# ---------------------------------------------------------------------------------------------
# Snapshot block


def memory_block(
    state: dict,
    cfg: Optional[dict] = None,
    *,
    consumers: Optional[list] = None,
    paused: Optional[list] = None,
    models: Optional[list] = None,
    route_pair: Optional[dict] = None,
    route_live: bool = False,
) -> dict[str, Any]:
    level, reasons = classify(state, cfg)
    block: dict[str, Any] = {"level": level, "reasons": reasons}
    for key in STATE_KEYS:
        block[key] = state.get(key)
    block["consumers"] = list(consumers or [])
    block["paused"] = list(paused or [])
    block["suggestions"] = suggestions(
        block["consumers"], models, len(block["paused"]), route_pair=route_pair, route_live=route_live
    )
    block["sampledAt"] = state.get("sampledAt")
    return block


def unknown_block(now: Optional[float] = None, reason: str = "memory probes failed") -> dict[str, Any]:
    block: dict[str, Any] = {"level": "unknown", "reasons": [reason]}
    block.update(dict.fromkeys(STATE_KEYS))
    block.update({"consumers": [], "paused": [], "suggestions": [], "sampledAt": time.time() if now is None else now})
    return block


# ---------------------------------------------------------------------------------------------
# Watchdog


def _job_summary(job: dict) -> dict:
    summary = {"pid": job.get("pid"), "label": job.get("label"), "members": len(job.get("members") or [])}
    if job.get("failed"):
        summary["notContinued"] = list(job["failed"])  # still stopped; kept in paused.json for a retry
    return summary


class Watchdog:
    """Hysteresis over classified levels: pause registered jobs after `pause_after_seconds` of
    continuous critical, resume them after `resume_after_seconds` at watch or better, and never
    keep a job paused longer than `max_pause_seconds`. Notifies once per escalation (cooldown per
    level) and once on recovery to ok after a critical episode. tick() never raises."""

    TITLE = "AGIW memory"

    def __init__(
        self,
        clock: Optional[Callable[[], float]] = None,
        probes: Any = None,
        notifier: Optional[Callable[[str, str], Any]] = None,
        registry: Optional[Registry] = None,
        cfg: Optional[dict] = None,
        *,
        journal: Optional[Journal] = None,
    ):
        self.clock = clock or time.time
        self.probes = probes
        self.notifier = notifier
        self.registry = registry
        self.cfg = _cfg(cfg)
        if journal is None and registry is not None:
            journal = Journal(registry.root / "events.jsonl", self.clock)
        self.journal = journal
        self.level: Optional[str] = None
        self.reasons: list[str] = []
        self._critical_since: Optional[float] = None
        self._calm_since: Optional[float] = None
        self._last_notice: dict[str, float] = {}
        self._critical_episode = False
        self._exempt: set[tuple[int, str]] = set()
        self._last_pause_try: Optional[float] = None
        self._last_resume_try: Optional[float] = None
        self.startup_events = self._resume("startup")

    def _log(self, event: dict) -> None:
        if self.journal is not None:
            self.journal.write(event)

    def _notify(self, body: str) -> None:
        if self.notifier is None or not self.cfg.get("notifications", True):
            return
        try:
            self.notifier(self.TITLE, body)
        except Exception as exc:  # noqa: BLE001 - notifier is injected; a notice must never stop the watchdog
            _debug_once("watchdog-notify", exc)

    def _resume(self, why: str, pids: Optional[set[int]] = None, timeout: float = 2.0) -> list[dict]:
        if self.registry is None:
            return []
        try:
            if not self.registry.paused_jobs():
                return []
            resumed = self.registry.resume(pids, timeout=timeout)
        except Exception as exc:  # noqa: BLE001 - resume error leaves jobs untouched; a later tick retries
            _debug_once("watchdog-resume", exc)
            return []
        if not resumed:
            return []
        event = {"type": "resume", "why": why, "jobs": [_job_summary(job) for job in resumed]}
        self._log(event)
        return [event]

    def close(self, timeout: float = 2.0) -> list[dict]:
        """Resume everything we paused (monitor shutdown / end of `watch`)."""
        return self._resume("shutdown", timeout=timeout)

    def _body(self, level: str, reasons: list[str], state: dict) -> str:
        consumers = state.get("consumers")
        if not consumers and self.probes is not None and hasattr(self.probes, "consumers"):
            with contextlib.suppress(Exception):
                consumers = self.probes.consumers(gpu_alloc_bytes=state.get("gpuAllocBytes"))
        consumers = consumers or []
        paused = state.get("paused") or []
        tips = state.get("suggestions") or suggestions(consumers, state.get("models"), len(paused))
        parts = [f"Memory is {level}" + (f": {reasons[0]}." if reasons else ".")]
        if consumers:
            parts.append("Top: " + ", ".join(describe_consumer(row) for row in consumers[:2]) + ".")
        if tips:
            parts.append(tips[0] + ".")
        return " ".join(parts)

    def _probe_failed(self, now: Optional[float] = None) -> list[dict]:
        events: list[dict] = []
        if self.registry is not None:
            try:
                self._calm_since = None
                self._relief("unknown", self.clock() if now is None else now, events)
            except Exception as exc:  # noqa: BLE001 - keep the watchdog alive to retry relief on the next tick
                _debug_once("watchdog-tick", exc)
        return events

    def tick(self, state: Optional[dict] = None) -> list[dict]:
        events: list[dict] = []
        try:
            now = self.clock()
            if state is None:
                try:
                    state = self.probes.read() if self.probes is not None else {}
                except Exception as exc:  # noqa: BLE001 - any injected probe failure must still enforce the pause limit
                    _debug_once("watchdog-tick", exc)
                    return self._probe_failed(now)
            level, reasons = classify(state, self.cfg)
            previous = self.level
            if level != previous:
                event = {"type": "level", "from": previous, "to": level, "reasons": reasons[:4]}
                events.append(event)
                self._log(event)
            self.level, self.reasons = level, reasons

            if level == "critical":
                if self._critical_since is None:
                    self._critical_since = now
                self._critical_episode = True
            else:
                self._critical_since = None
            if level in ("ok", "watch"):
                if self._calm_since is None:
                    self._calm_since = now
                if now - self._calm_since >= self.cfg["resume_after_seconds"]:
                    # The episode ends only after sustained calm, not on one non-critical sample.
                    self._exempt.clear()
            else:
                self._calm_since = None

            self._notifications(level, previous, reasons, state, now, events)
            if self.registry is not None:
                self._relief(level, now, events)
        except Exception as exc:  # noqa: BLE001 - the guard loop must never crash; no action is taken on error
            _debug_once("watchdog-tick", exc)
        return events

    def _notifications(
        self, level: str, previous: Optional[str], reasons: list[str], state: dict, now: float, events: list[dict]
    ) -> None:
        if level in ("tight", "critical") and _RANK[level] > _RANK.get(previous or "ok", 0):
            last = self._last_notice.get(level)
            if last is None or now - last >= self.cfg["notify_cooldown_seconds"]:
                self._last_notice[level] = now
                body = self._body(level, reasons, state)
                self._notify(body)
                events.append({"type": "notify", "level": level, "body": body})
        if level == "ok" and previous not in (None, "ok") and self._critical_episode:
            self._critical_episode = False
            body = "Memory recovered: back to ok after a critical episode."
            self._notify(body)
            events.append({"type": "notify", "level": "ok", "body": body})

    def _relief(self, level: str, now: float, events: list[dict]) -> None:
        cfg = self.cfg
        if (
            level == "critical"
            and self._critical_since is not None
            and now - self._critical_since >= cfg["pause_after_seconds"]
            and (self._last_pause_try is None or now - self._last_pause_try >= 5.0)
            and self.registry.has_entries()
        ):
            self._last_pause_try = now
            try:
                jobs = self.registry.pause_all(exclude=self._exempt, max_pause_seconds=cfg["max_pause_seconds"])
            except Exception as exc:  # noqa: BLE001 - a failed pause is treated as no jobs paused
                _debug_once("watchdog-pause", exc)
                jobs = []
            if jobs:
                event = {"type": "pause", "level": level, "jobs": [_job_summary(job) for job in jobs]}
                events.append(event)
                self._log(event)
        try:
            paused = self.registry.paused_jobs()
        except Exception as exc:  # noqa: BLE001 - unreadable registry reads as nothing paused
            _debug_once("watchdog-paused-jobs", exc)
            paused = []
        if not paused:
            return
        # A member whose SIGCONT failed stays recorded; retry at most every 5 s, not every tick.
        if self._last_resume_try is not None and 0 <= now - self._last_resume_try < 5.0:
            return
        if self._calm_since is not None and now - self._calm_since >= cfg["resume_after_seconds"]:
            self._last_resume_try = now
            events.extend(self._resume("recovered"))
            return
        limit = cfg["max_pause_seconds"]
        overdue = {job["pid"] for job in paused if now - job["pausedAt"] >= limit}
        if not overdue:
            return
        self._last_resume_try = now
        resumed = self._resume("limit", overdue)
        if resumed:
            held = {(job["pid"], job["startTime"]) for job in paused if job["pid"] in overdue}
            # Not paused again in this episode, and (persisted, so a restarted or second watchdog
            # agrees) not for another `max_pause_seconds`: a job may be stopped at most half the time.
            self._exempt |= held
            with contextlib.suppress(Exception):
                self.registry.hold(held, limit)
            count = len(resumed[0]["jobs"])
            body = (
                f"{count} paused job{'s' if count != 1 else ''} resumed after the {limit / 60:.0f}-minute limit; "
                f"memory is still {level}."
            )
            self._notify(body)
            events.extend(resumed)
            events.append({"type": "notify", "level": level, "body": body})


# ---------------------------------------------------------------------------------------------
# Monitor facade


class Guard:
    """What the Inference Monitor holds: sample() -> (memory block, source row), never raises."""

    def __init__(
        self,
        *,
        cfg: Optional[dict] = None,
        probes: Any = None,
        registry: Optional[Registry] = None,
        notifier: Optional[Callable[[str, str], Any]] = None,
        clock: Optional[Callable[[], float]] = None,
        watchdog: bool = True,
        level_file: Optional[LevelFile] = None,
    ):
        # level_file: when given, every sample's kernel reading is published there for sandboxed
        # mem-guard callers (the monitor's sampler passes LevelFile(); off by default).
        self.level_file = level_file
        self.cfg = cfg if cfg is not None else load_config()
        # background: the sampler never waits on ps, simctl, vm_stat or statvfs.
        self.probes = probes if probes is not None else Probes(background=True)
        self.registry = registry if registry is not None else Registry()
        self.watchdog = None
        self._tick_lock = threading.Lock()
        self._closed = False
        if watchdog:
            # Notifications run off the sampler thread (osascript can take up to 5 s).
            self.watchdog = Watchdog(
                clock,
                self.probes,
                BackgroundNotifier(notifier if notifier is not None else OsascriptNotifier()),
                self.registry,
                self.cfg,
            )

    @staticmethod
    def _source(state: str, detail: str) -> dict:
        return {
            "id": "mem-guard",
            "label": "Memory guard",
            "state": state,
            "ageSeconds": 0.0 if state == "live" else None,
            "detail": detail,
        }

    def sample(
        self,
        gpu_alloc_bytes: Optional[int] = None,
        models: Optional[list] = None,
        *,
        route_pair: Optional[dict] = None,
        route_live: bool = False,
    ) -> tuple[dict, dict]:
        """route_pair / route_live: the Nisi edit pair and whether a route is running (see suggestions)."""
        try:
            state = self.probes.read(gpu_alloc_bytes)
            if self.level_file is not None:
                self.level_file.write(state)  # never raises; publishes sysctl readings only
            level, _reasons = classify(state, self.cfg)
            consumers = None
            if level != "ok":
                consumers = self.probes.consumers(models=models, gpu_alloc_bytes=state.get("gpuAllocBytes"))
            block = memory_block(
                state,
                self.cfg,
                consumers=consumers,
                paused=self.registry.paused(),
                models=models,
                route_pair=route_pair,
                route_live=route_live,
            )
            if self.watchdog is not None:
                with self._tick_lock:
                    events = [] if self._closed else self.watchdog.tick(block)
                if any(event.get("type") in ("pause", "resume") for event in events):
                    block["paused"] = self.registry.paused()
                    block["suggestions"] = suggestions(
                        block["consumers"], models, len(block["paused"]), route_pair=route_pair, route_live=route_live
                    )
            if block["level"] == "unknown":
                return block, self._source("unavailable", "macOS memory pressure is unreadable")
            return block, self._source("live", f"Memory {block['level']}")
        except Exception as exc:  # noqa: BLE001 - probes failed; report unknown/unavailable
            _debug_once("snapshot", exc)
            if self.watchdog is not None:
                with self._tick_lock:
                    if not self._closed:
                        self.watchdog._probe_failed()
            return unknown_block(), self._source("unavailable", "Memory probes failed")

    def close(self, timeout: float = 1.0) -> list[dict]:
        """Stop ticking and resume everything the watchdog paused; never raises.
        The registry fences new SIGSTOP callbacks and waits for any started callback to finish.
        `timeout` bounds each recovery file-lock wait, not an in-flight signal callback. Recovery
        records remain available if shutdown cannot finish resuming them."""
        self._closed = True
        try:
            self.registry.stop_pausing(timeout)
        except Exception as exc:  # noqa: BLE001 - close() never raises
            _debug_once("close-stop-pausing", exc)
        try:
            return self.watchdog.close(timeout) if self.watchdog is not None else []
        except Exception as exc:  # noqa: BLE001 - close() never raises
            _debug_once("close-watchdog", exc)
            return []


# ---------------------------------------------------------------------------------------------
# Claude Code hook


HOOK_TRIGGER_SUBSTRINGS = (
    "lms",
    "simctl",
    "Simulator",
    "iphonesimulator",
    "xcodebuild",
    "docker",
    "npm",
    "astra-review",
    "codex",
    "ollama",
    "mlx_lm",
    "Workflow",
    "Agent",
)
HOOK_NEEDS = {
    "model": (8 * GiB, "heavy"),
    "simulator": (4 * GiB, "heavy"),
    "build": (4 * GiB, "heavy"),
    "docker": (4 * GiB, "heavy"),
    "review": (1 * GiB, "light"),
    "agent": (1 * GiB, "light"),
}
_WRAPPERS = {
    "sudo",
    "env",
    "nohup",
    "time",
    "command",
    "exec",
    "nice",
    "caffeinate",
    "stdbuf",
    "then",
    "do",
    "else",
    "elif",
    "if",
    "while",
    "until",
    "!",
    "{",
    "}",
    "timeout",
    "gtimeout",
}
# Wrapper options that take a separate value (`nice -n 10`, `sudo --group staff`):
# the next word is skipped too, for the long name and the short one. `--opt=value` is one token.
_WRAPPER_VALUE_OPTIONS = {
    "sudo": {
        "-u",
        "-g",
        "-h",
        "-p",
        "-C",
        "-D",
        "-r",
        "-t",
        "-T",
        "-U",
        "-R",
        "--user",
        "--group",
        "--host",
        "--prompt",
        "--close-from",
        "--chdir",
        "--chroot",
        "--role",
        "--type",
        "--command-timeout",
        "--other-user",
    },
    "env": {"-u", "-C", "-P", "-S", "-a", "--unset", "--chdir", "--split-string", "--argv0"},
    "nice": {"-n", "--adjustment"},
    "timeout": {"-s", "-k", "--signal", "--kill-after"},
    "gtimeout": {"-s", "-k", "--signal", "--kill-after"},
    "caffeinate": {"-t", "-w"},
    "stdbuf": {"-i", "-o", "-e", "--input", "--output", "--error"},
    "time": {"-o", "-f", "--output", "--format"},
    "exec": {"-a"},
}
# xargs runs its operands as a command; GNU and BSD options that take a separate value.
_XARGS_VALUE_OPTIONS = set(
    "-a -d -E -I -J -L -n -P -R -S -s --arg-file --delimiter --max-args --max-chars --max-procs "
    "--process-slot-var".split()
)
# xcodebuild invocations that only print information and never build.
_XCODEBUILD_INFO = {
    "-version",
    "-list",
    "-showsdks",
    "-showBuildSettings",
    "-showdestinations",
    "-showTestPlans",
    "-help",
    "-usage",
    "-h",
    "--help",
}
_SHELLS = {"bash", "sh", "zsh", "dash"}
_DOCKER_VALUE_OPTIONS = {
    "--config",
    "--context",
    "-c",
    "--host",
    "-H",
    "--log-level",
    "-l",
    "--tlscacert",
    "--tlscert",
    "--tlskey",
}
_COMPOSE_VALUE_OPTIONS = {
    "--ansi",
    "--env-file",
    "--file",
    "-f",
    "--parallel",
    "--profile",
    "--project-directory",
    "--project-name",
    "-p",
    "--progress",
}
_DOCKER_FLAG_OPTIONS = {"--debug", "-D", "--tls", "--tlsverify", "--version", "-v"}
_COMPOSE_FLAG_OPTIONS = {"--all-resources", "--compatibility", "--dry-run", "--verbose", "--version"}
_DOCKER_RUN_VALUE_OPTIONS = set(
    "--add-host --annotation --attach -a --blkio-weight --blkio-weight-device --cap-add --cap-drop "
    "--cgroup-parent --cgroupns --cidfile --cpu-period --cpu-quota --cpu-rt-period --cpu-rt-runtime "
    "--cpu-shares -c --cpus --cpuset-cpus --cpuset-mems --device --device-cgroup-rule --device-read-bps "
    "--device-read-iops --device-write-bps --device-write-iops --dns --dns-option --dns-search --domainname "
    "--entrypoint --env -e --env-file --expose --gpus --group-add --health-cmd --health-interval "
    "--health-retries --health-start-interval --health-start-period --health-timeout --hostname -h "
    "--init-path --ip --ip6 --ipc --isolation --label -l --label-file --link --link-local-ip --log-driver "
    "--log-opt --mac-address --memory -m --memory-reservation --memory-swap --memory-swappiness --mount "
    "--name --network --network-alias --oom-score-adj --pid --pids-limit --platform --publish -p --pull "
    "--restart --runtime --security-opt --shm-size --stop-signal --stop-timeout --storage-opt --sysctl "
    "--tmpfs --ulimit --user -u --userns --uts --volume -v --volume-driver --volumes-from --workdir -w".split()
)
_DOCKER_RUN_FLAG_OPTIONS = set(
    "--detach -d --disable-content-trust --init --interactive -i --no-healthcheck --oom-kill-disable "
    "--privileged --publish-all -P --quiet -q --read-only --rm --sig-proxy --tty -t".split()
)
_COMPOSE_UP_VALUE_OPTIONS = set(
    "--attach --exit-code-from --no-attach --pull --scale --timeout -t --wait-timeout".split()
)
_COMPOSE_UP_FLAG_OPTIONS = set(
    "--abort-on-container-exit --abort-on-container-failure --always-recreate-deps --attach-dependencies "
    "--build --detach -d --force-recreate --menu --no-build --no-color --no-deps --no-log-prefix "
    "--no-recreate --no-start --quiet-build --quiet-pull --remove-orphans --renew-anon-volumes -V "
    "--timestamps --wait --watch -w --yes -y".split()
)
_COMPOSE_RUN_VALUE_OPTIONS = set(
    "--cap-add --cap-drop --entrypoint --env -e --env-from-file --label -l --name --publish -p --pull "
    "--user -u --volume -v --workdir -w".split()
)
_COMPOSE_RUN_FLAG_OPTIONS = set(
    "--build --detach -d --interactive -i --no-TTY -T --no-deps --quiet -q --quiet-build --quiet-pull "
    "--remove-orphans --rm --service-ports -P --tty -t --use-aliases".split()
)
# Subcommands that start containers: (value options, flag options, options may follow operands).
# `docker container <verb>` is normalised to `docker <verb>`. `create` starts nothing and is not here.
_DOCKER_START_VERBS = {
    "run": (_DOCKER_RUN_VALUE_OPTIONS, _DOCKER_RUN_FLAG_OPTIONS, False),
    "start": ({"--checkpoint", "--checkpoint-dir", "--detach-keys"}, {"--attach", "-a", "--interactive", "-i"}, True),
}
_COMPOSE_START_VERBS = {
    "up": (_COMPOSE_UP_VALUE_OPTIONS, _COMPOSE_UP_FLAG_OPTIONS, True),
    "run": (_COMPOSE_RUN_VALUE_OPTIONS, _COMPOSE_RUN_FLAG_OPTIONS, False),
    "start": (set(), set(), True),
    "restart": ({"--timeout", "-t"}, {"--no-deps"}, True),
}
# Lower-case raw-text words for every executable the Bash hook guards (see _may_be_guarded).
_HOOK_GUARDED_WORDS = (
    "docker",
    "lms",
    "simctl",
    "simulator",
    "xcodebuild",
    "npm",
    "astra-review",
    "codex",
    "ollama",
    "mlx_lm",
)
_ASSIGN = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*=")
_OPERATOR_CHARS = set("();<>|&")
_HEREDOC = re.compile(r"<<(-?)[ \t]*(?:'([^'\n]*)'|\"([^\"\n]*)\"|\\?([A-Za-z_][A-Za-z0-9_.-]*))")
_WORD_BREAK = set(" \t\r\n;&|()<>")


def _backtick_body(body: str) -> str:
    return body.replace("\\`", "`").replace("\\\\", "\\")


def _input_substitutions(text: str, nested: list[str]) -> Iterator[str]:
    """Only substitutions run inside expanding input. Literal lines are data."""
    end = quote = ""
    escaped = False
    level = start = 0
    for i, ch in enumerate(text):
        if escaped:
            escaped = False
        elif ch == "\\" and quote != "'":
            escaped = True
        elif not end:
            if ch == "`":
                end, start = ch, i + 1
            elif ch == "$" and text.startswith("$(", i):
                end, start = ")", i + 2
        elif quote:
            if ch == quote:
                quote = ""
        elif ch == end:
            if level:
                level -= 1
            if not level:
                body = text[start:i]
                if "`" in body:
                    nested.append(_backtick_body(body) if end == "`" else body)
                yield body
                end = ""
        elif end == ")" and ch == "(":
            level += 1
        elif end == ")" and ch in "'\"":
            quote = ch


_PRINT_BODY = re.compile(r"[^$`();&|<>*?\[\]{}~#\r\n]*")


def _printed_words(body: str) -> str:
    """Only fold literal arguments and simple printf string formats."""
    try:
        words = shlex.split(body)
    except ValueError:
        return ""
    if not words:
        return ""
    base, args = words[0].rsplit("/", 1)[-1], words[1:]
    if base == "echo":
        output = " ".join(args[1:] if args[:1] == ["-n"] else args)
    elif base == "printf" and args:
        if args[0] == "--" and len(args) > 1:
            args = args[1:]
        fmt = args[0].replace(r"\n", " ").replace(r"\t", " ")
        if "%" in fmt.replace("%s", ""):
            return ""
        width = fmt.count("%s")
        repeats = max(1, (len(args) - 2 + width) // width) if width else 1
        if repeats * len(fmt) > 64 << 10:
            return ""
        values = iter(args[1:])
        output = re.sub("%s", lambda _: next(values, ""), fmt * repeats)
    else:
        return ""
    return "" if any(ch in output for ch in "'\"\\") else output


def _shell_text(
    command: str, *, expand: bool = False, nested: Optional[list[str]] = None, printed: bool = False
) -> str:
    """The command without what bash never runs: comments (a '#' that starts an unquoted word, to
    the end of its line), heredoc bodies (up to the delimiter line) and backslash-newline line
    continuations. Quotes are kept for shlex; newlines still separate commands."""
    out: list[str] = []
    pending: list[tuple[str, bool, bool]] = []
    substitutions = []
    if nested is None:
        nested = []
    changed = False
    backtick = None
    quote_start = 0
    quote = ""  # "'", '"' or "$'"
    word_start = True
    i, n = 0, len(command)
    while i < n:
        ch = command[i]
        if quote == "'":
            out.append(ch)
            i += 1
            if ch == "'":
                quote, word_start = "", False
            continue
        if quote:  # '"' or "$'": a backslash escapes the next character
            if ch == "\\" and i + 1 < n:
                if not (quote == '"' and command[i + 1] == "\n"):
                    out.append(command[i : i + 2])
                i += 2
                continue
            out.append(ch)
            i += 1
            if ch == quote[-1]:
                if expand and quote == '"':
                    substitutions.extend(_input_substitutions(command[quote_start : i - 1], nested))
                quote, word_start = "", False
            continue
        if ch == "\\" and i + 1 < n:
            if command[i + 1] != "\n":
                out.append(command[i : i + 2])
                word_start = False
            i += 2
            continue
        if ch == "#" and word_start:
            end = command.find("\n", i)
            i = n if end < 0 else end
            continue
        if printed and (ch == "`" or command.startswith("$(", i)):
            start = i + (1 if ch == "`" else 2)
            end = _PRINT_BODY.match(command, start).end()
            if command.startswith("`" if ch == "`" else ")", end):
                output = _printed_words(command[start:end])
                if output:
                    out.append(output)
                    changed = True
                    word_start = False
                    i = end + 1
                    continue
        if expand and ch == "`":
            if backtick is None:
                backtick = i + 1
            else:
                nested.append(_backtick_body(command[backtick:i]))
                backtick = None
        if expand and command.startswith("<<<", i):
            out.append(" <<< ")
            i += 3
            word_start = True
            continue
        if ch == "<" and command.startswith("<<", i) and not command.startswith("<<<", i):
            match = _HEREDOC.match(command, i)
            if match:
                word = next(group for group in match.groups()[1:] if group is not None)
                unquoted = (
                    match.group(4) is not None
                    and "\\" not in match.group()
                    and (match.end() == n or command[match.end()] in _WORD_BREAK)
                )
                pending.append((word, match.group(1) == "-", unquoted))
                out.append(" ; ")
                i = match.end()
                word_start = True
                continue
        if ch == "\n":
            out.append(ch)
            i += 1
            word_start = True
            for word, strip_tabs, unquoted in pending:
                start = i
                while i < n:
                    end = command.find("\n", i)
                    line = command[i:] if end < 0 else command[i:end]
                    i = n if end < 0 else end + 1
                    if (line.lstrip("\t") if strip_tabs else line) == word:
                        break
                if expand and unquoted:
                    substitutions.extend(_input_substitutions(command[start:i], nested))
            pending = []
            continue
        if ch in "'\"":
            quote_start = i + 1
            quote = "$'" if ch == "'" and out and out[-1].endswith("$") else ch
            out.append(ch)
            i += 1
            word_start = False
            continue
        out.append(ch)
        i += 1
        word_start = ch in _WORD_BREAK
    if printed and not changed:
        return ""
    return "\n".join(["".join(out), *substitutions])


def _simple_commands(command: str, *, expand: bool = False, nested: Optional[list[str]] = None) -> Iterator[list[str]]:
    text = _shell_text(command, expand=expand, nested=nested).replace("\n", " ; ")
    lexer = shlex.shlex(text, posix=True, punctuation_chars=True)
    lexer.whitespace_split = True
    lexer.commenters = ""  # comments were removed above, the way bash reads them
    tokens = []
    for token in lexer:
        tokens.append(token)
        if len(tokens) > 4096:
            raise ValueError("hook command exceeds token limit")
    current: list[str] = []
    redirect = False
    for token in tokens:
        operator = token and all(ch in _OPERATOR_CHARS for ch in token)
        if redirect:
            redirect = False
            if not operator:
                continue
        if expand and token in ("<", ">", ">>", "<<<", "<>", ">|", ">&", "<&", "&>", "&>>"):
            if current and current[-1].isascii() and current[-1].isdigit():
                current.pop()
            redirect = True
            continue
        if operator:
            if current:
                yield current
            current = []
        else:
            current.append(token)
    if current:
        yield current


def _command_args(args: list[str], value_options: set[str]) -> list[str]:
    """Skip global options and their values, retaining the subcommand and its arguments."""
    index = 0
    while index < len(args) and args[index].startswith("-"):
        option = args[index]
        index += 1
        if option == "--":
            break
        if option in value_options:
            index += 1
        elif option.startswith("-") and not option.startswith("--"):
            for offset, char in enumerate(option[1:], 1):
                if "-" + char in value_options:
                    if offset == len(option) - 1:
                        index += 1
                    break
    return args[index:]


def _docker_client_help(
    args: list[str], value_options: set[str], flag_options: set[str], *, interspersed: bool = False
) -> bool:
    """Recognize declared client help roles; run operands begin container arguments."""
    index = 0
    while index < len(args):
        option = args[index]
        if option == "--":
            return False
        if not option.startswith("-"):
            if not interspersed:
                return False
            index += 1
            continue
        if option == "--help":
            return True
        name = option.split("=", 1)[0]
        if name in value_options:
            if "=" not in option:
                index += 1
                if index >= len(args):
                    raise ValueError("missing Docker option value")
        elif name in flag_options:
            pass
        elif option.startswith("-") and not option.startswith("--") and len(option) > 2:
            # Short flag clusters may end in a value flag with an attached value.
            for offset, char in enumerate(option[1:], 1):
                if "-" + char in value_options:
                    if offset == len(option) - 1:
                        index += 1
                        if index >= len(args):
                            raise ValueError("missing Docker option value")
                    break
                if "-" + char not in flag_options:
                    raise ValueError("unknown Docker option")
        else:
            # Unknown arity cannot establish that a later token is client help.
            raise ValueError("unknown Docker option")
        index += 1
    return False


def _docker_match(base: str, args: list[str]) -> Optional[tuple[str, str]]:
    values = _DOCKER_VALUE_OPTIONS if base == "docker" else _COMPOSE_VALUE_OPTIONS
    flags = _DOCKER_FLAG_OPTIONS if base == "docker" else _COMPOSE_FLAG_OPTIONS
    if _docker_client_help(args, values, flags):
        return None
    remaining = _command_args(args, _DOCKER_VALUE_OPTIONS if base == "docker" else _COMPOSE_VALUE_OPTIONS)
    if base == "docker" and remaining[:1] == ["container"]:
        # `docker container run` is `docker run`; the management command itself takes only --help.
        if _docker_client_help(remaining[1:], set(), set()):
            return None
        remaining = remaining[1:]
    if base == "docker" and remaining[:1] and remaining[0] in _DOCKER_START_VERBS:
        verb = remaining[0]
        value_options, flag_options, interspersed = _DOCKER_START_VERBS[verb]
        if _docker_client_help(
            remaining[1:],
            value_options | _DOCKER_VALUE_OPTIONS,
            flag_options | _DOCKER_FLAG_OPTIONS,
            interspersed=interspersed,
        ):
            return None
        return "docker " + verb, "docker"
    if base == "docker":
        if remaining[:1] != ["compose"]:
            return None
        if _docker_client_help(remaining[1:], _COMPOSE_VALUE_OPTIONS, _COMPOSE_FLAG_OPTIONS):
            return None
        remaining = _command_args(remaining[1:], _COMPOSE_VALUE_OPTIONS)
    if remaining[:1] and remaining[0] in _COMPOSE_START_VERBS:
        verb = remaining[0]
        value_options, flag_options, interspersed = _COMPOSE_START_VERBS[verb]
        if _docker_client_help(
            remaining[1:],
            value_options | _COMPOSE_VALUE_OPTIONS | _DOCKER_VALUE_OPTIONS,
            flag_options | _COMPOSE_FLAG_OPTIONS | _DOCKER_FLAG_OPTIONS,
            interspersed=interspersed,
        ):
            return None
        return ("docker compose " if base == "docker" else "docker-compose ") + verb, "docker"
    return None


def _env_words(text: str) -> list[str]:
    """Split env -S escapes without looking up environment variables."""
    words, word = [], []
    quote = ""
    started = False
    chars = iter(text)
    escapes = {"f": "\f", "n": "\n", "r": "\r", "t": "\t", "v": "\v", "_": " "}
    for ch in chars:
        if ch == "\\":
            ch = next(chars, "")
            if not ch:
                raise ValueError("incomplete env escape")
            if quote == "'" and ch not in ("'", "\\"):
                word.append("\\")
            elif not quote and ch == "c":
                break
            elif not quote and ch == "_":
                ch = " "
            else:
                word.append(escapes.get(ch, ch))
                started = True
                continue
        elif ch == quote:
            quote = ""
            continue
        elif not quote and ch in "'\"":
            quote, started = ch, True
            continue
        elif not quote and ch == "#" and not started:
            break
        if not quote and ch in " \t":
            if started:
                words.append("".join(word))
                word, started = [], False
        else:
            word.append(ch)
            started = True
    if quote:
        raise ValueError("incomplete env quote")
    if started:
        words.append("".join(word))
    return words


_Split = Callable[[str], list[str]]


def _match_simple(tokens: list[str], depth: int, expand: Optional[_Split]) -> Optional[tuple[str, str]]:
    i = 0
    while i < len(tokens):
        word = tokens[i].lstrip("`$")
        if not word or _ASSIGN.match(word):
            i += 1
            continue
        base = word.rsplit("/", 1)[-1]
        if base in _WRAPPERS:
            i += 1
            takes_value = _WRAPPER_VALUE_OPTIONS.get(base, set())
            while i < len(tokens) and tokens[i].startswith("-"):
                option = tokens[i]
                i += 1
                if option == "--":
                    break
                # getopt: in `-iuNAME`, the first letter that takes a value owns the rest.
                if not option.startswith("--") and len(option) > 2:
                    for offset, char in enumerate(option[1:], 1):
                        if "-" + char in takes_value:
                            option = "-" + option[offset:]
                            break
                if (
                    expand
                    and base == "env"
                    and (option.startswith("-S") or option.startswith("--split-string=") or option == "--split-string")
                ):
                    if option in ("-S", "--split-string"):
                        if i == len(tokens):
                            return None
                        operand = tokens[i]
                        i += 1
                    else:
                        operand = option[2:] if option.startswith("-S") else option.split("=", 1)[1]
                    words = expand(operand)
                    if depth >= 3 or len(words) + len(tokens) - i > 4096:
                        raise ValueError("hook command exceeds split-string limit")
                    return _match_simple(["env", *words, *tokens[i:]], depth + 1, expand)
                if option in takes_value:
                    i += 1  # `nice -n 10`, `timeout -s KILL`, `sudo -u NAME`
            if base in ("timeout", "gtimeout") and i < len(tokens):
                i += 1
            continue
        break
    if i >= len(tokens):
        return None
    base = tokens[i].lstrip("`$").rstrip("`").rsplit("/", 1)[-1]
    args = [arg.rstrip("`") for arg in tokens[i + 1 :]]
    plain = [arg for arg in args if not arg.startswith("-")]
    # Refusal labels contain known commands/actions only, never arbitrary arguments.
    if base in _SHELLS:
        for index, arg in enumerate(args[:-1]):
            if arg.startswith("-") and not arg.startswith("--") and "c" in arg:
                if depth >= 3:
                    raise ValueError("hook command exceeds shell depth limit")
                return _match_command(args[index + 1], depth + 1)
        return None
    # eval re-reads its joined operands as shell text; xargs runs its operands as a command.
    # Both nest like `sh -c` and share its depth limit.
    if base in ("eval", "xargs"):
        if base == "xargs":
            nested = _command_args(args, _XARGS_VALUE_OPTIONS)
        else:
            nested = args[1:] if args[:1] == ["--"] else args
        if not nested:
            return None
        if depth >= 3:
            raise ValueError("hook command exceeds shell depth limit")
        if base == "eval":
            return _match_command(" ".join(nested), depth + 1)
        return _match_simple(nested, depth + 1, expand)
    if base in ("docker", "docker-compose"):
        return _docker_match(base, args)
    # Other supported clients use help only to print information and exit.
    if "--help" in args or "-h" in args:
        return None
    if base == "xcodebuild" and any(arg in _XCODEBUILD_INFO for arg in args):
        return None  # -version, -list, -showsdks, -showBuildSettings ... print and exit
    if base == "lms" and (args[:1] == ["load"] or args[:2] == ["server", "start"]):
        return ("lms load" if args[:1] == ["load"] else "lms server start"), "model"
    if (base == "xcrun" and args[:2] == ["simctl", "boot"]) or (base == "simctl" and args[:1] == ["boot"]):
        return "simctl boot", "simulator"
    if base == "open":
        for flag, value in zip(args, args[1:]):
            app = value.rstrip("/").rsplit("/", 1)[-1]
            if (flag == "-a" and app in ("Simulator", "Simulator.app")) or (
                flag == "-b" and value == "com.apple.iphonesimulator"
            ):
                return "open Simulator", "simulator"
        return None
    if base == "xcodebuild":
        return "xcodebuild", "build"
    if base == "npm" and plain[:1] == ["ci"]:
        return "npm ci", "build"
    if base == "astra-review":
        return "astra-review", "review"
    if base == "codex" and "exec" in plain[:3]:
        return "codex exec", "review"
    if base == "ollama" and plain[:1] in (["run"], ["pull"]):
        return ("ollama run" if plain[:1] == ["run"] else "ollama pull"), "model"
    if base.startswith("mlx_lm") or (base.startswith("python") and any(a.startswith("mlx_lm") for a in args[:4])):
        return "mlx_lm", "model"
    return None


def _match_command(command: Any, depth: int = 0) -> Optional[tuple[str, str]]:
    if not isinstance(command, str):
        return None
    best = _match_pass(command, depth, None)
    # Quotes and backslashes vanish in the shell, so they must not hide the flag.
    plain = command.translate(str.maketrans("", "", "\\'\""))
    split_env = "-S" in plain or "--split-string" in plain
    # `env -iS` has no "-S" in it. S is a flag unless an earlier env letter took it as a value.
    split_env = split_env or ("env" in plain and re.search(r"(?:^|\s)-[^-\suCPa]+S", plain) is not None)
    if not split_env and not any(marker in command for marker in ("<", ">", "$(", "`")):
        return best
    # Preserve matches from both earlier parses.
    nested: list[str] = []
    passes = [(command, shlex.split, nested)]
    if split_env:
        passes.append((command, _env_words, nested))
    if "echo" in command or "printf" in command:
        printed = _shell_text(command, printed=True)
        if printed:
            passes.append((printed, shlex.split, []))
    for text, split, bodies in passes:
        try:
            bodies.clear()
            extra = _match_pass(text, depth, split, bodies)
        except ValueError:
            if best is None:
                raise
            continue
        if extra and (not best or HOOK_NEEDS[extra[1]][0] > HOOK_NEEDS[best[1]][0]):
            best = extra
    if nested:
        try:
            if depth >= 3:
                raise ValueError("hook command exceeds shell depth limit")
            extra = _match_command("\n".join(nested), depth + 1)
        except ValueError:
            if best is None:
                raise
        else:
            if extra and (not best or HOOK_NEEDS[extra[1]][0] > HOOK_NEEDS[best[1]][0]):
                best = extra
    return best


def _match_pass(
    command: str, depth: int, expand: Optional[_Split], nested: Optional[list[str]] = None
) -> Optional[tuple[str, str]]:
    if len(command) > 64 << 10:
        raise ValueError("hook command exceeds size limit")
    strongest = None
    for tokens in _simple_commands(command, expand=expand is not None, nested=nested):
        found = _match_simple(tokens, depth, expand)
        if found is not None and (strongest is None or HOOK_NEEDS[found[1]][0] > HOOK_NEEDS[strongest[1]][0]):
            strongest = found
    return strongest


def _may_be_guarded(command: str) -> bool:
    """Conservative raw-text check made before parsing: does any guarded executable's name appear,
    ignoring case, quotes and backslashes (so `d'o'cker` and `do\\cker` still count)?"""
    text = re.sub(r"[\"'\\]", "", command).lower()
    return any(word in text for word in _HOOK_GUARDED_WORDS)


def hook_match(payload: Any) -> Optional[tuple[str, str]]:
    """(what, category) for a PreToolUse payload the hook decides on, else None."""
    if not isinstance(payload, dict):
        return None
    tool = payload.get("tool_name")
    tool_input = payload.get("tool_input")
    tool_input = tool_input if isinstance(tool_input, dict) else {}
    if tool == "Bash":
        command = tool_input.get("command")
        # A command the parser rejects (quoting, token/size/nesting limits, unknown Docker option) is
        # refused only when its raw text could be guarded work; anything else is allowed, because
        # unrelated git/python/shell commands must not be blocked by a parser limitation.
        may_be_guarded = isinstance(command, str) and _may_be_guarded(command)
        try:
            return _match_command(command)
        except ValueError:
            if may_be_guarded:
                raise
            return None
    if tool == "mcp__Claude_Code_iOS_Simulator__control" and tool_input.get("action") == "launch":
        return "iOS Simulator app launch", "simulator"
    if tool == "mcp__Claude_Code_iOS_Simulator__build":
        return "iOS Simulator build", "build"
    if tool in ("Workflow", "Agent"):
        return f"a {tool} run", "agent"
    return None


def hook_decide(
    payload: Any,
    probes: Any,
    cfg: Optional[dict] = None,
    gpu: Optional[Callable[[], Optional[int]]] = None,
    publish: Optional[Callable[[dict], Any]] = None,
) -> Optional[tuple[Decision, str, list]]:
    """None to allow silently, else (refused decision, what, consumers). The GPU allocation is
    read only on the refusal path. The hook has no model list, so the local LLM server ranks by
    that Mac-wide figure, and describe_consumer labels it as every app's allocation, not the server's.
    `publish` (LevelFile.write) receives the reading: the hook runs outside the agent sandbox, so
    it can refresh level.json just before a sandboxed review asks mem-guard for admission."""
    match = hook_match(payload)
    if match is None:
        return None
    what, category = match
    need, kind = HOOK_NEEDS[category]
    state = probes.read()
    if publish is not None:
        with contextlib.suppress(Exception):
            publish(state)
    decision = admit(need, kind, state, cfg)
    if decision.level == "unknown":
        decision = dataclasses.replace(decision, allowed=False, reason="memory state unknown; guarded work refused")
    if decision.allowed:
        return None
    gpu_bytes = None
    if gpu is not None:
        with contextlib.suppress(Exception):
            gpu_bytes = _bytes_or_none(gpu())
    consumers = []
    with contextlib.suppress(Exception):
        consumers = probes.consumers(gpu_alloc_bytes=gpu_bytes) or []
    return decision, what, consumers


def hook_message(decision: Decision, what: str, consumers: list) -> str:
    tops = ", ".join(describe_consumer(row) for row in consumers[:3]) or "unknown (process list unreadable)"
    tips = suggestions(consumers)
    todo = tips[0] if tips else "quit or shut down something large you are not using"
    return (
        f"mem-guard refused `{what}` because {decision.reason}. Top consumers: {tops}. "
        f"What to do: {todo}, then retry; `mem-guard status` shows the details. Nothing was stopped or killed."
    )


# ---------------------------------------------------------------------------------------------
# CLI


def _default_gpu() -> Optional[int]:
    try:
        import gpu_probe

        gpu, _source = gpu_probe.mac_gpu()
        return _bytes_or_none((gpu or {}).get("allocatedBytes"))
    except (ImportError, OSError, ValueError, TypeError, AttributeError) as exc:
        _debug_once("gpu-probe", exc)
        return None


class Context:
    """Everything the CLI touches, injectable for tests."""

    def __init__(
        self,
        *,
        state_root: Optional[os.PathLike] = None,
        config_path: Optional[os.PathLike] = None,
        cfg: Optional[dict] = None,
        probes: Any = None,
        registry: Optional[Registry] = None,
        notifier: Optional[Callable[[str, str], Any]] = None,
        clock: Optional[Callable[[], float]] = None,
        sleep: Optional[Callable[[float], None]] = None,
        gpu: Optional[Callable[[], Optional[int]]] = None,
        stdin: Any = None,
        stdout: Any = None,
        stderr: Any = None,
    ):
        self.state_root = Path(state_root) if state_root is not None else STATE_ROOT
        self._config_path = config_path
        self._cfg = cfg
        self.clock = clock or time.time
        self.sleep = sleep or time.sleep
        self._probes = probes
        self._registry = registry
        self._notifier = notifier
        self.gpu = gpu or _default_gpu
        self.stdin = stdin if stdin is not None else sys.stdin
        self.stdout = stdout if stdout is not None else sys.stdout
        self.stderr = stderr if stderr is not None else sys.stderr

    @property
    def cfg(self) -> dict:
        if self._cfg is None:
            self._cfg = load_config(self._config_path)
        return self._cfg

    @property
    def level_file(self) -> LevelFile:
        max_age = self.cfg.get("level_file_max_age_seconds", DEFAULTS["level_file_max_age_seconds"])
        return LevelFile(self.state_root / "level.json", max_age=max_age, clock=self.clock)

    @property
    def probes(self) -> Any:
        if self._probes is None:
            # The CLI may run inside an agent sandbox: fall back to the level file, then memory_pressure.
            self._probes = Probes(level_file=self.level_file, memory_pressure=True)
        return self._probes

    @property
    def registry(self) -> Registry:
        if self._registry is None:
            self._registry = Registry(self.state_root, clock=self.clock)
        return self._registry

    @property
    def notifier(self) -> Callable[[str, str], Any]:
        if self._notifier is None:
            self._notifier = OsascriptNotifier()
        return self._notifier

    @property
    def journal(self) -> Journal:
        return Journal(self.state_root / "events.jsonl", self.clock)

    def out(self, text: str) -> None:
        self.stdout.write(text + "\n")


def _read_stdin(stream: Any, limit: int) -> Optional[bytes]:
    source = getattr(stream, "buffer", stream)
    data = source.read(limit + 1)
    if isinstance(data, str):
        data = data.encode("utf-8", "replace")
    return None if len(data) > limit else data


def _status_text(block: dict) -> str:
    lines = [f"Memory: {block['level'].upper()}"]
    lines += [f"  - {reason}" for reason in block["reasons"]]
    pressure = block.get("pressure")
    numbers = [
        f"RAM {gb(block.get('ramBytes'))}",
        f"pressure {PRESSURE_LABEL.get(pressure, '?')}",
        f"available {block['availablePercent']}%" if block.get("availablePercent") is not None else "available ?",
        f"swap {gb(block.get('swapUsedBytes'))} of {gb(block.get('swapTotalBytes'))}",
        f"compressor {gb(block.get('compressedBytes'))}",
        f"wired {gb(block.get('wiredBytes'))}",
        f"VM volume free {gb(block.get('vmFreeBytes'))}",
    ]
    if block.get("gpuAllocBytes") is not None:
        numbers.append(f"GPU allocation {gb(block['gpuAllocBytes'])}")
    lines.append(" | ".join(numbers))
    if block["consumers"]:
        lines.append("Consumers (approximate: shared pages count once per process):")
        lines += [f"  {describe_consumer(row)} in {row.get('processCount')} processes" for row in block["consumers"]]
    paused = block["paused"]
    lines.append(
        "Paused jobs: " + (", ".join(f"{job['label']} (pid {job['pid']})" for job in paused) if paused else "none")
    )
    if block["suggestions"]:
        lines.append("Suggestions:")
        lines += [f"  - {tip}" for tip in block["suggestions"]]
    return "\n".join(lines)


def _resume_overdue(ctx: Context, *, strict: bool = False) -> list[dict]:
    """Every CLI entry point enforces the pause limit itself: jobs past their deadline, or whose
    pauser (the monitor or `watch`) is gone, are resumed. Registry errors are best effort unless
    `strict` is set by the hook, where failed recovery must refuse guarded work."""
    try:
        resumed = ctx.registry.resume_overdue()
    except Exception as exc:
        _debug_once("resume-overdue", exc)
        if strict:
            raise
        return []
    if resumed:
        ctx.journal.write({"type": "resume", "why": "overdue", "jobs": [_job_summary(job) for job in resumed]})
    return resumed


def _read_and_publish(ctx: Context, gpu: Optional[int] = None) -> dict:
    """A probe read; a kernel (sysctl) reading is also published to level.json for callers inside
    agent sandboxes. Publishing is best effort and never raises (LevelFile.write)."""
    state = ctx.probes.read(gpu)
    ctx.level_file.write(state)  # writes only a state whose levelSource is 'sysctl'
    return state


def _cmd_status(ctx: Context, as_json: bool) -> int:
    gpu = ctx.gpu()
    state = _read_and_publish(ctx, gpu)
    level, _reasons = classify(state, ctx.cfg)
    consumers = ctx.probes.consumers(gpu_alloc_bytes=state.get("gpuAllocBytes")) if level != "ok" else None
    block = memory_block(state, ctx.cfg, consumers=consumers, paused=ctx.registry.paused())
    ctx.out(json.dumps(block, indent=2, allow_nan=False) if as_json else _status_text(block))
    return STATUS_EXIT.get(block["level"], 3)


def _source_note(state: dict) -> str:
    """Where the level came from, when it was not the kernel itself (inside an agent sandbox)."""
    source = state.get("levelSource") if isinstance(state, dict) else None
    if source == "level-file":
        age = _number_in(state.get("levelAgeSeconds"), 0, 86400)
        return (
            f" [level from level.json{f', {age:.0f} s old' if age is not None else ''}; the sysctls are refused here]"
        )
    if source == "memory_pressure":
        return " [availability from memory_pressure -Q only; the sysctls are refused here and level.json is not fresh]"
    return ""


def _cmd_admit(ctx: Context, need_gb: float, kind: Optional[str], wait: float, label: str) -> int:
    need = int(need_gb * GiB)
    if need_gb > 0 and need == 0:
        need = 1
    deadline = ctx.clock() + wait
    while True:
        state = _read_and_publish(ctx)
        decision = admit(need, kind, state, ctx.cfg)
        if not decision.allowed and decision.kind == "heavy" and _swap_only_tight(state, ctx.cfg):
            # Even --wait 0 collects a second sample in this process. A previous status or a
            # sandbox level-file reading cannot establish a quiet trend. Missing evidence refuses.
            first = state
            first_at = ctx.clock()
            ctx.sleep(SWAP_CONFIRM_SECONDS)
            state = _read_and_publish(ctx)
            last_at = ctx.clock()
            evidence = SwapEvidence(first, state, last_at - first_at, ctx.clock() - last_at)
            decision = admit(need, kind, state, ctx.cfg, swap_evidence=evidence)
        if decision.allowed:
            ctx.out(f"admitted: {decision.reason}{_source_note(state)}")
            return 0
        remaining = deadline - ctx.clock()
        if remaining <= 0:
            break
        ctx.sleep(min(2.0, remaining))
    ctx.journal.write(
        {
            "type": "refusal",
            "via": "admit",
            "label": label,
            "kind": decision.kind,
            "needBytes": decision.needBytes,
            "level": decision.level,
            "reason": decision.reason,
        }
    )
    ctx.out(f"refused: {decision.reason}{_source_note(state)}")
    return EXIT_REFUSED


def _cmd_watch(ctx: Context, interval: float, ticks: int) -> int:
    watchdog = Watchdog(ctx.clock, ctx.probes, ctx.notifier, ctx.registry, ctx.cfg, journal=ctx.journal)

    def show(events: list[dict]) -> None:
        for event in events:
            ctx.out(json.dumps(event, allow_nan=False, default=str))

    show(watchdog.startup_events)
    count = 0
    try:
        while True:
            state = _read_and_publish(ctx)
            level, _reasons = classify(state, ctx.cfg)
            consumers = None
            if _RANK.get(level, 1) >= 2:
                state["gpuAllocBytes"] = _bytes_or_none(ctx.gpu())
                consumers = ctx.probes.consumers(gpu_alloc_bytes=state["gpuAllocBytes"])
            show(watchdog.tick(memory_block(state, ctx.cfg, consumers=consumers, paused=ctx.registry.paused())))
            count += 1
            if ticks and count >= ticks:
                break
            ctx.sleep(interval)
    except KeyboardInterrupt:
        pass
    finally:
        show(watchdog.close())
    return 0


def _cmd_hook(ctx: Context) -> int:
    try:
        raw = _read_stdin(ctx.stdin, HOOK_MAX)
        if raw is None:
            raise ValueError("hook input exceeds limit")
        payload = json.loads(raw.decode("utf-8"))
        if not isinstance(payload, dict) or not isinstance(payload.get("tool_name"), str) or not payload["tool_name"]:
            raise ValueError("invalid hook payload")
        if payload["tool_name"] == "Bash":
            tool_input = payload.get("tool_input")
            command = tool_input.get("command") if isinstance(tool_input, dict) else None
            if not isinstance(command, str) or not command.strip():
                raise ValueError("invalid hook command")
        if hook_match(payload) is None:
            return 0
        _resume_overdue(ctx, strict=True)  # unrelated calls never touch the registry
        found = hook_decide(payload, ctx.probes, ctx.cfg, ctx.gpu, publish=ctx.level_file.write)
        if found is None:
            return 0
        decision, what, consumers = found
        ctx.journal.write(
            {
                "type": "refusal",
                "via": "hook",
                "label": what,
                "kind": decision.kind,
                "needBytes": decision.needBytes,
                "level": decision.level,
                "reason": decision.reason,
            }
        )
        ctx.stderr.write(hook_message(decision, what, consumers) + "\n")
        return 2
    except (Exception, KeyboardInterrupt):  # noqa: BLE001 - the hook refuses (exit 2) on any failure: fail-closed
        # Exception text can contain arguments or credentials; report only the failed boundary.
        with contextlib.suppress(Exception):
            ctx.stderr.write("mem-guard refused: hook check unavailable; check memory status and retry.\n")
        return 2


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="mem-guard", description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="command", required=True)
    status = sub.add_parser("status", help="level, reasons, numbers, consumers, paused jobs")
    status.add_argument("--json", action="store_true")
    admit_p = sub.add_parser("admit", help="exit 0 admitted, 75 refused")
    admit_p.add_argument("--need-gb", type=float, required=True)
    admit_p.add_argument("--kind", choices=("light", "heavy"))
    admit_p.add_argument("--wait", type=float, default=0.0)
    admit_p.add_argument("--label", default="")
    register = sub.add_parser("register", help="make a job we started pausable")
    register.add_argument("--pid", type=int, required=True)
    register.add_argument("--label", required=True)
    register.add_argument("--json", action="store_true", help="print the entry (or the error) as JSON")
    unregister = sub.add_parser("unregister", help="forget a job (resumes it first if paused)")
    unregister.add_argument("--pid", type=int, required=True)
    sub.add_parser("resume-all", help="SIGCONT everything mem-guard paused")
    sub.add_parser("resume-overdue", help="SIGCONT paused jobs past their limit or whose pauser is gone")
    watch = sub.add_parser("watch", help="foreground watchdog loop")
    watch.add_argument("--interval", type=float, default=2.0)
    watch.add_argument("--ticks", type=int, default=0, help=argparse.SUPPRESS)
    sub.add_parser("hook", help="Claude Code PreToolUse hook (reads JSON on stdin)")
    return parser


def _cmd_register(ctx: Context, args: argparse.Namespace) -> int:
    try:
        entry = ctx.registry.register(args.pid, args.label)
    except (RegistryError, OSError) as error:
        ctx.stderr.write(f"mem-guard: register failed: {error}\n")
        if args.json:
            ctx.out(json.dumps({"ok": False, "error": _clean_text(str(error), 300)}))
        return 1
    if args.json:
        ctx.out(
            json.dumps(
                {
                    "ok": True,
                    "pid": entry["pid"],
                    "startTime": entry["startTime"],
                    "comm": entry["comm"],
                    "label": entry["label"],
                }
            )
        )
    else:
        ctx.out(f"registered pid {entry['pid']} ({entry['label']})")
    return 0


def _cmd_unregister(ctx: Context, args: argparse.Namespace) -> int:
    try:
        removed = ctx.registry.unregister(args.pid)
    except (RegistryError, OSError) as error:
        ctx.stderr.write(f"mem-guard: unregister failed: {error}\n")
        return 1
    ctx.out(f"unregistered pid {args.pid}" if removed else f"pid {args.pid} was not registered")
    return 0


def _cmd_resume_all(ctx: Context) -> int:
    try:
        resumed = ctx.registry.resume()
    except (RegistryError, OSError) as error:
        ctx.stderr.write(f"mem-guard: resume failed: {error}\n")
        return 1
    if resumed:
        ctx.journal.write({"type": "resume", "why": "manual", "jobs": [_job_summary(job) for job in resumed]})
    ctx.out(f"resumed {len(resumed)} paused job{'s' if len(resumed) != 1 else ''}")
    stuck = [pid for job in resumed for pid in job.get("failed") or []]
    if stuck:
        ctx.stderr.write(
            f"mem-guard: could not continue {len(stuck)} process{'es' if len(stuck) != 1 else ''} "
            f"({', '.join(map(str, stuck[:10]))}); they stay recorded, run resume-all again\n"
        )
        return 1
    return 0


def main(argv: Optional[list[str]] = None, ctx: Optional[Context] = None) -> int:
    argv = list(sys.argv[1:] if argv is None else argv)
    ctx = ctx or Context()
    if argv[:1] == ["hook"]:
        return _cmd_hook(ctx)  # before argparse: a hook must never exit 2 on a usage error
    args = _parser().parse_args(argv)
    if args.command in ("status", "admit", "register", "unregister", "resume-overdue"):
        resumed = _resume_overdue(ctx)
        if args.command == "resume-overdue":
            ctx.out(f"resumed {len(resumed)} overdue paused job{'s' if len(resumed) != 1 else ''}")
            return 0
    if args.command == "status":
        return _cmd_status(ctx, args.json)
    if args.command == "admit":
        if not 0 <= args.need_gb <= 4096 or not 0 <= args.wait <= 86400 or not math.isfinite(args.need_gb):
            ctx.stderr.write("mem-guard: --need-gb must be 0..4096 and --wait 0..86400\n")
            return 2
        return _cmd_admit(ctx, args.need_gb, args.kind, args.wait, _clean_text(args.label, 80))
    if args.command == "register":
        return _cmd_register(ctx, args)
    if args.command == "unregister":
        return _cmd_unregister(ctx, args)
    if args.command == "resume-all":
        return _cmd_resume_all(ctx)
    if args.command == "watch":
        return _cmd_watch(ctx, max(0.5, min(args.interval, 3600.0)), max(0, args.ticks))
    return 2


if __name__ == "__main__":
    sys.exit(main())
