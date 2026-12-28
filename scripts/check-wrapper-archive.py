#!/usr/bin/env python3
"""Reject a Mac wrapper archive that omits the edition fixtures or ships the heavy runtime binary.

The c613856 native run passed only after a fresh extract whose manifest included the
Test and Fixture files. An earlier thin archive omitted them. This checker fails closed
on that shape. It does not modify App/Resources and it does not publish a remote.
"""

from __future__ import annotations

import hashlib
import io
import re
import sys
import tarfile
from pathlib import Path

REQUIRED = (
    "Packages/AgiwCore/Tests/AgiwCoreTests/Fixtures/DemoGolden/demo-idle.json",
    "Packages/AgiwCore/Tests/AgiwCoreTests/Fixtures/DemoGolden/demo-generating.json",
    "Packages/AgiwCore/Tests/AgiwCoreTests/Fixtures/DemoGolden/demo-memory-watch.json",
    "Packages/AgiwCore/Tests/AgiwCoreTests/Fixtures/DemoGolden/demo-recovering.json",
    "scripts/appstore-distribution.sh",
    "scripts/check-web-edition.sh",
    "scripts/web-edition/test_web_edition.mjs",
    "scripts/web-edition/feature-denylist.txt",
    "scripts/web-edition/engine.mjs",
    "RUNTIME-MANIFEST.sha256",
)

# Source-only archives keep the entitlement and the runtime manifest, not the node binary.
FORBIDDEN = (
    "VendorRuntime/NisiNode",
    "App/Resources/node-runtime/bin/node",
)


def relative_member(name: str) -> str | None:
    """A safe relative path, or None when the name is absolute or contains '.' or '..'."""
    if not name or name.startswith(("/", "\\")) or (len(name) >= 2 and name[1] == ":"):
        return None
    parts = []
    for part in name.split("/"):
        if part == "":
            continue
        if part in {".", ".."}:
            return None
        parts.append(part)
    return "/".join(parts) if parts else None


def names_of(archive: Path) -> tuple[set[str], list[str]]:
    raw = archive.read_bytes()
    with tarfile.open(fileobj=io.BytesIO(raw), mode="r:*") as tar:
        found = set()
        unsafe = []
        remaining = 1 << 20  # Bound expanded diagnostics from shared PAX paths.
        for member in tar.getmembers():
            relative = relative_member(member.name)
            if relative is None:
                if member.name:
                    remaining -= len("unsafe member name ") + len(member.name)
                    if remaining < 0:
                        raise tarfile.ReadError("too many unsafe member names")
                    unsafe.append(member.name)
                continue
            found.add(relative)
        return found, unsafe


def regular_files_of(archive: Path) -> set[str]:
    raw = archive.read_bytes()
    with tarfile.open(fileobj=io.BytesIO(raw), mode="r:*") as tar:
        files = set()
        for member in tar.getmembers():
            relative = relative_member(member.name)
            if relative is not None and member.isfile():
                files.add(relative)
        return files


def text_of(archive: Path, suffix: str) -> str:
    with tarfile.open(archive, mode="r:*") as tar:
        for member in tar.getmembers():
            if relative_member(member.name) == suffix:
                handle = tar.extractfile(member)
                if handle is None:
                    raise SystemExit(f"missing text {suffix}")
                return handle.read().decode("utf-8")
    raise SystemExit(f"missing {suffix}")


def check(archive: Path) -> list[str]:
    if not archive.is_file():
        return [f"missing archive {archive}"]
    problems = []
    found, unsafe = names_of(archive)
    files = regular_files_of(archive)
    for path in REQUIRED:
        if path not in files:
            problems.append(f"missing {path}")
    for path in FORBIDDEN:
        if path in found:
            problems.append(f"forbidden binary {path}")
    for name in unsafe:
        problems.append(f"unsafe member name {name}")
    if not problems:
        script = text_of(archive, "scripts/appstore-distribution.sh")
        if "RELEASE_XCODE_BUILD=27A266a" not in script:
            problems.append("distribution pin 27A266a is absent")
        # Same line, either order. A skip somewhere else in the file is not a pin skip.
        if re.search(r"skip.*27A266a|27A266a.*skip", script, re.IGNORECASE):
            problems.append("distribution script names a skip for the pin")
    return problems


def main() -> None:
    if len(sys.argv) != 2:
        raise SystemExit("usage: check-wrapper-archive.py ARCHIVE")
    archive = Path(sys.argv[1])
    problems = check(archive)
    digest = hashlib.sha256(archive.read_bytes()).hexdigest() if archive.is_file() else "absent"
    if problems:
        print(f"wrapper archive {digest} FAILED")
        for problem in problems:
            print(f"- {problem}")
        raise SystemExit(1)
    print(f"wrapper archive {digest} OK required={len(REQUIRED)} forbidden=0")


if __name__ == "__main__":
    main()
