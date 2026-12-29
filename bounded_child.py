"""Keep ownership of late exits without blocking a sampler."""

from __future__ import annotations

import errno
import os
import signal
import subprocess
import sys
import threading
import time

_slots = threading.BoundedSemaphore(32)
_condition = threading.Condition()
_pending: list[subprocess.Popen] = []
_worker: threading.Thread | None = None


if sys.platform == "darwin" and not hasattr(os, "waitid"):
    # Python 3.9 lacks waitid. A late kqueue registration can miss the exit.
    import ctypes

    class _SigInfo(ctypes.Structure):
        _fields_ = [
            ("signo", ctypes.c_int),
            ("error", ctypes.c_int),
            ("code", ctypes.c_int),
            ("pid", ctypes.c_int),
            ("uid", ctypes.c_uint),
            ("status", ctypes.c_int),
            ("rest", ctypes.c_ulong * 10),
        ]

    _waitid = ctypes.CDLL(None, use_errno=True).waitid
    _waitid.argtypes = (ctypes.c_int, ctypes.c_uint, ctypes.POINTER(_SigInfo), ctypes.c_int)


def _peek_exit(pid: int) -> int | None:
    if hasattr(os, "waitid"):
        info = os.waitid(os.P_PID, pid, os.WEXITED | os.WNOHANG | os.WNOWAIT)
        if not info or not info.si_pid:
            return None
        return info.si_status if info.si_code == os.CLD_EXITED else -info.si_status
    # Darwin P_PID, WEXITED | WNOHANG | WNOWAIT, CLD_EXITED.
    status = _SigInfo()
    if _waitid(1, pid, ctypes.byref(status), 4 | os.WNOHANG | 0x20):
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error))
    if not status.pid:
        return None
    return status.status if status.code == 1 else -status.status


def wait_for_exit(child: subprocess.Popen, timeout: float) -> int:
    """Keep a POSIX leader unreaped until the last possible group signal."""
    if child.returncode is not None:
        return child.returncode
    if os.name != "posix":
        return child.wait(timeout=timeout)
    deadline = time.monotonic() + timeout
    delay = 0.0001
    while True:
        try:
            code = _peek_exit(child.pid)
        except InterruptedError:
            code = None
        except ChildProcessError:
            # Another reaper took the leader. Disarm group cleanup.
            child.poll()
            raise
        if code is not None:
            return code
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise subprocess.TimeoutExpired(child.args, timeout)
        time.sleep(min(remaining, delay))
        delay = min(delay * 2, 0.002)


def kill_group(child: subprocess.Popen, *, exited: bool = False) -> bool:
    """Return whether a group signal was sent."""
    if child.returncode is not None:
        return False
    if os.name != "posix":
        child.kill()
        return False
    try:
        os.killpg(child.pid, signal.SIGKILL)
    except PermissionError as error:
        # Darwin can deny killpg for a lone zombie. Signal zero only checks existence.
        if not exited or error.errno != errno.EPERM:
            raise
        child.wait(timeout=0)
        try:
            os.kill(-child.pid, 0)
        except ProcessLookupError:
            return False
        raise
    return True


def _reap() -> None:
    while True:
        with _condition:
            _condition.wait_for(lambda: bool(_pending))
            for child in _pending.copy():
                try:
                    if getattr(child, "returncode", None) is None and child.poll() is None:
                        continue
                except ChildProcessError:
                    pass
                except OSError:
                    continue
                _pending.remove(child)
                _slots.release()
            if _pending:
                _condition.wait(0.05)


def start(*args, **kwargs) -> subprocess.Popen:
    """Reserve a reaper slot before creating the child."""
    global _worker
    if not _slots.acquire(blocking=False):
        raise BlockingIOError("child cleanup capacity exhausted")
    try:
        with _condition:
            if _worker is None:
                worker = threading.Thread(target=_reap, name="child-reaper", daemon=True)
                worker.start()
                _worker = worker
        child = subprocess.Popen(*args, **kwargs)
        child._agiw_finished = False
        return child
    except BaseException:
        _slots.release()
        raise


def finish(child: subprocess.Popen) -> None:
    """Call after the last possible group signal."""
    with _condition:
        if child._agiw_finished:
            return
        child._agiw_finished = True
        if getattr(child, "returncode", None) is not None:
            _slots.release()
            return
        _pending.append(child)
        _condition.notify()
