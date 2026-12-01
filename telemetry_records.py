"""Bounds and validation for local telemetry records."""

from __future__ import annotations

import json
import math
import os
import re
import stat
from pathlib import Path
from typing import Any

_MAX_EXACT_INT = (1 << 53) - 1


def _finite(value: Any) -> bool:
    """A JSON number that is a finite float, or an int within a float's exact range.

    JSON allows integers of any length, and ``math.isfinite(10**400)`` raises OverflowError
    instead of answering, so one oversized number in a record must never reach it: such a
    value is simply not a usable number (the row or file that carries it is invalid)."""
    if type(value) is float:
        return math.isfinite(value)
    return type(value) is int and -_MAX_EXACT_INT <= value <= _MAX_EXACT_INT


def _age(value: Any, now: float) -> float | None:
    if not _finite(value):
        return None
    result = now - float(value)
    if result < 0:
        return None
    return round(result, 3)


def _json_object(raw: bytes, limit: int) -> dict[str, Any]:
    if len(raw) > limit:
        raise ValueError("record too large")

    def pairs(items: list[tuple[str, Any]]) -> dict[str, Any]:
        result: dict[str, Any] = {}
        for key, value in items:
            if key in result:
                raise ValueError("duplicate key")
            result[key] = value
        return result

    value = json.loads(
        raw.decode("utf-8"),
        object_pairs_hook=pairs,
        parse_constant=lambda _: (_ for _ in ()).throw(ValueError("bad number")),
    )
    if not isinstance(value, dict):
        raise ValueError("expected object")
    return value


class _RecordChanged(ValueError):
    """A record was replaced, relinked or rewritten while it was read (retry, never trust)."""


def _file_identity(info: os.stat_result) -> tuple[int, ...]:
    return (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns)


def _safe_file(path: Path, limit: int) -> dict[str, Any]:
    """Read a fixed local record with no symlink following or lock acquisition.

    One observation (router invariant I9): lstat, open without following links, fstat
    equal, read, then fstat and lstat again.  A record at ``nlink`` 0 or 2 (being
    replaced, or published by link) or any identity change is ``_RecordChanged``.
    """
    before = path.lstat()
    if path.is_symlink() or not path.is_file():
        raise ValueError("unsafe file")
    fd = os.open(str(path), os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    try:
        info = os.fstat(fd)
        if (info.st_dev, info.st_ino) != (before.st_dev, before.st_ino) or info.st_nlink in (0, 2):
            raise _RecordChanged("file changed")
        if (
            not stat.S_ISREG(info.st_mode)
            or info.st_uid != os.getuid()
            or stat.S_IMODE(info.st_mode) & 0o077
            or info.st_nlink != 1
        ):
            raise ValueError("not a regular file")
        chunks: list[bytes] = []
        size = 0
        while size <= limit:
            part = os.read(fd, min(65536, limit + 1 - size))
            if not part:
                break
            chunks.append(part)
            size += len(part)
        after = os.fstat(fd)
        try:
            current = path.lstat()
        except FileNotFoundError:
            raise _RecordChanged("file removed during observation") from None
        if not (_file_identity(before) == _file_identity(after) == _file_identity(current)):
            raise _RecordChanged("file changed during observation")
        return _json_object(b"".join(chunks), limit)
    finally:
        os.close(fd)


def _text(value: Any, limit: int = 160) -> str | None:
    if (
        isinstance(value, str)
        and value
        and len(value) <= limit
        and value.isascii()
        and all(ord(char) >= 32 and ord(char) != 127 for char in value)
    ):
        return value
    return None


def _integer(value: Any, minimum: int = 0, maximum: int = 2**53 - 1) -> int | None:
    if type(value) is not int or value < minimum or value > maximum:
        return None
    return value


def _metadata_label(value: Any, limit: int = 96) -> str | None:
    """Project short model labels without arbitrary local metadata or task text."""
    candidate = _text(value, limit)
    if candidate and re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9 ._+()/\-]*", candidate):
        return candidate
    return None


def _finite_number(value: Any, minimum: float = 0.0, maximum: float = 1e12) -> float | None:
    if not _finite(value) or not minimum <= value <= maximum:
        return None
    return float(value)
