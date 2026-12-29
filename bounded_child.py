"""Keep ownership of late exits without blocking a sampler."""

from __future__ import annotations

import subprocess
import threading

_slots = threading.BoundedSemaphore(32)
_condition = threading.Condition()
_pending: list[subprocess.Popen] = []
_worker: threading.Thread | None = None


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
