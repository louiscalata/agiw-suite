"""macOS memory and process probes, parsers and the sandbox level file."""

from __future__ import annotations

import os
import re
from typing import TYPE_CHECKING, Any, Callable, Optional

if TYPE_CHECKING:
    import mem_guard as _guard

DEFAULTS = _guard.DEFAULTS

VM_PATH = "/System/Volumes/VM"


STATE_KEYS = (
    "pressure",
    "availablePercent",
    "ramBytes",
    "swapUsedBytes",
    "swapTotalBytes",
    "compressedBytes",
    "wiredBytes",
    "vmFreeBytes",
    "gpuAllocBytes",
)


_VM_PAGE = re.compile(r"page size of (\d{1,7}) bytes")
_VM_LINE = re.compile(r'^"?([A-Za-z][A-Za-z -]{0,60})"?:\s+(\d{1,20})\.?\s*$', re.MULTILINE)


def parse_vm_stat(text: str, page_size: Optional[int] = None) -> dict[str, Optional[int]]:
    """vm_stat output -> page size, memory occupancy and cumulative swap I/O (unknown -> None).
    The header's page size wins; `page_size` (hw.pagesize) is the fallback."""
    _vm_line = _guard._VM_LINE
    _vm_page = _guard._VM_PAGE

    header = _vm_page.search(text or "")
    page = int(header.group(1)) if header else page_size
    if type(page) is not int or page < 4096 or page > 65536 or page & (page - 1):
        raise ValueError("vm_stat page size missing or implausible")
    pages = {name.strip(): int(count) for name, count in _vm_line.findall(text)}

    def as_bytes(name: str) -> Optional[int]:
        count = pages.get(name)
        return count * page if count is not None and count < 1 << 40 else None

    return {
        "pageSize": page,
        "compressedBytes": as_bytes("Pages occupied by compressor"),
        "wiredBytes": as_bytes("Pages wired down"),
        "freeBytes": as_bytes("Pages free"),
        "swapInBytes": as_bytes("Swapins"),
        "swapOutBytes": as_bytes("Swapouts"),
    }


_SWAP_TEXT = re.compile(r"total\s*=\s*([\d.]+)([KMGT]?)\s+used\s*=\s*([\d.]+)([KMGT]?)")
_UNIT = {"": 1, "K": 1 << 10, "M": 1 << 20, "G": 1 << 30, "T": 1 << 40}


def parse_swapusage_text(text: str) -> tuple[int, int]:
    """`sysctl -n vm.swapusage` text -> (totalBytes, usedBytes)."""
    _swap_text = _guard._SWAP_TEXT
    _unit = _guard._UNIT

    match = _swap_text.search(text or "")
    if not match:
        raise ValueError("unrecognised vm.swapusage text")
    total = int(round(float(match.group(1)) * _unit[match.group(2)]))
    used = int(round(float(match.group(3)) * _unit[match.group(4)]))
    if not 0 <= used <= total + (1 << 20) or total > 1 << 50:
        raise ValueError("implausible swap numbers")
    return total, min(used, total)


def parse_xsw_usage(raw: bytes) -> tuple[int, int]:
    """struct xsw_usage {u64 total, u64 avail, u64 used, u32 pagesize, u32 encrypted} -> (total, used)."""
    struct = _guard.struct

    if raw is None or len(raw) < 32:
        raise ValueError("short xsw_usage")
    total, _avail, used, _page, _enc = struct.unpack_from("=QQQIi", raw)
    if used > total or total > 1 << 50:
        raise ValueError("implausible swap numbers")
    return total, used


_PS_ROW = re.compile(r"^\s*(\d{1,10})\s+(\d{1,12})\s+(.+?)\s*$")


def parse_ps(text: str) -> list[tuple[int, int, str]]:
    """`ps -axo pid=,rss=,comm=` -> [(pid, residentBytes, comm)] (rss is in KiB)."""
    _ps_row = _guard._PS_ROW

    rows = []
    for line in (text or "").splitlines()[:20000]:
        match = _ps_row.match(line)
        if match:
            rows.append((int(match.group(1)), int(match.group(2)) * 1024, match.group(3)))
    return rows


def parse_simctl_booted(text: str) -> list[str]:
    """`xcrun simctl list devices booted -j` -> booted device names."""
    _clean_text = _guard._clean_text
    json = _guard.json

    data = json.loads(text)
    names = []
    for devices in (data.get("devices") or {}).values():
        for device in devices if isinstance(devices, list) else []:
            if isinstance(device, dict) and device.get("state") == "Booted":
                name = _clean_text(device.get("name"), 60)
                if name:
                    names.append(name)
    return names[:16]


_PROC_PIDTBSDINFO = 3
_PROC_PIDT_SHORTBSDINFO = 13
_PROC_PIDPATHINFO_MAXSIZE = 4096
SSTOP = 4  # pbi_status of a stopped (SIGSTOP) process


class LibProc:
    """The process table through /usr/lib/libproc.dylib (ctypes). Agent sandboxes refuse /bin/ps but
    allow proc_listallpids, proc_pidinfo and proc_pidpath: PROC_PIDT_SHORTBSDINFO (ppid, uid, pgid,
    status) answers for every process, PROC_PIDTBSDINFO (start time) and proc_pidpath for the
    caller's own. Methods return ('ok', value), ('gone', None) or ('denied', None); only ESRCH is
    'gone' (a zombie reads as gone too), every other failure is 'denied'. Construction raises when
    the library or the struct layout is not what this code expects; callers then use ps."""

    def __init__(self, path: str = "/usr/lib/libproc.dylib"):
        import ctypes

        lib = ctypes.CDLL(path, use_errno=True)
        lib.proc_listallpids.argtypes = [ctypes.c_void_p, ctypes.c_int]
        lib.proc_listallpids.restype = ctypes.c_int
        lib.proc_pidinfo.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_uint64, ctypes.c_void_p, ctypes.c_int]
        lib.proc_pidinfo.restype = ctypes.c_int
        lib.proc_pidpath.argtypes = [ctypes.c_int, ctypes.c_void_p, ctypes.c_uint32]
        lib.proc_pidpath.restype = ctypes.c_int
        u32 = ctypes.c_uint32

        class Short(ctypes.Structure):  # struct proc_bsdshortinfo
            _fields_ = [
                ("pid", u32),
                ("ppid", u32),
                ("pgid", u32),
                ("status", u32),
                ("comm", ctypes.c_char * 16),
                ("flags", u32),
                ("uid", u32),
                ("gid", u32),
                ("ruid", u32),
                ("rgid", u32),
                ("svuid", u32),
                ("svgid", u32),
                ("rfu", u32),
            ]

        class Bsd(ctypes.Structure):  # struct proc_bsdinfo
            _fields_ = [
                ("flags", u32),
                ("status", u32),
                ("xstatus", u32),
                ("pid", u32),
                ("ppid", u32),
                ("uid", u32),
                ("gid", u32),
                ("ruid", u32),
                ("rgid", u32),
                ("svuid", u32),
                ("svgid", u32),
                ("rfu", u32),
                ("comm", ctypes.c_char * 16),
                ("name", ctypes.c_char * 32),
                ("nfiles", u32),
                ("pgid", u32),
                ("pjobc", u32),
                ("tdev", u32),
                ("tpgid", u32),
                ("nice", ctypes.c_int32),
                ("start_sec", ctypes.c_uint64),
                ("start_usec", ctypes.c_uint64),
            ]

        if ctypes.sizeof(Short) != 64 or ctypes.sizeof(Bsd) != 136:
            raise OSError("unexpected proc_bsdinfo layout")
        self._ctypes, self._lib, self._Short, self._Bsd = ctypes, lib, Short, Bsd

    def _info(self, pid: int, flavor: int, struct_type: Any) -> tuple[str, Any]:
        _pid_max = _guard._PID_MAX
        errno = _guard.errno

        ctypes = self._ctypes
        if type(pid) is not int or not 0 < pid <= _pid_max:
            return "gone", None
        info = struct_type()
        ctypes.set_errno(0)
        size = self._lib.proc_pidinfo(pid, flavor, 0, ctypes.byref(info), ctypes.sizeof(info))
        if size == ctypes.sizeof(info) and info.pid == pid:
            return "ok", info
        return ("gone" if ctypes.get_errno() == errno.ESRCH else "denied"), None

    def pids(self) -> Optional[list[int]]:
        """Every pid, or None when the list cannot be read."""
        ctypes = self._ctypes
        for _ in range(4):
            count = self._lib.proc_listallpids(None, 0)
            if count <= 0:
                return None
            capacity = min(count + 256, 1 << 20)
            buf = (ctypes.c_int * capacity)()
            got = self._lib.proc_listallpids(buf, ctypes.sizeof(buf))
            if got <= 0:
                return None
            if got < capacity:  # a full buffer may have been truncated: read again, larger
                return [buf[i] for i in range(got) if buf[i] > 0]
        return None

    def short(self, pid: int) -> tuple[str, Optional[tuple[int, int, int, int]]]:
        """(ppid, uid, pgid, status)."""
        _proc_pidt_shortbsdinfo = _guard._PROC_PIDT_SHORTBSDINFO

        state, info = self._info(pid, _proc_pidt_shortbsdinfo, self._Short)
        return state, ((info.ppid, info.uid, info.pgid, info.status) if info is not None else None)

    def bsd(self, pid: int) -> tuple[str, Optional[tuple[int, int, int, str]]]:
        """(ppid, uid, start time in epoch seconds, 16-character kernel comm)."""
        _proc_pidtbsdinfo = _guard._PROC_PIDTBSDINFO

        state, info = self._info(pid, _proc_pidtbsdinfo, self._Bsd)
        if info is None:
            return state, None
        return state, (info.ppid, info.uid, int(info.start_sec), info.comm.decode("utf-8", "replace"))

    def path(self, pid: int) -> Optional[str]:
        """The executable's path (proc_pidpath), or None."""
        _proc_pidpathinfo_maxsize = _guard._PROC_PIDPATHINFO_MAXSIZE

        ctypes = self._ctypes
        buf = ctypes.create_string_buffer(_proc_pidpathinfo_maxsize)
        size = self._lib.proc_pidpath(pid, buf, _proc_pidpathinfo_maxsize)
        if size <= 0:
            return None
        return buf.raw[:size].decode("utf-8", "replace")


LEVEL_FILE_MAX = 4 << 10
_LEVEL_FIELDS = ("pressure", "availablePercent", "ramBytes", "swapUsedBytes", "swapTotalBytes")


class LevelFile:
    """level.json in the mem-guard state directory: the kernel's memory numbers as last read by a
    process allowed to read them (the monitor's sampler, an unsandboxed `mem-guard status`), for
    callers inside agent sandboxes that refuse the memorystatus and swap sysctls. Advisory only: it is
    read only when it is a regular file owned by the caller with no group or other permission bits,
    opened without following a symlink, written from sysctl readings (never from another level
    file) and at most `max_age` seconds old. write() and read() never raise."""

    def __init__(
        self,
        path: Optional[os.PathLike] = None,
        *,
        max_age: float = DEFAULTS["level_file_max_age_seconds"],
        clock: Optional[Callable[[], float]] = None,
        uid: Optional[int] = None,
    ):
        state_root = _guard.STATE_ROOT
        path_type = _guard.Path
        os = _guard.os
        time = _guard.time

        self.path = path_type(path) if path is not None else state_root / "level.json"
        self.max_age = float(max_age)
        self._clock = clock or time.time
        self._uid = os.getuid() if uid is None else uid

    def write(self, state: Any) -> bool:
        """Publish the kernel reading in `state` (only a state whose levelSource is 'sysctl')."""
        _debug_once = _guard._debug_once
        _dumps = _guard._dumps
        _ensure_private_dir = _guard._ensure_private_dir
        _level_fields = _guard._level_fields
        _write_all = _guard._write_all
        contextlib = _guard.contextlib
        os = _guard.os
        secrets = _guard.secrets

        try:
            if not isinstance(state, dict) or state.get("levelSource") != "sysctl":
                return False
            record: dict[str, Any] = {
                "schemaVersion": 1,
                "source": "sysctl",
                "writtenAt": round(self._clock(), 3),
                "pid": os.getpid(),
            }
            record.update(_level_fields(state))
            if record["pressure"] is None and record["availablePercent"] is None:
                return False
            directory = self.path.parent
            _ensure_private_dir(directory, self._uid)
            tmp = directory / f".{self.path.name}.{os.getpid()}.{secrets.token_hex(4)}.tmp"
            fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
            try:
                try:
                    _write_all(fd, _dumps(record))
                finally:
                    os.close(fd)
                os.replace(tmp, self.path)
            finally:
                with contextlib.suppress(FileNotFoundError):
                    os.unlink(tmp)
            return True
        except (OSError, ValueError, TypeError) as exc:
            _debug_once("record-write", exc)
            return False

    def read(self) -> Optional[dict]:
        """{pressure, availablePercent, ramBytes, swapUsedBytes, swapTotalBytes, ageSeconds} or None."""
        level_file_max = _guard.LEVEL_FILE_MAX
        _level_fields = _guard._level_fields
        _number_in = _guard._number_in
        json = _guard.json
        os = _guard.os
        stat = _guard.stat

        try:
            fd = os.open(self.path, os.O_RDONLY | os.O_NOFOLLOW | getattr(os, "O_NONBLOCK", 0))
        except OSError:
            return None
        try:
            info = os.fstat(fd)
            if (
                not stat.S_ISREG(info.st_mode)
                or info.st_uid != self._uid
                or info.st_mode & 0o077
                or info.st_size > level_file_max
            ):
                return None
            data = os.read(fd, level_file_max + 1)
            if len(data) > level_file_max:
                return None
            raw = json.loads(data.decode("utf-8"))
        except (OSError, ValueError, RecursionError):
            return None
        finally:
            os.close(fd)
        if not isinstance(raw, dict) or raw.get("schemaVersion") != 1 or raw.get("source") != "sysctl":
            return None
        written = _number_in(raw.get("writtenAt"), 0, 1 << 40)
        if written is None:
            return None
        age = self._clock() - written
        if not -1.0 <= age <= self.max_age:  # stale, or written by a clock ahead of ours
            return None
        level = _level_fields(raw)
        if level["pressure"] is None and level["availablePercent"] is None:
            return None
        level["ageSeconds"] = max(0.0, age)
        return level


def _level_fields(source: dict) -> dict[str, Any]:
    pressure_label = _guard.PRESSURE_LABEL
    gib = _guard.GiB
    _bytes_or_none = _guard._bytes_or_none
    _int_in = _guard._int_in

    pressure = _int_in(source.get("pressure"), 1, 4)
    return {
        "pressure": pressure if pressure in pressure_label else None,
        "availablePercent": _int_in(source.get("availablePercent"), 0, 100),
        "ramBytes": _int_in(source.get("ramBytes"), gib // 4, 1 << 50),
        "swapUsedBytes": _bytes_or_none(source.get("swapUsedBytes")),
        "swapTotalBytes": _bytes_or_none(source.get("swapTotalBytes")),
    }


_MEMORY_PRESSURE = re.compile(r"System-wide memory free percentage:\s*(\d{1,3})%")


class Probes:
    """Read-only memory probes. Every failure becomes None; nothing here raises to callers.

    background=True (the monitor): the slow probes (vm_stat, statvfs, ps, simctl) are refreshed on
    short-lived daemon threads and a call returns the latest value at once, so the 1 Hz sampler
    never waits on a subprocess. The CLI keeps the default, synchronous reads.

    When neither the pressure level nor the availability sysctl answers (an agent sandbox), read()
    falls back to `level_file` (a fresh LevelFile) and then, with memory_pressure=True, to
    `memory_pressure -Q` for the availability alone. state['levelSource'] says which answered:
    'sysctl', 'level-file', 'memory_pressure' or None. Both fallbacks are off unless asked for (the
    CLI's Context turns them on; the monitor, which can read the sysctls, does not need them)."""

    VM_STAT_EVERY = 5.0
    VM_FREE_EVERY = 10.0
    CONSUMERS_EVERY = 10.0
    SIMULATORS_EVERY = 30.0
    CLI_RETRY = 30.0

    def __init__(
        self,
        *,
        sysctl: Optional[Callable[[str, int], Optional[bytes]]] = None,
        runner: Optional[Callable[..., Any]] = None,
        statvfs: Optional[Callable[[str], Any]] = None,
        clock: Optional[Callable[[], float]] = None,
        wall: Optional[Callable[[], float]] = None,
        vm_path: str = VM_PATH,
        background: bool = False,
        level_file: Optional[LevelFile] = None,
        memory_pressure: bool = False,
    ):
        _ctypes_sysctl = _guard._ctypes_sysctl
        os = _guard.os
        subprocess = _guard.subprocess
        threading = _guard.threading
        time = _guard.time

        self._level_file = level_file
        self._memory_pressure = memory_pressure
        self._sysctl = sysctl if sysctl is not None else _ctypes_sysctl
        self._runner = runner or subprocess.run
        self._statvfs = statvfs or os.statvfs
        self._clock = clock or time.monotonic
        self._wall = wall or time.time
        self._vm_path = vm_path
        self._background = background
        self._cache: dict[str, tuple[float, Any]] = {}
        self._pending: set[str] = set()
        self._pending_lock = threading.Lock()
        self._grouped: Optional[tuple[Any, list[dict]]] = None  # (the ps rows it was built from, groups)
        self._cli_failed: dict[str, float] = {}
        self._ram: Optional[int] = None
        self._page: Optional[int] = None

    # -- sysctl ---------------------------------------------------------------------------
    def _raw(self, name: str, size: int) -> Optional[bytes]:
        _debug_once = _guard._debug_once

        try:
            raw = self._sysctl(name, size)
            return raw if isinstance(raw, (bytes, bytearray)) and raw else None
        except Exception as exc:  # noqa: BLE001 - injected sysctl may raise anything; read as unknown
            _debug_once("sysctl-read", exc)
            return None

    def _cli(self, name: str) -> Optional[str]:
        _run = _guard._run

        now = self._clock()
        failed = self._cli_failed.get(name)
        if failed is not None and now - failed < self.CLI_RETRY:
            return None
        out = _run(self._runner, ["/usr/sbin/sysctl", "-n", name], 2.0)
        if out is None or len(out) > 4096:
            self._cli_failed[name] = now
            return None
        self._cli_failed.pop(name, None)
        return out.strip()

    def _int(self, name: str) -> Optional[int]:
        re = _guard.re
        sys = _guard.sys

        raw = self._raw(name, 8)
        if raw is not None and len(raw) in (4, 8):
            return int.from_bytes(bytes(raw), sys.byteorder, signed=len(raw) == 4)
        text = self._cli(name)
        if text and re.fullmatch(r"-?\d{1,20}", text):
            return int(text)
        return None

    def pressure(self) -> Optional[int]:
        pressure_label = _guard.PRESSURE_LABEL

        value = self._int("kern.memorystatus_vm_pressure_level")
        return value if value in pressure_label else None

    def available_percent(self) -> Optional[int]:
        _int_in = _guard._int_in

        return _int_in(self._int("kern.memorystatus_level"), 0, 100)

    def ram_bytes(self) -> Optional[int]:
        gib = _guard.GiB
        _int_in = _guard._int_in

        if self._ram is None:
            self._ram = _int_in(self._int("hw.memsize"), gib // 4, 1 << 50)
        return self._ram

    def page_size(self) -> Optional[int]:
        _int_in = _guard._int_in

        if self._page is None:
            self._page = _int_in(self._int("hw.pagesize"), 4096, 65536)
        return self._page

    def swap(self) -> Optional[tuple[int, int]]:
        parse_swapusage_text = _guard.parse_swapusage_text
        parse_xsw_usage = _guard.parse_xsw_usage

        raw = self._raw("vm.swapusage", 32)
        if raw is not None:
            try:
                return parse_xsw_usage(bytes(raw))
            except ValueError:
                pass
        text = self._cli("vm.swapusage")
        if not text:
            return None
        try:
            return parse_swapusage_text(text)
        except ValueError:
            return None

    # -- cached slow probes -----------------------------------------------------------------
    def _cached(self, key: str, every: float, fn: Callable[[], Any]) -> Any:
        _debug_once = _guard._debug_once

        now = self._clock()
        hit = self._cache.get(key)
        if hit is not None and 0 <= now - hit[0] < every:
            return hit[1]
        if self._background:
            self._refresh(key, fn)
            return hit[1] if hit is not None else None  # the latest value; a fresh one follows
        try:
            value = fn()
        except Exception as exc:  # noqa: BLE001 - a failing probe reads as unknown
            _debug_once("probe-sync", exc)
            value = None
        self._cache[key] = (now, value)
        return value

    def _refresh(self, key: str, fn: Callable[[], Any]) -> None:
        _debug_once = _guard._debug_once
        threading = _guard.threading

        with self._pending_lock:
            if key in self._pending:
                return
            self._pending.add(key)

        def run() -> None:
            try:
                value = fn()
            except Exception as exc:  # noqa: BLE001 - a failing probe reads as unknown
                _debug_once("probe-bg", exc)
                value = None
            with self._pending_lock:
                self._cache[key] = (self._clock(), value)
                self._pending.discard(key)

        try:
            threading.Thread(target=run, name=f"mem-guard-{key}", daemon=True).start()
        except RuntimeError as exc:
            _debug_once("probe-thread", exc)
            with self._pending_lock:
                self._pending.discard(key)

    def settle(self, timeout: float = 5.0) -> bool:
        """Wait until no background refresh is in flight (tests and the first status read)."""
        time = _guard.time

        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            with self._pending_lock:
                if not self._pending:
                    return True
            time.sleep(0.005)
        return False

    def vm_stat(self) -> Optional[dict]:
        def read() -> Optional[dict]:
            _vm_page = _guard._VM_PAGE
            _run = _guard._run
            parse_vm_stat = _guard.parse_vm_stat

            out = _run(self._runner, ["/usr/bin/vm_stat"], 2.0)
            if out is None:
                return None
            fallback = None if _vm_page.search(out) else self.page_size()
            return parse_vm_stat(out, fallback)

        return self._cached("vm_stat", self.VM_STAT_EVERY, read)

    def vm_free(self) -> Optional[int]:
        def read() -> Optional[int]:
            _debug_once = _guard._debug_once

            for path in (self._vm_path, "/"):
                try:
                    info = self._statvfs(path)
                    return int(info.f_bavail) * int(info.f_frsize)
                except (OSError, ValueError, TypeError, AttributeError, OverflowError) as exc:
                    _debug_once("statvfs", exc)
                    continue
            return None

        return self._cached("vm_free", self.VM_FREE_EVERY, read)

    def _ps_rows(self) -> Optional[list]:
        _ps_env = _guard._PS_ENV
        _run = _guard._run
        parse_ps = _guard.parse_ps

        out = _run(self._runner, ["/bin/ps", "-axo", "pid=,rss=,comm="], 2.0, env=_ps_env)
        return parse_ps(out) if out is not None else None

    def simulators(self) -> Optional[list[str]]:
        def read() -> Optional[list[str]]:
            _run = _guard._run
            parse_simctl_booted = _guard.parse_simctl_booted

            out = _run(self._runner, ["/usr/bin/xcrun", "simctl", "list", "devices", "booted", "-j"], 5.0)
            return parse_simctl_booted(out) if out is not None else None

        return self._cached("simulators", self.SIMULATORS_EVERY, read)

    def consumers(self, models: Optional[list] = None, gpu_alloc_bytes: Optional[int] = None) -> Optional[list]:
        """Named consumer groups (ps at most every 10 s); None when ps cannot be read. The process
        table is grouped once per ps read; each call only decorates the few group rows."""
        _debug_once = _guard._debug_once
        _group_rows = _guard._group_rows
        decorate_consumers = _guard.decorate_consumers

        try:
            rows = self._cached("ps", self.CONSUMERS_EVERY, self._ps_rows)
            if rows is None:
                return None
            grouped = self._grouped
            if grouped is None or grouped[0] is not rows:
                grouped = (rows, _group_rows(rows))
                self._grouped = grouped
            base = grouped[1]
            sims = self.simulators() if any(row["group"] == "ios-simulator" for row in base) else None
            return decorate_consumers(base, models=models, simulators=sims, gpu_alloc_bytes=gpu_alloc_bytes)
        except Exception as exc:  # noqa: BLE001 - consumer listing failed; reads as unknown
            _debug_once("consumers", exc)
            return None

    # -- one state ----------------------------------------------------------------------------
    def read(self, gpu_alloc_bytes: Optional[int] = None) -> dict[str, Any]:
        state_keys = _guard.STATE_KEYS
        _bytes_or_none = _guard._bytes_or_none
        _debug_once = _guard._debug_once

        state: dict[str, Any] = dict.fromkeys(state_keys)
        state["sampledAt"] = self._wall()

        def safe(fn: Callable[[], Any]) -> Any:
            try:
                return fn()
            except Exception as exc:  # noqa: BLE001 - a failing probe reads as unknown
                _debug_once("probe-safe", exc)
                return None

        state["pressure"] = safe(self.pressure)
        state["availablePercent"] = safe(self.available_percent)
        state["levelSource"] = (
            "sysctl" if state["pressure"] is not None or state["availablePercent"] is not None else None
        )
        state["ramBytes"] = safe(self.ram_bytes)
        swap = safe(self.swap)
        if swap:
            state["swapTotalBytes"], state["swapUsedBytes"] = swap
        if state["levelSource"] is None:
            safe(lambda: self._fallback(state))
        vm = safe(self.vm_stat)
        if vm:
            state["compressedBytes"] = vm.get("compressedBytes")
            state["wiredBytes"] = vm.get("wiredBytes")
            state["swapInBytes"] = vm.get("swapInBytes")
            state["swapOutBytes"] = vm.get("swapOutBytes")
            cached_vm = self._cache.get("vm_stat")
            state["vmStatSampledAt"] = cached_vm[0] if cached_vm is not None else None
        state["vmFreeBytes"] = safe(self.vm_free)
        state["gpuAllocBytes"] = _bytes_or_none(gpu_alloc_bytes)
        return state

    def _fallback(self, state: dict) -> None:
        """The sysctls were refused: a fresh level file first, then memory_pressure -Q."""
        level = self._level_file.read() if self._level_file is not None else None
        if level:
            state["pressure"], state["availablePercent"] = level["pressure"], level["availablePercent"]
            for key in ("ramBytes", "swapUsedBytes", "swapTotalBytes"):
                if state.get(key) is None and level.get(key) is not None:
                    state[key] = level[key]
            state["levelSource"] = "level-file"
            state["levelAgeSeconds"] = round(level["ageSeconds"], 1)
            return
        if self._memory_pressure:
            percent = self._memory_pressure_percent()
            if percent is not None:
                state["availablePercent"] = percent
                state["levelSource"] = "memory_pressure"

    def _memory_pressure_percent(self) -> Optional[int]:
        """`memory_pressure -Q` prints the same number as kern.memorystatus_level (checked 2026-09-27:
        87% from both) and runs inside agent sandboxes. A failure backs off like the sysctl CLI."""
        _memory_pressure = _guard._MEMORY_PRESSURE
        _int_in = _guard._int_in
        _run = _guard._run

        now = self._clock()
        failed = self._cli_failed.get("memory_pressure")
        if failed is not None and now - failed < self.CLI_RETRY:
            return None
        out = _run(self._runner, ["/usr/bin/memory_pressure", "-Q"], 2.0)
        match = _memory_pressure.search(out or "")
        if match is None:
            self._cli_failed["memory_pressure"] = now
            return None
        self._cli_failed.pop("memory_pressure", None)
        return _int_in(int(match.group(1)), 0, 100)
