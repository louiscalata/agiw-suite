"""Peer feed and presence fixtures for ownership and Windows interoperability."""

import os
import sys
import unittest
from pathlib import Path
from unittest import mock

WINDOWS = Path(__file__).resolve().parents[1] / "windows"


def pc_probes():
    """The PC edition's own probes (windows/agiw_win/probes.py), imported read-only for interop checks."""
    if not (WINDOWS / "agiw_win" / "probes.py").is_file():
        raise unittest.SkipTest("PC edition sources are not in this checkout")
    before, sys.dont_write_bytecode = sys.dont_write_bytecode, True
    sys.path.insert(0, str(WINDOWS))
    try:
        from agiw_win import probes
    finally:
        sys.path.remove(str(WINDOWS))
        sys.dont_write_bytecode = before
    return probes


def foreign_owner(target):
    """Report a different owner only for descriptors of the target inode."""
    real_fstat = os.fstat

    def fstat(fd):
        info = real_fstat(fd)
        if info.st_ino != target:
            return info
        return os.stat_result(
            (
                info.st_mode,
                info.st_ino,
                info.st_dev,
                info.st_nlink,
                info.st_uid + 1,
                info.st_gid,
                info.st_size,
                int(info.st_atime),
                int(info.st_mtime),
                int(info.st_ctime),
            )
        )

    return mock.patch.object(os, "fstat", side_effect=fstat)
