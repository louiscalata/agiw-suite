"""Shared values, validation and private-file helpers for the memory guard."""

from __future__ import annotations

from pathlib import Path
from typing import Any, Optional

GiB = 1 << 30


def gb(value: Optional[float]) -> str:
    """Bytes as 'N.N GB' (binary gigabytes, as Activity Monitor shows them)."""
    from mem_guard import GiB

    return "?" if value is None else f"{value / GiB:.1f} GB"


def _clean_text(value: Any, limit: int) -> str:
    """Printable characters only, whitespace collapsed, at most `limit` characters."""
    if not isinstance(value, str):
        return ""
    text = "".join(ch if ch.isprintable() else " " for ch in value[: limit * 4])
    return " ".join(text.split())[:limit]


def _int_in(value: Any, low: int, high: int) -> Optional[int]:
    return value if type(value) is int and low <= value <= high else None


def _number_in(value: Any, low: float, high: float) -> Optional[float]:
    from mem_guard import math

    if type(value) not in (int, float) or not math.isfinite(value) or not low <= value <= high:
        return None
    return float(value)


def _bytes_or_none(value: Any) -> Optional[int]:
    from mem_guard import _int_in

    return _int_in(value, 0, 1 << 52)


class RegistryError(Exception):
    pass


def _ensure_private_dir(path: Path, uid: Optional[int] = None) -> None:
    from mem_guard import RegistryError, os, stat

    os.makedirs(path, mode=0o700, exist_ok=True)
    info = os.lstat(path)
    if not stat.S_ISDIR(info.st_mode) or info.st_uid != (os.getuid() if uid is None else uid):
        raise RegistryError(f"{path} is not a private directory owned by you")
    if stat.S_IMODE(info.st_mode) != 0o700:
        os.chmod(path, 0o700)


def _read_small_json(
    path: Any, limit: int, uid: int, *, dir_fd: Optional[int] = None, inode: Optional[list] = None
) -> Any:
    """A small regular JSON file owned by `uid`, or None (missing, symlink, oversize, invalid).
    `inode`, when given, receives the file's inode number (to unlink exactly what was read)."""
    from mem_guard import json, os, stat

    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | getattr(os, "O_NONBLOCK", 0), dir_fd=dir_fd)
    except OSError:
        return None
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_uid != uid or info.st_size > limit:
            return None
        if inode is not None:
            inode.append(info.st_ino)
        data = os.read(fd, limit + 1)
        if len(data) > limit:
            return None
        return json.loads(data.decode("utf-8"))
    except (OSError, ValueError, RecursionError):
        return None
    finally:
        os.close(fd)


def _write_all(fd: int, data: bytes) -> None:
    """os.write until every byte is written; a write that makes no progress (disk full) raises."""
    from mem_guard import errno, os

    view = memoryview(data)
    while view:
        written = os.write(fd, view)
        if written <= 0:
            raise OSError(errno.ENOSPC, "short write")
        view = view[written:]


def _dumps(obj: Any) -> bytes:
    from mem_guard import json

    return json.dumps(obj, allow_nan=False, sort_keys=True).encode("utf-8")


def _write_file(directory: Path, name: str, obj: Any, *, exclusive: bool) -> None:
    """Write via a private temp file that is read back and compared before it is installed;
    exclusive -> hard-link (fails if present), else os.replace. A short write (a full disk)
    raises and leaves the old file in place."""
    from mem_guard import _dumps, _write_all, contextlib, errno, os, secrets

    data = _dumps(obj)
    tmp = directory / f".{name}.{os.getpid()}.{secrets.token_hex(4)}.tmp"
    fd = os.open(tmp, os.O_RDWR | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    try:
        try:
            _write_all(fd, data)
            os.fsync(fd)
            os.lseek(fd, 0, os.SEEK_SET)
            back = b""
            while len(back) <= len(data):
                part = os.read(fd, len(data) + 1 - len(back))
                if not part:
                    break
                back += part
            if back != data:
                raise OSError(errno.EIO, f"{name} did not read back as written")
        finally:
            os.close(fd)
        if exclusive:
            os.link(tmp, directory / name)
        else:
            os.replace(tmp, directory / name)
    finally:
        with contextlib.suppress(FileNotFoundError):
            os.unlink(tmp)


_PID_MAX = (1 << 31) - 1
