#!/usr/bin/env python3
"""Freeze the current Mac web inputs and Windows edition inputs for transfer.

This does not run sync-web.sh and does not write into another checkout.
scripts/sync-web.sh and scripts/appstore-distribution.sh are not in this
repository. The 6 Nov 2026 Mac receipt places them in ~/agiw-suite-appstore.
The unsigned Debug app built there used web HEAD 317aad2 on a dirty tree.
That app is not this head. Copying this bundle over that tree is not a sync.

The Mac candidate set is the web/ and jaryo/ paths named by the resources
arrays in build.sh and package-release.sh. Those two arrays must match.
The Windows set is the files windows/install.ps1 copies, plus that script
and the Windows tests. The archive contains no .git directory.
"""

from __future__ import annotations

import ctypes
import errno
import hashlib
import os
import re
import secrets
import stat
import subprocess
import sys
import tarfile
from contextlib import ExitStack, suppress
from pathlib import Path
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parents[1]


def bash_resources(path: Path) -> list[str]:
    text = path.read_text()
    match = re.search(r"resources=\((.*?)\)", text, re.S)
    if not match:
        raise SystemExit(f"No resources array in {path}")
    names = re.findall(r"[A-Za-z0-9_./-]+", match.group(1))
    if not names:
        raise SystemExit(f"Empty resources array in {path}")
    return names


def ps_quoted_lists(path: Path) -> list[list[str]]:
    text = path.read_text()
    lists = []
    for block in re.findall(r"foreach \(\$file in ([^)]*)\)", text):
        names = re.findall(r"'([^']+)'", block)
        if names:
            lists.append(names)
    if len(lists) < 3:
        raise SystemExit(f"Could not read install file lists from {path}")
    return lists


def regular_file(path: Path) -> None:
    if path.is_symlink() or not path.is_file():
        raise SystemExit(f"Missing or non-regular input: {path.relative_to(ROOT)}")


def same_entry(parent, name, opened):
    try:
        return os.path.samestat(opened, os.stat(name, dir_fd=parent, follow_symlinks=False))
    except FileNotFoundError:
        return False


def publish(parent, staging, destination):
    libc = ctypes.CDLL(None, use_errno=True)
    args = (parent, os.fsencode(staging), parent, os.fsencode(destination.name))
    if sys.platform == "darwin":
        result = libc.renameatx_np(*args, 4)  # RENAME_EXCL
    elif sys.platform.startswith("linux"):
        result = libc.renameat2(*args, 1)  # RENAME_NOREPLACE
    else:
        raise OSError("Atomic directory rename without replacement is unavailable")
    if result:
        code = ctypes.get_errno()
        if code == errno.EEXIST:
            if not destination.is_symlink() or destination.exists():
                raise SystemExit(f"Refusing to replace {destination}")
            code = errno.ENOTDIR
        raise OSError(code, os.strerror(code), str(destination.absolute().with_name(staging)), None, str(destination))


class Staging:
    def __init__(self, stack, parent, name):
        self.stack = stack
        self.dirs = {}
        self.entries = {}
        self.mkdir(Path(), parent, name, 0o700)

    def mkdir(self, path, parent, name, mode):
        os.mkdir(name, mode, dir_fd=parent)
        fd = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=parent)
        self.stack.callback(os.close, fd)
        self.dirs[path] = fd
        self.entries[path] = parent, name, os.fstat(fd)

    def create(self, path):
        if path.is_absolute() or ".." in path.parts:
            raise SystemExit(f"Invalid staging path: {path}")
        for directory in reversed(path.parents):
            if directory not in self.dirs:
                self.mkdir(directory, self.dirs[directory.parent], directory.name, 0o777)
        parent = self.dirs[path.parent]
        fd = os.open(path.name, os.O_CREAT | os.O_EXCL | os.O_RDWR | os.O_NOFOLLOW, 0o666, dir_fd=parent)
        self.entries[path] = parent, path.name, os.fstat(fd)
        return os.fdopen(fd, "w+b")

    def write(self, name, data, mode=None):
        with self.create(Path(name)) as handle:
            handle.write(data)
            if mode is not None:
                os.fchmod(handle.fileno(), mode)

    def add(self, tar, path):
        if path not in self.entries:
            raise SystemExit("Unexpected staging entry")
        parent, name, opened = self.entries[path]
        if path in self.dirs:
            directory = self.dirs[path]
            handle = SimpleNamespace(name=name, fileno=lambda: directory)
            tar.addfile(tar.gettarinfo(arcname=str(path), fileobj=handle))
            for child in sorted(os.listdir(directory)):
                self.add(tar, path / child)
        else:
            fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
            with os.fdopen(fd, "rb") as stream:
                if not os.path.samestat(opened, os.fstat(fd)):
                    raise SystemExit("Staged file changed")
                tar.addfile(tar.gettarinfo(arcname=str(path), fileobj=stream), stream)

    def verify(self):
        if not all(same_entry(*entry) for entry in self.entries.values()):
            raise SystemExit("Staging directory changed")

    def cleanup(self):
        if not same_entry(*self.entries[Path()]):
            return
        for path, (parent, name, opened) in reversed(self.entries.items()):
            if same_entry(parent, name, opened):
                remove = os.rmdir if path in self.dirs else os.unlink
                with suppress(OSError):
                    remove(name, dir_fd=parent)


def read_input(path, root):
    relative = path.relative_to(ROOT)
    if ".." in relative.parts:
        raise SystemExit(f"Invalid input path: {relative}")
    with ExitStack() as stack:
        for part in relative.parts[:-1]:
            root = os.open(part, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=root)
            stack.callback(os.close, root)
        fd = os.open(relative.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=root)
        with os.fdopen(fd, "rb") as handle:
            if not stat.S_ISREG(os.fstat(fd).st_mode):
                raise SystemExit(f"Missing or non-regular input: {relative}")
            return handle.read()


def git_text(*args: str) -> str:
    result = subprocess.run(["git", "-C", str(ROOT), *args], capture_output=True, text=True)
    if result.returncode != 0:
        detail = (result.stderr or result.stdout or "").strip()
        raise SystemExit(detail or f"git {' '.join(args)} failed")
    return result.stdout.strip()


def main() -> None:
    destination = Path(sys.argv[1] if len(sys.argv) > 1 else "/opt/cursor/artifacts/build-inputs")
    if destination.exists():
        raise SystemExit(f"Refusing to replace {destination}")
    build = bash_resources(ROOT / "build.sh")
    release = bash_resources(ROOT / "package-release.sh")
    if build != release:
        raise SystemExit("build.sh and package-release.sh resource lists differ")
    # wrapper-patch/sync-web.sh reads usage-format.mjs from the tree root beside web/ (web/app.js imports it), so it
    # travels with the web inputs.
    mac_inputs = [
        name for name in build if name.startswith("web/") or name.startswith("jaryo/") or name == "usage-format.mjs"
    ]
    if not mac_inputs:
        raise SystemExit("No web or jaryo inputs in the resource list")
    install = ROOT / "windows" / "install.ps1"
    quoted = ps_quoted_lists(install)
    windows_rows: list[tuple[str, str]] = []
    for name in sorted((ROOT / "windows" / "agiw_win").glob("*.py")):
        windows_rows.append((str(name.relative_to(ROOT)), f"windows/agiw_win/{name.name}"))
    for name in quoted[0]:
        windows_rows.append((f"windows/{name}", f"windows/{name}"))
    for name in quoted[1]:
        windows_rows.append((f"web/{name}", f"web/{name}"))
    for name in quoted[2]:
        windows_rows.append((f"jaryo/{name.replace(chr(92), '/')}", f"jaryo/{name.replace(chr(92), '/')}"))
    for name in quoted[3]:
        windows_rows.append((name, name))
    # The app icon is installed at the install root from brand/windows (a separate `$files.Add` line in install.ps1).
    windows_rows.append(("brand/windows/agiw.ico", "brand/windows/agiw.ico"))
    windows_rows.append(("windows/install.ps1", "windows/install.ps1"))
    for path in sorted((ROOT / "windows" / "tests").rglob("*")):
        if path.is_file() and not path.is_symlink() and "__pycache__" not in path.parts:
            windows_rows.append((str(path.relative_to(ROOT)), str(path.relative_to(ROOT))))

    seen: set[str] = set()
    rows: list[tuple[str, str]] = []
    for source, archived in [("mac", name) for name in mac_inputs]:
        del source
        if archived not in seen:
            seen.add(archived)
            rows.append((archived, f"mac-web/{archived}"))
    for source, archived in windows_rows:
        archived_name = f"windows-edition/{archived}"
        if archived_name in seen:
            continue
        seen.add(archived_name)
        rows.append((source, archived_name))

    head = git_text("rev-parse", "HEAD")
    status = git_text("status", "--porcelain", "--untracked-files=normal")
    dirty = bool(status)
    # Write beside the destination and rename only after every input succeeds, so a
    # failed export does not leave a directory the next run refuses to replace.
    destination.parent.mkdir(parents=True, exist_ok=True)
    with ExitStack() as stack:
        parent = os.open(destination.parent, os.O_RDONLY | os.O_DIRECTORY)
        stack.callback(os.close, parent)
        root = os.open(ROOT, os.O_RDONLY | os.O_DIRECTORY)
        stack.callback(os.close, root)
        name = f".{destination.name}.{secrets.token_hex(4)}"
        staging = Staging(stack.enter_context(ExitStack()), parent, name)
        cleanup = stack.enter_context(ExitStack())
        cleanup.callback(staging.cleanup)
        manifest_lines = []
        for source, archived in rows:
            path = ROOT / source
            regular_file(path)
            data = read_input(path, root)
            if stat.S_ISLNK(path.lstat().st_mode):
                raise SystemExit(f"Symlink refused: {source}")
            staging.write(Path("payload") / archived, data, 0o644)
            digest = hashlib.sha256(data).hexdigest()
            manifest_lines.append(f"{digest}  {len(data)}  {archived}")
        manifest_lines.sort()
        staging.write("manifest.sha256", ("\n".join(manifest_lines) + "\n").encode())
        staging.write(
            "PROVENANCE.txt",
            "\n".join(
                [
                    "AGIW build-input bundle",
                    f"head: {head or 'not a git checkout'}",
                    f"dirty: {'yes' if dirty else 'no'}",
                    "mac-sync: candidate web and jaryo files from build.sh resources.",
                    "sync-web.sh: not in this repository. Mac receipt path is ~/agiw-suite-appstore/scripts/sync-web.sh.",
                    "Do not copy this bundle onto the dirty App Store tree at HEAD 317aad2.",
                    "That unsigned Debug build is not this head and is not Jaryo acceptance.",
                    "appstore-distribution.sh: not in this repository. Its 27A266a pin was not changed and must not be skipped.",
                    "This bundle is the Jaryo web and Windows edition inputs. It is not the Mac wrapper archive.",
                    "A wrapper archive must pass scripts/check-wrapper-archive.py, including DemoGolden/demo-idle.json.",
                    "The Mac restricted edition may omit online-code-mode.mjs. The Windows web retains Model Tuning Tool compatibility hooks; Windows repair stays denied.",
                    "Xcode 27B52 was the only measured install. Compatibility of that pin was not verified here.",
                    "windows-edition: files named by windows/install.ps1, that script, and windows/tests. No .git directory.",
                    "pipe-host tests and installer/wxs-reader.test.mjs are not in this checkout.",
                    "The PC listen EACCES result on %TEMP%\\*.sock stays a blocked test in that other tree. It was not skipped here.",
                    "WiX is not installed by this export. A parent may install the free official toolchain. That is not MSI acceptance.",
                    "The Windows review is not a pass. The Mac checks had no passing flags.",
                    "",
                ]
            ).encode(),
        )
        if dirty:
            staging.write("GIT-STATUS.txt", (status + "\n").encode())
        archive = Path("agiw-build-inputs.tar")
        with staging.create(archive) as handle:
            with tarfile.open(fileobj=handle, mode="w") as tar:
                for item in ("PROVENANCE.txt", "manifest.sha256", "payload"):
                    staging.add(tar, Path(item))
            handle.seek(0)
            checksum = hashlib.sha256()
            for chunk in iter(lambda: handle.read(1024 * 1024), b""):
                checksum.update(chunk)
        if destination.exists():
            raise SystemExit(f"Refusing to replace {destination}")
        if not os.path.samestat(os.fstat(parent), destination.parent.stat()):
            raise SystemExit("Destination parent changed")
        staging.verify()
        publish(parent, name, destination)
        cleanup.pop_all()
    print(f"files {len(manifest_lines)}")
    print(f"dirty {dirty}")
    print(f"head {head}")
    print(f"sha256 {checksum.hexdigest()}  {destination / archive.name}")


if __name__ == "__main__":
    main()
