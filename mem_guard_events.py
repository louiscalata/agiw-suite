"""Memory guard journal and notification delivery."""

from __future__ import annotations

from typing import Any, Callable, Optional

if "_guard" not in globals():
    from mem_guard_common import _guard

JOURNAL_MAX = 1 << 20


class Journal:
    """Append-only JSON lines (0600), rotated to `.1` at 1 MiB. Best effort: never raises."""

    def __init__(
        self, path: _guard.os.PathLike, clock: Optional[Callable[[], float]] = None, max_bytes: int = JOURNAL_MAX
    ):
        self.path = _guard.Path(path)
        self._clock = clock or _guard.time.time
        self._max = max_bytes

    def write(self, event: dict) -> bool:
        try:
            _guard._ensure_private_dir(self.path.parent)
            line = _guard.json.dumps({"at": round(self._clock(), 3), **event}, allow_nan=False, default=str)
            try:
                if _guard.os.lstat(self.path).st_size >= self._max:
                    _guard.os.replace(self.path, str(self.path) + ".1")
            except FileNotFoundError:
                pass
            fd = _guard.os.open(
                self.path, _guard.os.O_WRONLY | _guard.os.O_APPEND | _guard.os.O_CREAT | _guard.os.O_NOFOLLOW, 0o600
            )
            try:
                _guard._write_all(fd, (line + "\n").encode("utf-8"))
            finally:
                _guard.os.close(fd)
            return True
        except (OSError, ValueError, TypeError) as exc:
            _guard._debug_once("journal-write", exc)
            return False


_APPLESCRIPT = ("on run argv", "display notification (item 2 of argv) with title (item 1 of argv)", "end run")


class OsascriptNotifier:
    """macOS notification; title and body travel as argv to an `on run argv` script and are
    never interpolated into AppleScript source."""

    def __init__(self, runner: Optional[Callable[..., Any]] = None):
        self._runner = runner or _guard.subprocess.run

    @staticmethod
    def _arg(text: str, limit: int) -> str:
        # A leading dash could be read as an osascript option; strip it.
        return _guard._clean_text(text, limit).lstrip("- ") or "(no text)"

    def __call__(self, title: str, body: str) -> bool:
        args = ["/usr/bin/osascript"]
        for line in _guard._APPLESCRIPT:
            args += ["-e", line]
        args += [self._arg(title, 80), self._arg(body, 400)]
        try:
            self._runner(args, capture_output=True, text=True, timeout=5, check=False)
            return True
        except (OSError, _guard.subprocess.SubprocessError) as exc:
            _guard._debug_once("osascript", exc)
            return False


class BackgroundNotifier:
    """Fire and forget: the wrapped notifier runs on a daemon thread, so a slow osascript (5 s
    timeout) never blocks the monitor's sampler. At most two notifications are in flight."""

    def __init__(self, notifier: Callable[[str, str], Any]):
        self._notifier = notifier
        self._slots = _guard.threading.BoundedSemaphore(2)

    def __call__(self, title: str, body: str) -> bool:
        if not self._slots.acquire(blocking=False):
            return False

        def run() -> None:
            try:
                self._notifier(title, body)
            except Exception as exc:  # noqa: BLE001 - notifier is injected; never kill the worker thread
                _guard._debug_once("notify-worker", exc)
            finally:
                self._slots.release()

        try:
            _guard.threading.Thread(target=run, name="mem-guard-notify", daemon=True).start()
            return True
        except RuntimeError as exc:
            _guard._debug_once("notify-thread", exc)
            self._slots.release()
            return False
