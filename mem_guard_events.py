"""Memory guard journal and notification delivery."""

from __future__ import annotations

import os
from typing import TYPE_CHECKING, Any, Callable, Optional

if TYPE_CHECKING:
    import mem_guard as _guard

JOURNAL_MAX = 1 << 20


class Journal:
    """Append-only JSON lines (0600), rotated to `.1` at 1 MiB. Best effort: never raises."""

    def __init__(self, path: os.PathLike, clock: Optional[Callable[[], float]] = None, max_bytes: int = JOURNAL_MAX):
        path_type = _guard.Path
        time = _guard.time

        self.path = path_type(path)
        self._clock = clock or time.time
        self._max = max_bytes

    def write(self, event: dict) -> bool:
        _debug_once = _guard._debug_once
        _ensure_private_dir = _guard._ensure_private_dir
        _write_all = _guard._write_all
        json = _guard.json
        os = _guard.os

        try:
            _ensure_private_dir(self.path.parent)
            line = json.dumps({"at": round(self._clock(), 3), **event}, allow_nan=False, default=str)
            try:
                if os.lstat(self.path).st_size >= self._max:
                    os.replace(self.path, str(self.path) + ".1")
            except FileNotFoundError:
                pass
            fd = os.open(self.path, os.O_WRONLY | os.O_APPEND | os.O_CREAT | os.O_NOFOLLOW, 0o600)
            try:
                _write_all(fd, (line + "\n").encode("utf-8"))
            finally:
                os.close(fd)
            return True
        except (OSError, ValueError, TypeError) as exc:
            _debug_once("journal-write", exc)
            return False


_APPLESCRIPT = ("on run argv", "display notification (item 2 of argv) with title (item 1 of argv)", "end run")


class OsascriptNotifier:
    """macOS notification; title and body travel as argv to an `on run argv` script and are
    never interpolated into AppleScript source."""

    def __init__(self, runner: Optional[Callable[..., Any]] = None):
        subprocess = _guard.subprocess

        self._runner = runner or subprocess.run

    @staticmethod
    def _arg(text: str, limit: int) -> str:
        # A leading dash could be read as an osascript option; strip it.
        _clean_text = _guard._clean_text

        return _clean_text(text, limit).lstrip("- ") or "(no text)"

    def __call__(self, title: str, body: str) -> bool:
        _applescript = _guard._APPLESCRIPT
        _debug_once = _guard._debug_once
        subprocess = _guard.subprocess

        args = ["/usr/bin/osascript"]
        for line in _applescript:
            args += ["-e", line]
        args += [self._arg(title, 80), self._arg(body, 400)]
        try:
            self._runner(args, capture_output=True, text=True, timeout=5, check=False)
            return True
        except (OSError, subprocess.SubprocessError) as exc:
            _debug_once("osascript", exc)
            return False


class BackgroundNotifier:
    """Fire and forget: the wrapped notifier runs on a daemon thread, so a slow osascript (5 s
    timeout) never blocks the monitor's sampler. At most two notifications are in flight."""

    def __init__(self, notifier: Callable[[str, str], Any]):
        threading = _guard.threading

        self._notifier = notifier
        self._slots = threading.BoundedSemaphore(2)

    def __call__(self, title: str, body: str) -> bool:
        _debug_once = _guard._debug_once
        threading = _guard.threading

        if not self._slots.acquire(blocking=False):
            return False

        def run() -> None:
            try:
                self._notifier(title, body)
            except Exception as exc:  # noqa: BLE001 - notifier is injected; never kill the worker thread
                _debug_once("notify-worker", exc)
            finally:
                self._slots.release()

        try:
            threading.Thread(target=run, name="mem-guard-notify", daemon=True).start()
            return True
        except RuntimeError as exc:
            _debug_once("notify-thread", exc)
            self._slots.release()
            return False
