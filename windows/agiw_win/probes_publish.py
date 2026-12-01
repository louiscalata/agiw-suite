"""Link-safe path checks and atomic status publication."""

from __future__ import annotations

import ctypes
import json
import os
import secrets
import stat
import sys
import time
from contextlib import contextmanager
from pathlib import Path
from typing import Any

from .probes_common import IS_WINDOWS


def is_link_or_junction(path: Path) -> bool:
    """True for symlinks, junctions and any other Windows reparse point."""
    try:
        info = os.lstat(path)
    except FileNotFoundError:
        return False
    attributes = getattr(info, "st_file_attributes", 0)
    return stat.S_ISLNK(info.st_mode) or bool(attributes & 0x400)  # FILE_ATTRIBUTE_REPARSE_POINT


# Darwin's temp and config directories are these symlinks. They are not a
# junction planted in a share or a peer-link file.
_DARWIN_DIRECTORY_SYMLINKS = frozenset({"/var", "/tmp", "/etc"})


def _platform_directory_symlink(path: Path) -> bool:
    if sys.platform != "darwin":
        return False
    try:
        return os.path.abspath(path) in _DARWIN_DIRECTORY_SYMLINKS
    except (OSError, ValueError):
        return False


def _publish_anchor(path: Path, top: Path) -> tuple[Path, list[tuple[Path, str]]]:
    """Real directory to open, then each directory at ``top`` or below it.

    Symlinks above ``top`` (Darwin ``/var`` -> ``/private/var``) are resolved so the
    handle walk does not have to open them. A reparse point at ``top`` or below stays
    a logical path and is refused by the caller before that name is opened.
    """
    if is_link_or_junction(top):
        raise ValueError("linked status directory refused")
    missing = []
    current = top
    while not current.exists():
        if current == current.parent:
            raise ValueError("publish root unavailable")
        if is_link_or_junction(current):
            raise ValueError("linked status directory refused")
        missing.append(current.name)
        current = current.parent
    if is_link_or_junction(current):
        raise ValueError("linked status directory refused")
    anchor = Path(os.path.realpath(current))
    logical = current
    steps = []
    for name in reversed(missing):
        logical = logical / name
        steps.append((logical, name))
    if path.parent != top:
        logical = top
        for name in path.parent.relative_to(top).parts:
            logical = logical / name
            steps.append((logical, name))
    return anchor, steps


@contextmanager
def _locked_posix_publish_parent(path, anchor, steps):
    # Hold each parent while opening its child. All creation, replacement and cleanup
    # below use the retained final descriptor, never the checked absolute pathname.
    if not hasattr(os, "O_NOFOLLOW") or not hasattr(os, "O_DIRECTORY"):
        raise ValueError("descriptor-anchored publication unavailable")
    handles = []
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    try:
        handles.append(os.open(anchor, flags))
        for logical, name in steps:
            if is_link_or_junction(logical) and not _platform_directory_symlink(logical):
                raise ValueError("linked status directory refused")
            try:
                os.mkdir(name, dir_fd=handles[-1])
            except FileExistsError:
                pass
            handles.append(os.open(name, flags, dir_fd=handles[-1]))
        try:
            target = os.stat(path.name, dir_fd=handles[-1], follow_symlinks=False)
        except FileNotFoundError:
            target = None
        if target is not None and stat.S_ISLNK(target.st_mode):
            raise ValueError("linked status directory refused")
        yield handles[-1]
    finally:
        for handle in reversed(handles):
            os.close(handle)


@contextmanager
def _locked_publish_parent(path: Path, stop_at: Path | None):
    """Open the target's parent by handle, never following a directory reparse point."""
    path = Path(os.path.abspath(path))
    top = Path(os.path.abspath(stop_at)) if stop_at is not None else path.parent.parent
    if top != path.parent and top not in path.parent.parents:
        raise ValueError("publish target is outside its root")
    anchor, steps = _publish_anchor(path, top)
    if not IS_WINDOWS:
        with _locked_posix_publish_parent(path, anchor, steps) as handle:
            yield handle
        return

    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    create = kernel32.CreateFileW
    create.argtypes = (
        ctypes.c_wchar_p,
        ctypes.c_uint32,
        ctypes.c_uint32,
        ctypes.c_void_p,
        ctypes.c_uint32,
        ctypes.c_uint32,
        ctypes.c_void_p,
    )
    create.restype = ctypes.c_void_p
    close = kernel32.CloseHandle
    close.argtypes = (ctypes.c_void_p,)
    invalid = ctypes.c_void_p(-1).value
    handles = []
    try:
        # The resolved publish root is stable. Each child is opened relative to the
        # preceding handle, so renaming any visible path cannot redirect later operations.
        handle = create(str(anchor), 0x80, 0x7, None, 3, 0x02200000, None)
        if handle == invalid:
            raise ctypes.WinError(ctypes.get_last_error())
        handles.append(handle)
        if _handle_is_reparse(kernel32, handle):
            raise ValueError("linked status directory refused")
        for logical, name in steps:
            if is_link_or_junction(logical) and not _platform_directory_symlink(logical):
                raise ValueError("linked status directory refused")
            handle = _nt_create_relative(handles[-1], name, directory=True)
            if handle == invalid:
                raise ctypes.WinError(ctypes.get_last_error())
            handles.append(handle)
            if _handle_is_reparse(kernel32, handle):
                raise ValueError("linked status directory refused")
        if is_link_or_junction(path):
            raise ValueError("linked status directory refused")
        yield handles[-1]
    finally:
        for handle in reversed(handles):
            close(handle)


class _UnicodeString(ctypes.Structure):
    _fields_ = [("Length", ctypes.c_ushort), ("MaximumLength", ctypes.c_ushort), ("Buffer", ctypes.c_wchar_p)]


class _ObjectAttributes(ctypes.Structure):
    _fields_ = [
        ("Length", ctypes.c_ulong),
        ("RootDirectory", ctypes.c_void_p),
        ("ObjectName", ctypes.POINTER(_UnicodeString)),
        ("Attributes", ctypes.c_ulong),
        ("SecurityDescriptor", ctypes.c_void_p),
        ("SecurityQualityOfService", ctypes.c_void_p),
    ]


class _IoStatusBlock(ctypes.Structure):
    _fields_ = [("Status", ctypes.c_void_p), ("Information", ctypes.c_size_t)]


class _AttributeTagInfo(ctypes.Structure):
    _fields_ = [("FileAttributes", ctypes.c_ulong), ("ReparseTag", ctypes.c_ulong)]


def _handle_is_reparse(kernel32, handle: int) -> bool:
    info = _AttributeTagInfo()
    get_info = kernel32.GetFileInformationByHandleEx
    get_info.argtypes = (ctypes.c_void_p, ctypes.c_int, ctypes.c_void_p, ctypes.c_ulong)
    if not get_info(handle, 9, ctypes.byref(info), ctypes.sizeof(info)):  # FileAttributeTagInfo
        raise ctypes.WinError(ctypes.get_last_error())
    return bool(info.FileAttributes & 0x400)


def _nt_error(status: int, call: str) -> OSError:
    """An OSError with the Win32 code, so a sharing or access refusal surfaces as PermissionError."""
    to_dos = ctypes.WinDLL("ntdll").RtlNtStatusToDosError
    to_dos.argtypes, to_dos.restype = (ctypes.c_ulong,), ctypes.c_ulong
    status &= 0xFFFFFFFF
    return OSError(0, f"{call} failed (0x{status:08x})", None, to_dos(status))


def _nt_create_relative(parent: int, name: str, directory: bool) -> int:
    """Create/open one child of a checked directory handle without path traversal."""
    buffer = ctypes.create_unicode_buffer(name)
    chars = len(name.encode("utf-16-le"))
    unicode_name = _UnicodeString(chars, chars + 2, ctypes.cast(buffer, ctypes.c_wchar_p))
    attributes = _ObjectAttributes(
        ctypes.sizeof(_ObjectAttributes), parent, ctypes.pointer(unicode_name), 0x40, None, None
    )  # OBJ_CASE_INSENSITIVE
    iosb = _IoStatusBlock()
    handle = ctypes.c_void_p()
    nt_create = ctypes.WinDLL("ntdll").NtCreateFile
    nt_create.argtypes = (
        ctypes.POINTER(ctypes.c_void_p),
        ctypes.c_ulong,
        ctypes.POINTER(_ObjectAttributes),
        ctypes.POINTER(_IoStatusBlock),
        ctypes.c_void_p,
        ctypes.c_ulong,
        ctypes.c_ulong,
        ctypes.c_ulong,
        ctypes.c_ulong,
        ctypes.c_void_p,
        ctypes.c_ulong,
    )
    nt_create.restype = ctypes.c_long
    # FILE_READ_ATTRIBUTES for directories; WRITE_DATA, READ_ATTRIBUTES and DELETE for a temp file.
    access = 0x80 if directory else 0x110082  # file also needs SYNCHRONIZE for CRT writes
    disposition = 3 if directory else 2  # FILE_OPEN_IF / FILE_CREATE (exclusive)
    options = 0x200000 | (0x1 if directory else 0x60)  # file adds SYNCHRONOUS_IO_NONALERT
    status = nt_create(
        ctypes.byref(handle),
        access,
        ctypes.byref(attributes),
        ctypes.byref(iosb),
        None,
        0x10 if directory else 0x80,
        0x7 if directory else 0,
        disposition,
        options,
        None,
        0,
    )
    if status < 0:
        raise _nt_error(status, "NtCreateFile")
    return handle.value


def _nt_replace_relative(parent: int, temp: str, target: str, payload: bytes) -> None:
    """Write and replace one file relative to the same checked parent handle."""
    import msvcrt

    handle = _nt_create_relative(parent, temp, directory=False)
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    set_disposition = kernel32.SetFileInformationByHandle
    set_disposition.argtypes = (ctypes.c_void_p, ctypes.c_int, ctypes.c_void_p, ctypes.c_ulong)

    def mark_for_delete(flag: bool) -> bool:
        delete = ctypes.c_byte(1 if flag else 0)
        return bool(set_disposition(handle, 4, ctypes.byref(delete), 1))  # FileDispositionInfo

    # Delete-pending until the payload is complete: if this process dies mid-write, closing the
    # handle removes the temp file instead of leaving it on the share.
    mark_for_delete(True)
    fd = msvcrt.open_osfhandle(handle, os.O_WRONLY | os.O_BINARY)
    stream = os.fdopen(fd, "wb")
    try:
        stream.write(payload)
        stream.flush()
        if not mark_for_delete(False):  # a delete-pending file cannot be renamed
            raise ctypes.WinError(ctypes.get_last_error())
        encoded = target.encode("utf-16-le")

        # FILE_RENAME_INFORMATION and its _EX form share this layout: a 4-byte first field (BOOLEAN
        # ReplaceIfExists plus padding, or ULONG Flags), the root handle, then the name length and name.
        class RenameInfo(ctypes.Structure):
            _fields_ = [
                ("Flags", ctypes.c_ulong),
                ("RootDirectory", ctypes.c_void_p),
                ("FileNameLength", ctypes.c_ulong),
            ]

        prefix = RenameInfo(0, parent, len(encoded))
        name_offset = RenameInfo.FileNameLength.offset + ctypes.sizeof(ctypes.c_ulong)
        raw = ctypes.create_string_buffer(name_offset + len(encoded))
        set_info = ctypes.WinDLL("ntdll").NtSetInformationFile
        set_info.argtypes = (
            ctypes.c_void_p,
            ctypes.POINTER(_IoStatusBlock),
            ctypes.c_void_p,
            ctypes.c_ulong,
            ctypes.c_int,
        )
        set_info.restype = ctypes.c_long
        # POSIX semantics replace the name even while a reader holds the old file open with delete
        # sharing, as the SMB server does for a Mac that keeps the status file open; that reader keeps the
        # old contents and its next open gets the new file. Classic rename is the fallback where the
        # volume or Windows version lacks it.
        info_class, flags = 65, 0x3  # FileRenameInformationEx; REPLACE_IF_EXISTS | POSIX_SEMANTICS
        for attempt in range(6):
            prefix.Flags = flags
            ctypes.memmove(raw, ctypes.byref(prefix), name_offset)
            ctypes.memmove(ctypes.addressof(raw) + name_offset, encoded, len(encoded))
            iosb = _IoStatusBlock()
            status = set_info(handle, ctypes.byref(iosb), raw, len(raw), info_class)
            if status >= 0:
                return
            code = status & 0xFFFFFFFF
            if info_class == 65 and code in (0xC0000003, 0xC00000BB, 0xC000000D):
                info_class, flags = 10, 1  # FileRenameInformation, ReplaceIfExists
                continue
            if code not in (0xC0000022, 0xC0000043) or attempt == 5:
                raise _nt_error(status, "NtSetInformationFile")
            time.sleep(0.05 * (attempt + 1))
        raise _nt_error(status, "NtSetInformationFile")  # never report an unfinished rename as success
    except BaseException:
        # The temporary file is tied to this handle even if its parent was renamed.
        mark_for_delete(True)
        raise
    finally:
        stream.close()


def write_json_atomic(path: Path, value: Any, max_bytes: int | None = None, stop_at: Path | None = None) -> None:
    """Write via an unpredictable, exclusively created temp file, refusing links/junctions on the way.

    Every directory from ``stop_at`` (or the grandparent) down to the target, and the target itself,
    must not be a reparse point, so a planted junction cannot redirect the write.
    """
    payload = json.dumps(value, separators=(",", ":")).encode("utf-8")
    if max_bytes is not None and len(payload) > max_bytes:
        raise ValueError("payload too large")
    with _locked_publish_parent(path, stop_at) as parent:
        tmp = path.with_name(f".{path.name}.{secrets.token_hex(8)}.tmp")
        if IS_WINDOWS:
            _nt_replace_relative(parent, tmp.name, path.name, payload)
            return
        fd = os.open(tmp.name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600, dir_fd=parent)
        try:
            with os.fdopen(fd, "wb") as handle:
                handle.write(payload)
            # Windows refuses to replace a file another process (e.g. the Mac reading over SMB) holds open at that
            # instant; the reader closes within milliseconds, so a few short retries ride it out.
            for attempt in range(6):
                try:
                    os.replace(tmp.name, path.name, src_dir_fd=parent, dst_dir_fd=parent)
                    break
                except PermissionError:
                    if attempt == 5:
                        raise
                    time.sleep(0.05 * (attempt + 1))
        except BaseException:
            try:
                os.unlink(tmp.name, dir_fd=parent)
            except OSError:
                pass
            raise
