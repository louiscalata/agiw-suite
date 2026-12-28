"""Write or check SHA256SUMS.txt for a release folder.

The 1.0.0 download uses one line per file: 64 lowercase hex digits, two spaces,
then the file name. SHA256SUMS.txt itself is not listed. Only regular files in
the folder are included. Subdirectories are not walked.
"""

import argparse
import hashlib
import os
import secrets
import stat
import sys
from contextlib import ExitStack, contextmanager
from pathlib import Path

SUM_NAME = "SHA256SUMS.txt"


@contextmanager
def _directory(folder):
    fd = os.open(folder, os.O_RDONLY | os.O_DIRECTORY)
    try:
        yield fd
    finally:
        os.close(fd)


def _entry(directory, name):
    try:
        return os.stat(name, dir_fd=directory, follow_symlinks=False)
    except FileNotFoundError:
        return None


def _files(directory, writing=False):
    found = []
    listed = os.listdir(directory)
    target = _entry(directory, SUM_NAME)
    for name in listed:
        if name == SUM_NAME:
            continue
        info = _entry(directory, name)
        if info is None:
            continue
        # Two listed spellings are distinct entries even for hard links.
        if (
            name.casefold() == SUM_NAME.casefold()
            and SUM_NAME not in listed
            and target
            and os.path.samestat(info, target)
        ):
            if writing:
                raise SystemExit(f"refusing to replace {name}: matches {SUM_NAME} on this volume")
            continue
        if stat.S_ISREG(info.st_mode):
            found.append(name)
    return sorted(found)


def _read(directory, name):
    fd = os.open(name, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW, dir_fd=directory)
    with os.fdopen(fd, "rb") as handle:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            raise OSError(f"not a regular file: {name}")
        return handle.read()


def _line(directory, name):
    if name.splitlines() != [name]:
        raise SystemExit("refusing to write checksums for a file name containing a line break")
    digest = hashlib.sha256(_read(directory, name)).hexdigest()
    return f"{digest}  {name}\n"


def _publish(folder, directory, name, previous, owns_entry):
    if not os.path.samestat(folder.stat(), os.fstat(directory)):
        raise SystemExit("Checksum directory changed")
    if previous is not None:
        current = _entry(directory, SUM_NAME)
        if not current or not os.path.samestat(previous, current) or stat.S_ISLNK(current.st_mode):
            raise SystemExit(f"refusing to replace {SUM_NAME}")
    if not owns_entry():
        raise SystemExit("Temporary checksum file changed")
    try:
        if previous is None:
            os.link(name, SUM_NAME, src_dir_fd=directory, dst_dir_fd=directory, follow_symlinks=False)
        else:
            os.replace(name, SUM_NAME, src_dir_fd=directory, dst_dir_fd=directory)
    except FileExistsError:
        raise SystemExit(f"refusing to replace {SUM_NAME}") from None
    except OSError as exc:
        raise OSError(exc.errno, exc.strerror, str(folder.absolute() / name), None, str(folder / SUM_NAME)) from exc


def write_sums(folder: Path) -> None:
    with _directory(folder) as directory, ExitStack() as stack:
        previous = _entry(directory, SUM_NAME)
        body = "".join(_line(directory, name) for name in _files(directory, writing=True))
        name = f".{SUM_NAME}.{secrets.token_hex(4)}.tmp"
        fd = os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600, dir_fd=directory)
        opened = os.fstat(fd)

        def owns_entry():
            current = _entry(directory, name)
            return current and os.path.samestat(opened, current)

        try:
            with os.fdopen(fd, "wb") as handle:
                handle.write(body.encode())
                handle.flush()
                os.fchmod(fd, 0o644)
                if not owns_entry():
                    raise SystemExit("Temporary checksum file changed")
                reader = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory)
                stack.callback(os.close, reader)
                if not os.path.samestat(opened, os.fstat(reader)):
                    raise SystemExit("Temporary checksum file changed")
            _publish(folder, directory, name, previous, owns_entry)
        finally:
            if owns_entry():
                os.unlink(name, dir_fd=directory)


def check_sums(folder: Path) -> list[str]:
    """Return a list of problems. An empty list means the sums match."""
    with _directory(folder) as directory:
        return _check_sums(directory)


def _check_sums(directory):
    target = _entry(directory, SUM_NAME)
    if not target or not stat.S_ISREG(target.st_mode):
        return [f"{SUM_NAME} is missing"]
    text = _read(directory, SUM_NAME).decode().replace("\r\n", "\n").replace("\r", "\n")
    if text and not text.endswith("\n"):
        return [f"{SUM_NAME} does not end with a newline"]
    listed = {}
    problems = []
    for raw in text.splitlines():
        if len(raw) < 66 or raw[64:66] != "  ":
            problems.append(f"bad line: {raw!r}")
            continue
        digest, name = raw[:64], raw[66:]
        if len(digest) != 64 or any(char not in "0123456789abcdef" for char in digest):
            problems.append(f"bad digest for {name}")
            continue
        if not name or "/" in name or name in (".", "..", SUM_NAME):
            problems.append(f"bad name {name!r}")
            continue
        if name in listed:
            problems.append(f"duplicate name {name}")
            continue
        listed[name] = digest
    expected = set(_files(directory))
    for name in sorted(expected - set(listed)):
        problems.append(f"missing from {SUM_NAME}: {name}")
    for name, digest in listed.items():
        info = _entry(directory, name) if "\0" not in name else None
        if not info or not stat.S_ISREG(info.st_mode):
            problems.append(f"missing file: {name}")
            continue
        actual = hashlib.sha256(_read(directory, name)).hexdigest()
        if actual != digest:
            problems.append(f"checksum mismatch: {name}")
    return problems


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description="Write or check SHA256SUMS.txt for a release folder.")
    parser.add_argument("folder", type=Path)
    parser.add_argument("--check", action="store_true", help="verify SHA256SUMS.txt instead of writing it")
    args = parser.parse_args(argv)
    folder = args.folder
    if not folder.is_dir():
        print(f"not a folder: {folder}", file=sys.stderr)
        return 2
    if args.check:
        problems = check_sums(folder)
        for problem in problems:
            print(problem, file=sys.stderr)
        return 1 if problems else 0
    write_sums(folder)
    return 0


if __name__ == "__main__":
    sys.exit(main())
