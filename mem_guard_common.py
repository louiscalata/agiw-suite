"""Shared values, validation and private-file helpers for the memory guard."""

from __future__ import annotations

from typing import Any, Optional


class _CanonicalGuard:
    def __getattr__(self, name: str) -> Any:
        import mem_guard

        return getattr(mem_guard, name)


if "_guard" not in globals():
    _guard = _CanonicalGuard()

GiB = 1 << 30


def gb(value: Optional[float]) -> str:
    """Bytes as 'N.N GB' (binary gigabytes, as Activity Monitor shows them)."""
    return "?" if value is None else f"{value / _guard.GiB:.1f} GB"


def _clean_text(value: Any, limit: int) -> str:
    """Printable characters only, whitespace collapsed, at most `limit` characters."""
    if not isinstance(value, str):
        return ""
    text = "".join(ch if ch.isprintable() else " " for ch in value[: limit * 4])
    return " ".join(text.split())[:limit]


def _int_in(value: Any, low: int, high: int) -> Optional[int]:
    return value if type(value) is int and low <= value <= high else None


def _number_in(value: Any, low: float, high: float) -> Optional[float]:
    if type(value) not in (int, float) or not _guard.math.isfinite(value) or not low <= value <= high:
        return None
    return float(value)


def _bytes_or_none(value: Any) -> Optional[int]:
    return _guard._int_in(value, 0, 1 << 52)


class RegistryError(Exception):
    pass


def _ensure_private_dir(path: _guard.Path, uid: Optional[int] = None) -> None:
    _guard.os.makedirs(path, mode=0o700, exist_ok=True)
    info = _guard.os.lstat(path)
    if not _guard.stat.S_ISDIR(info.st_mode) or info.st_uid != (_guard.os.getuid() if uid is None else uid):
        raise _guard.RegistryError(f"{path} is not a private directory owned by you")
    if _guard.stat.S_IMODE(info.st_mode) != 0o700:
        _guard.os.chmod(path, 0o700)


def _read_small_json(
    path: Any,
    limit: int,
    uid: int,
    *,
    dir_fd: Optional[int] = None,
    inode: Optional[list] = None,
    raise_io: bool = False,
) -> Any:
    """A small regular JSON file owned by `uid`, or None (missing, symlink, oversize, invalid).
    With `raise_io`, read to EOF within the size limit and propagate I/O errors, including premature EOF.
    `inode`, when given, receives the file's inode number (to unlink exactly what was read)."""
    try:
        fd = _guard.os.open(
            path, _guard.os.O_RDONLY | _guard.os.O_NOFOLLOW | getattr(_guard.os, "O_NONBLOCK", 0), dir_fd=dir_fd
        )
    except FileNotFoundError:
        return None
    except OSError:
        if raise_io:
            raise
        return None
    try:
        info = _guard.os.fstat(fd)
        if not _guard.stat.S_ISREG(info.st_mode) or info.st_uid != uid or info.st_size > limit:
            return None
        if inode is not None:
            inode.append(info.st_ino)
        if raise_io:
            data = bytearray()
            while len(data) <= limit:
                chunk = _guard.os.read(fd, limit + 1 - len(data))
                if not chunk:
                    if len(data) < info.st_size:
                        raise OSError(_guard.errno.EIO, "file ended before its reported size")
                    break
                data.extend(chunk)
        else:
            data = _guard.os.read(fd, limit + 1)
        if len(data) > limit:
            return None
        return _guard.json.loads(data.decode("utf-8"))
    except OSError:
        if raise_io:
            raise
        return None
    except (ValueError, RecursionError):
        return None
    finally:
        _guard.os.close(fd)


def _write_all(fd: int, data: bytes) -> None:
    """os.write until every byte is written; a write that makes no progress (disk full) raises."""
    view = memoryview(data)
    while view:
        written = _guard.os.write(fd, view)
        if written <= 0:
            raise OSError(_guard.errno.ENOSPC, "short write")
        view = view[written:]


def _dumps(obj: Any) -> bytes:
    return _guard.json.dumps(obj, allow_nan=False, sort_keys=True).encode("utf-8")


def _write_file(directory: _guard.Path, name: str, obj: Any, *, exclusive: bool) -> None:
    """Write via a private temp file that is read back and compared before it is installed;
    exclusive -> hard-link (fails if present), else os.replace. A short write (a full disk)
    raises and leaves the old file in place."""
    data = _guard._dumps(obj)
    tmp = directory / f".{name}.{_guard.os.getpid()}.{_guard.secrets.token_hex(4)}.tmp"
    fd = _guard.os.open(tmp, _guard.os.O_RDWR | _guard.os.O_CREAT | _guard.os.O_EXCL | _guard.os.O_NOFOLLOW, 0o600)
    try:
        try:
            _guard._write_all(fd, data)
            _guard.os.fsync(fd)
            _guard.os.lseek(fd, 0, _guard.os.SEEK_SET)
            back = b""
            while len(back) <= len(data):
                part = _guard.os.read(fd, len(data) + 1 - len(back))
                if not part:
                    break
                back += part
            if back != data:
                raise OSError(_guard.errno.EIO, f"{name} did not read back as written")
        finally:
            _guard.os.close(fd)
        if exclusive:
            _guard.os.link(tmp, directory / name)
        else:
            _guard.os.replace(tmp, directory / name)
    finally:
        with _guard.contextlib.suppress(FileNotFoundError):
            _guard.os.unlink(tmp)


_PID_MAX = (1 << 31) - 1
