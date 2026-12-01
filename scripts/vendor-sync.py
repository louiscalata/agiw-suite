# Copyright 2026 Louis Calata
# SPDX-License-Identifier: Apache-2.0
"""Sync or check a vendored Nisi GitHub release."""

from __future__ import annotations

import argparse
import ctypes
import hashlib
import io
import json
import os
import pathlib
import re
import shutil
import stat
import sys
import tarfile
import urllib.error
import urllib.parse
import urllib.request

RELEASES = "https://github.com/louiscalata/nisi/releases"
TAG = re.compile(r"v[0-9]+\.[0-9]+\.[0-9]+(?:-[a-zA-Z0-9]+(?:[.-][a-zA-Z0-9]+)*)?")
SHA256 = re.compile(r"[a-f0-9]{64}")
PATH_PART = re.compile(r"[a-zA-Z0-9._-]+")
DEVICE = re.compile(r"(?:con|prn|aux|nul|com[0-9]|lpt[0-9])(?:\..*)?", re.IGNORECASE)
MANIFEST = "manifest.json"
MAX_ARCHIVE_BYTES = 64 * 1024 * 1024
MAX_EXTRACTED_BYTES = 64 * 1024 * 1024
ROOT_ENTRIES = {MANIFEST, "package"}
AT_FDCWD = -100
RENAME_NOREPLACE = 1
RENAME_EXCL = 4


class ReleaseRedirects(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        url = urllib.parse.urlsplit(newurl)
        if url.scheme != "https" or url.hostname not in {
            "github.com",
            "objects.githubusercontent.com",
            "release-assets.githubusercontent.com",
        }:
            raise ValueError("Unexpected GitHub release redirect")
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def download(url: str, limit: int) -> bytes:
    try:
        with urllib.request.build_opener(ReleaseRedirects()).open(url, timeout=30) as response:
            return response.read(limit + 1)
    except urllib.error.URLError as exc:
        raise ValueError(f"Could not download {url}") from exc


def digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def unique_keys(items):
    result = {}
    for key, value in items:
        if key in result:
            raise ValueError("Duplicate JSON key")
        result[key] = value
    return result


def asset_url(tag: str, name: str) -> str:
    return f"{RELEASES}/download/{tag}/{name}"


def path_parts(name: str) -> list[str]:
    parts = name.split("/")
    if any(not PATH_PART.fullmatch(part) or part.endswith(".") or DEVICE.fullmatch(part) for part in parts):
        raise ValueError(f"Unsafe package path: {name!r}")
    return parts


def parse_manifest(data: bytes) -> dict:
    manifest = json.loads(data, object_pairs_hook=unique_keys)
    if not isinstance(manifest, dict) or type(manifest.get("schema")) is not int or manifest["schema"] != 1:
        raise ValueError("Expected a schema 1 manifest")
    tag = "v" + manifest["version"]
    if not TAG.fullmatch(tag) or manifest["name"] != "nisi":
        raise ValueError("Invalid Nisi release identity")
    if manifest["source_url"] != f"{RELEASES}/tag/{tag}" or manifest["archive_url"] != asset_url(
        tag, f"nisi-{tag[1:]}.tgz"
    ):
        raise ValueError("Manifest URLs must match the Nisi GitHub release tag")
    if type(manifest["archive_bytes"]) is not int or not 0 < manifest["archive_bytes"] <= MAX_ARCHIVE_BYTES:
        raise ValueError(f"Invalid archive size: expected 1 to {MAX_ARCHIVE_BYTES} bytes")
    if not SHA256.fullmatch(manifest["archive_sha256"]) or not re.fullmatch(r"[a-f0-9]{40}", manifest["source_commit"]):
        raise ValueError("Invalid archive hash or source commit")
    if not all(isinstance(manifest[field], str) and manifest[field] for field in ("license", "node_requirement")):
        raise ValueError("Invalid package metadata")
    files = manifest["files"]
    if not isinstance(files, dict) or not files:
        raise ValueError("Expected package file hashes")
    for name, expected in files.items():
        path_parts(name)
        if not SHA256.fullmatch(expected):
            raise ValueError(f"Invalid file hash: {name}")
    return manifest


def mode(path: pathlib.Path) -> int:
    metadata = path.lstat()
    if getattr(metadata, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
        return stat.S_IFLNK
    return metadata.st_mode


def regular_bytes(path: pathlib.Path, limit: int | None = None) -> bytes:
    if not stat.S_ISREG(mode(path)):
        raise ValueError(f"Expected a regular file: {path.name}")
    with path.open("rb") as source:
        return source.read() if limit is None else source.read(limit + 1)


def package_state(directory: pathlib.Path, files: dict[str, str]) -> dict[str, tuple[int, str | None]]:
    if not stat.S_ISDIR(mode(directory)):
        raise ValueError(f"Expected a package directory: {directory.name}")
    actual = {entry.name: entry for entry in directory.iterdir()}
    if actual.keys() - {name.split("/", 1)[0] for name in files}:
        raise ValueError(f"Package entries differ from manifest: {directory.name}")
    children: dict[str, dict[str, str]] = {}
    for name, expected in files.items():
        head, separator, tail = name.partition("/")
        if separator:
            children.setdefault(head, {})[tail] = expected
    state = {}
    for name, entry in actual.items():
        if name in children:
            state[name] = (mode(entry), None)
            state.update((f"{name}/{tail}", value) for tail, value in package_state(entry, children[name]).items())
        else:
            state[name] = (mode(entry), digest(regular_bytes(entry)))
    return state


def check(dest: pathlib.Path) -> dict:
    if not stat.S_ISDIR(mode(dest)) or {entry.name for entry in dest.iterdir()} != ROOT_ENTRIES:
        raise ValueError("Expected a vendor directory containing only manifest.json and package/")
    manifest = parse_manifest(regular_bytes(dest / MANIFEST))
    if "package.json" not in manifest["files"]:
        raise ValueError("Manifest must include package.json")
    package = dest / "package"
    state = package_state(package, manifest["files"])
    if {name for name, (_, hash_) in state.items() if hash_ is not None} != manifest["files"].keys():
        raise ValueError(f"Package entries differ from manifest: {package.name}")
    for name, expected in manifest["files"].items():
        if state[name][1] != expected:
            raise ValueError(f"File hash mismatch: {package / name}")
    cli = "bin/nisi.mjs"
    if cli not in manifest["files"]:
        raise ValueError(f"Manifest must include {cli}")
    if os.name == "posix" and not state[cli][0] & stat.S_IXUSR:
        raise ValueError(f"Expected an owner-executable CLI: {cli}")
    metadata = json.loads(regular_bytes(package / "package.json"), object_pairs_hook=unique_keys)
    if not isinstance(metadata, dict) or any(metadata.get(key) != manifest[key] for key in ("name", "version")):
        raise ValueError("package.json name or version does not match the manifest")
    if metadata.get("license") != manifest["license"]:
        raise ValueError("package.json license does not match the manifest")
    engines = metadata.get("engines")
    if not isinstance(engines, dict) or engines.get("node") != manifest["node_requirement"]:
        raise ValueError("package.json engines.node does not match the manifest")
    return manifest


def pinned_manifest(tag: str, pin: bytes | None, archive: pathlib.Path | None) -> tuple[dict, bytes]:
    if pin is not None:
        current = parse_manifest(pin)
        if tag == "v" + current["version"]:
            return current, pin
    if archive is None:
        data = download(asset_url(tag, MANIFEST), 65_536)
        if len(data) > 65_536:
            raise ValueError("Release manifest too large")
    else:
        data = regular_bytes(archive.with_name(MANIFEST))
    manifest = parse_manifest(data)
    if tag != "v" + manifest["version"]:
        raise ValueError("Manifest version does not match --tag")
    return manifest, data


def unpack(data: bytes, stage: pathlib.Path, manifest: dict) -> None:
    if len(data) != manifest["archive_bytes"] or digest(data) != manifest["archive_sha256"]:
        raise ValueError("Archive size or SHA-256 mismatch")
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as archive:
        extracted = 0
        for member in archive:
            parts = path_parts(member.name)
            if parts[0] != "package" or not (member.isdir() or (len(parts) > 1 and member.isfile())):
                raise ValueError(f"Unexpected archive entry: {member.name!r}")
            target = stage.joinpath(*parts)
            if member.isdir():
                target.mkdir(parents=True, exist_ok=True)
                continue
            if "/".join(parts[1:]) not in manifest["files"]:
                raise ValueError(f"Unexpected archive file: {member.name!r}")
            if member.size < 0 or member.size > MAX_EXTRACTED_BYTES - extracted:
                raise ValueError(f"Extracted package exceeds {MAX_EXTRACTED_BYTES} bytes")
            extracted += member.size
            target.parent.mkdir(parents=True, exist_ok=True)
            with archive.extractfile(member) as source, target.open("xb") as output:
                remaining = member.size
                while remaining:
                    chunk = source.read(min(1024 * 1024, remaining))
                    if not chunk:
                        raise ValueError(f"Truncated archive file: {member.name!r}")
                    output.write(chunk)
                    remaining -= len(chunk)
            if member.mode & 0o111:
                target.chmod(stat.S_IMODE(target.stat().st_mode) | (member.mode & 0o111))


def vendor_state(path: pathlib.Path) -> tuple:
    dest_mode = mode(path)
    if not stat.S_ISDIR(dest_mode):
        raise ValueError("Expected a dedicated vendor destination")
    entries = {entry.name for entry in path.iterdir()}
    if entries - ROOT_ENTRIES or ("package" in entries and MANIFEST not in entries):
        raise ValueError("Expected a dedicated vendor destination")
    pin_path = path / MANIFEST
    pin_mode = mode(pin_path) if MANIFEST in entries else None
    pin = regular_bytes(pin_path) if pin_mode is not None else None
    manifest = parse_manifest(pin) if pin is not None else None
    package = path / "package"
    state = (mode(package), package_state(package, manifest["files"])) if "package" in entries else None
    identity = path.lstat()
    return identity.st_dev, identity.st_ino, pin, state, dest_mode, pin_mode


def rename_no_replace(source: pathlib.Path, target: pathlib.Path) -> None:
    if os.name == "nt":
        source.rename(target)
        return
    libc = ctypes.CDLL(None, use_errno=True)
    src, dst = os.fsencode(source), os.fsencode(target)
    try:
        if sys.platform == "darwin":
            result = libc.renamex_np(src, dst, RENAME_EXCL)
        elif sys.platform.startswith("linux"):
            result = libc.renameat2(AT_FDCWD, src, AT_FDCWD, dst, RENAME_NOREPLACE)
        else:
            raise OSError("Atomic directory rename without replacement is unavailable on this platform")
    except AttributeError as exc:
        raise OSError("Atomic directory rename without replacement is unavailable") from exc
    if result != 0:
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error), str(source), None, str(target))


def sync(tag: str, dest: pathlib.Path, archive: pathlib.Path | None) -> dict:
    if not TAG.fullmatch(tag):
        raise ValueError("Expected a release tag such as v0.3.2")
    dest.parent.mkdir(parents=True, exist_ok=True)
    work = dest.with_name(dest.name + ".sync")
    stage, previous = work / "next", work / "previous"
    try:
        work.mkdir()
    except FileExistsError as exc:
        raise ValueError(f"Sync workspace already exists: {work}. See the Nisi guide for recovery.") from exc
    published = False
    backup_moved = False
    try:
        before = vendor_state(dest) if dest.exists() or dest.is_symlink() else None
        manifest, pin = pinned_manifest(tag, before[2] if before is not None else None, archive)
        size = manifest["archive_bytes"]
        data = download(manifest["archive_url"], size) if archive is None else regular_bytes(archive, size)
        stage.mkdir()
        unpack(data, stage, manifest)
        (stage / MANIFEST).write_bytes(pin)
        check(stage)
        if before is not None:
            rename_no_replace(dest, previous)
            backup_moved = True
            if vendor_state(previous) != before:
                raise ValueError("Vendor destination changed during staging")
        rename_no_replace(stage, dest)
        published = True
    finally:
        if not published:
            if backup_moved and not (dest.exists() or dest.is_symlink()):
                rename_no_replace(previous, dest)
            if not (previous.exists() or previous.is_symlink()):
                shutil.rmtree(work)
    if before is not None:
        sys.stderr.write(f"Published {dest}. Previous bundle retained at {previous} for manual cleanup.\n")
    else:
        try:
            work.rmdir()
        except OSError:
            sys.stderr.write(f"Published {dest}. Workspace cleanup is pending at {work}.\n")
    return manifest


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    sync_args = commands.add_parser("sync")
    sync_args.add_argument("--tag", required=True)
    sync_args.add_argument("--archive", type=pathlib.Path)
    check_args = commands.add_parser("check")
    for command in (sync_args, check_args):
        command.add_argument("--dest", type=pathlib.Path, required=True)
    args = parser.parse_args()
    try:
        dest = args.dest.absolute()
        manifest = sync(args.tag, dest, args.archive) if args.command == "sync" else check(dest)
    except (OSError, EOFError, ValueError, TypeError, KeyError, tarfile.TarError) as exc:
        sys.stderr.write(f"Nisi vendor {args.command} failed: {exc}\n")
        return 1
    sys.stdout.write(f"Nisi {manifest['version']} {args.command} passed ({len(manifest['files'])} files)\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
