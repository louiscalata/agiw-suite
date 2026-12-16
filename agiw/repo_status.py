from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
import time
from collections.abc import Iterator, Sequence
from pathlib import Path
from typing import Any

SCHEMA = "agiw.repo-status.v1"
COMPARE_SCHEMA = "agiw.repo-compare.v1"
DEFAULT_STATE = Path.home() / ".local" / "state" / "agiw"
DEFAULT_OUT = DEFAULT_STATE / "repos.json"
COMPARE_NAME = "repos-compare.json"
PEER_PREFIX = "repos-peer-"
MACHINE_RE = re.compile(r"^[A-Za-z0-9_-]{1,40}$")
SKIPPED_DIRS = frozenset({"Library", "node_modules", "Applications", "Pictures", "Music", "Movies"})
MAX_DEPTH = 4
MAX_REPOS = 1000
MAX_SNAPSHOT_BYTES = 4 * 1024 * 1024
GIT_TIMEOUT = 20.0
FETCH_TIMEOUT = 90.0
GITHUB_RE = re.compile(
    r"^(?:https://github\.com/|ssh://git@github\.com/|git@github\.com:)([\w.-]+/[\w.-]+?)(?:\.git)?/?$"
)
USERINFO_RE = re.compile(r"^(https?://)[^/@]*@")


def _git_env() -> dict[str, str]:
    environment = {key: os.environ[key] for key in ("PATH", "HOME", "SSH_AUTH_SOCK", "LANG") if key in os.environ}
    environment["GIT_TERMINAL_PROMPT"] = "0"
    environment["GIT_SSH_COMMAND"] = "ssh -o BatchMode=yes -o ConnectTimeout=10"
    environment["GIT_OPTIONAL_LOCKS"] = "0"
    return environment


def _git(path: Path, args: Sequence[str], timeout: float = GIT_TIMEOUT) -> str | None:
    try:
        completed = subprocess.run(
            ["git", "-C", str(path), *args],
            capture_output=True,
            text=True,
            timeout=timeout,
            env=_git_env(),
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if completed.returncode != 0:
        return None
    return completed.stdout


def clean_url(url: str | None) -> str | None:
    if url is None:
        return None
    return USERINFO_RE.sub(r"\1", url.strip())


def github_slug(url: str | None) -> str | None:
    if url is None:
        return None
    match = GITHUB_RE.match(url)
    return match.group(1).lower() if match else None


def discover(roots: Sequence[Path], max_depth: int = MAX_DEPTH, limit: int = MAX_REPOS) -> list[Path]:
    found: list[Path] = []
    seen: set[Path] = set()
    for root in roots:
        for path in _walk(root, max_depth):
            real = path.resolve()
            if real not in seen:
                seen.add(real)
                found.append(path)
            if len(found) >= limit:
                return sorted(found)
    return sorted(found)


def _walk(directory: Path, depth: int) -> Iterator[Path]:
    if (directory / ".git").exists():
        yield directory
        return
    if depth <= 0:
        return
    try:
        children = sorted(os.scandir(directory), key=lambda entry: entry.name)
    except OSError:
        return
    for entry in children:
        if entry.name.startswith(".") or entry.name in SKIPPED_DIRS:
            continue
        if entry.is_dir(follow_symlinks=False):
            yield from _walk(Path(entry.path), depth - 1)


def _branches(path: Path) -> list[dict[str, Any]] | None:
    output = _git(
        path,
        [
            "for-each-ref",
            "--format=%(refname:short)%00%(objectname)%00%(upstream:short)%00%(upstream:track)",
            "refs/heads",
        ],
    )
    if output is None:
        return None
    branches = []
    for line in output.splitlines():
        parts = line.split("\0")
        if len(parts) != 4:
            continue
        name, sha, upstream, track = parts
        ahead = re.search(r"ahead (\d+)", track)
        behind = re.search(r"behind (\d+)", track)
        gone = "gone" in track
        branches.append(
            {
                "name": name,
                "head": sha,
                "upstream": upstream or None,
                "upstream_gone": gone,
                "ahead": int(ahead.group(1)) if ahead else (0 if upstream and not gone else None),
                "behind": int(behind.group(1)) if behind else (0 if upstream and not gone else None),
            }
        )
    return branches


def _dirty_count(path: Path) -> int | None:
    output = _git(path, ["status", "--porcelain=v1", "-z", "--untracked-files=normal"])
    if output is None:
        return None
    items = iter(output.split("\0"))
    count = 0
    for item in items:
        if not item:
            continue
        count += 1
        if item[:1] in {"R", "C"}:
            next(items, None)
    return count


def _last_commit(path: Path) -> dict[str, Any] | None:
    output = _git(path, ["log", "-1", "--format=%H%x00%ct"])
    if not output:
        return None
    parts = output.strip().split("\0")
    if len(parts) != 2 or not parts[1].isdigit():
        return None
    return {"sha": parts[0], "time": int(parts[1])}


def fetch(path: Path, slug: str | None, fetched: set[str]) -> str:
    if slug is None:
        return "skipped"
    common = _git(path, ["rev-parse", "--path-format=absolute", "--git-common-dir"])
    key = common.strip() if common else str(path)
    if key in fetched:
        return "shared"
    fetched.add(key)
    return "ok" if _git(path, ["fetch", "--prune", "--quiet", "origin"], FETCH_TIMEOUT) is not None else "failed"


def inspect(path: Path, do_fetch: bool, fetched: set[str] | None = None) -> dict[str, Any]:
    origin = _git(path, ["remote", "get-url", "origin"])
    url = clean_url(origin) if origin else None
    slug = github_slug(url)
    head = _git(path, ["rev-parse", "--abbrev-ref", "HEAD"])
    branch = head.strip() if head else None
    return {
        "path": str(path),
        "origin": url,
        "github": slug,
        "fetch": fetch(path, slug, set() if fetched is None else fetched) if do_fetch else "not_run",
        "branch": None if branch == "HEAD" else branch,
        "detached": branch == "HEAD",
        "dirty_files": _dirty_count(path),
        "last_commit": _last_commit(path),
        "branches": _branches(path),
    }


def snapshot(roots: Sequence[Path], machine: str, do_fetch: bool, now: float | None = None) -> dict[str, Any]:
    found = discover(roots, limit=MAX_REPOS + 1)
    fetched: set[str] = set()
    return {
        "schema": SCHEMA,
        "machine": machine,
        "generated_at": int(time.time() if now is None else now),
        "fetch": do_fetch,
        "roots": [str(root) for root in roots],
        "truncated": len(found) > MAX_REPOS,
        "repos": [inspect(path, do_fetch, fetched) for path in found[:MAX_REPOS]],
    }


def write_atomic(path: Path, data: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    descriptor, temporary = tempfile.mkstemp(prefix=".repos-", dir=path.parent)
    try:
        with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
            json.dump(data, handle, separators=(",", ":"), sort_keys=True)
        os.chmod(temporary, 0o600)
        os.replace(temporary, path)
    except BaseException:
        Path(temporary).unlink(missing_ok=True)
        raise


def load(path: Path) -> dict[str, Any] | None:
    try:
        if path.stat().st_size > MAX_SNAPSHOT_BYTES:
            return None
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    if not isinstance(data, dict) or data.get("schema") != SCHEMA or not isinstance(data.get("repos"), list):
        return None
    if not isinstance(data.get("machine"), str) or not isinstance(data.get("generated_at"), int):
        return None
    return data


def _attention(repo: dict[str, Any]) -> list[str]:
    reasons = []
    if repo.get("dirty_files"):
        reasons.append("uncommitted")
    if repo.get("detached"):
        reasons.append("detached")
    if repo.get("github") is None:
        reasons.append("not_on_github")
    if repo.get("fetch") == "failed":
        reasons.append("fetch_failed")
    for branch in repo.get("branches") or []:
        if branch.get("upstream") is None:
            reasons.append("branch_without_upstream")
        elif branch.get("upstream_gone"):
            reasons.append("upstream_gone")
        elif branch.get("ahead"):
            reasons.append("unpushed")
    return sorted(set(reasons))


def compare(snapshots: Sequence[dict[str, Any]], now: float | None = None) -> dict[str, Any]:
    current = time.time() if now is None else now
    machines = {}
    by_slug: dict[str, dict[str, dict[str, str]]] = {}
    rows = []
    for data in snapshots:
        machine = data["machine"]
        machines[machine] = {
            "generated_at": data["generated_at"],
            "age_seconds": int(current - data["generated_at"]),
            "truncated": data.get("truncated") is not False,
        }
        for repo in data["repos"]:
            reasons = _attention(repo)
            rows.append(
                {
                    "machine": machine,
                    "path": repo.get("path"),
                    "github": repo.get("github"),
                    "branch": repo.get("branch"),
                    "dirty_files": repo.get("dirty_files"),
                    "attention": reasons,
                }
            )
            slug = repo.get("github")
            if slug is None:
                continue
            heads = by_slug.setdefault(slug, {})
            for branch in repo.get("branches") or []:
                heads.setdefault(branch["name"], {}).setdefault(machine, branch["head"])
    differences = []
    for slug in sorted(by_slug):
        for name in sorted(by_slug[slug]):
            heads = by_slug[slug][name]
            missing = sorted(set(machines) - set(heads))
            if len(set(heads.values())) > 1 or (missing and len(machines) > 1):
                differences.append({"github": slug, "branch": name, "heads": heads, "missing_on": missing})
    return {
        "schema": COMPARE_SCHEMA,
        "machines": machines,
        "repos": rows,
        "needs_attention": [row for row in rows if row["attention"]],
        "branch_differences": differences,
    }


def peers(state: Path, machine: str) -> list[dict[str, Any]]:
    found = []
    for path in sorted(state.glob(PEER_PREFIX + "*.json")):
        data = load(path)
        if data is not None and data["machine"] != machine:
            found.append(data)
    return found


def sync(state: Path, roots: Sequence[Path], machine: str, do_fetch: bool) -> dict[str, Any]:
    local = snapshot(roots, machine, do_fetch)
    write_atomic(state / DEFAULT_OUT.name, local)
    merged = compare([local, *peers(state, machine)])
    write_atomic(state / COMPARE_NAME, merged)
    return merged


def accept_peer(state: Path, raw: bytes) -> str | None:
    if len(raw) > MAX_SNAPSHOT_BYTES:
        return None
    try:
        data = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, ValueError, RecursionError):
        return None
    if not isinstance(data, dict) or data.get("schema") != SCHEMA or not isinstance(data.get("repos"), list):
        return None
    machine = data.get("machine")
    if (
        not isinstance(machine, str)
        or not MACHINE_RE.fullmatch(machine)
        or not isinstance(data.get("generated_at"), int)
    ):
        return None
    write_atomic(state / f"{PEER_PREFIX}{machine}.json", data)
    return machine


def open_in_fork(path: Path) -> int:
    if not (path / ".git").exists():
        return 2
    return subprocess.run(["open", "-a", "Fork", str(path)], check=False, timeout=30).returncode


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="agiw-repo-status")
    commands = parser.add_subparsers(dest="command", required=True)
    scan = commands.add_parser("scan")
    scan.add_argument("--root", action="append", required=True)
    scan.add_argument("--machine", required=True)
    scan.add_argument("--fetch", action="store_true")
    scan.add_argument("--out", default=str(DEFAULT_OUT))
    together = commands.add_parser("sync")
    together.add_argument("--root", action="append", required=True)
    together.add_argument("--machine", required=True)
    together.add_argument("--fetch", action="store_true")
    together.add_argument("--state", default=str(DEFAULT_STATE))
    peer = commands.add_parser("accept-peer")
    peer.add_argument("--state", default=str(DEFAULT_STATE))
    show = commands.add_parser("compare")
    show.add_argument("snapshot", nargs="+")
    fork = commands.add_parser("open")
    fork.add_argument("path")
    return parser


def main(argv: Sequence[str] | None = None, platform: str = sys.platform) -> int:
    args = _parser().parse_args(argv)
    if platform != "darwin":
        sys.stderr.write("agiw repo status supports macOS only; nothing was changed.\n")
        return 2
    if args.command == "scan":
        roots = [Path(root).expanduser() for root in args.root]
        write_atomic(Path(args.out).expanduser(), snapshot(roots, args.machine, args.fetch))
        return 0
    if args.command == "sync":
        if not MACHINE_RE.fullmatch(args.machine):
            sys.stderr.write("MACHINE_INVALID\n")
            return 2
        roots = [Path(root).expanduser() for root in args.root]
        sync(Path(args.state).expanduser(), roots, args.machine, args.fetch)
        return 0
    if args.command == "accept-peer":
        if accept_peer(Path(args.state).expanduser(), sys.stdin.buffer.read(MAX_SNAPSHOT_BYTES + 1)) is None:
            sys.stderr.write("SNAPSHOT_INVALID\n")
            return 2
        return 0
    if args.command == "compare":
        loaded = [load(Path(item).expanduser()) for item in args.snapshot]
        if any(item is None for item in loaded):
            sys.stderr.write("SNAPSHOT_INVALID\n")
            return 2
        sys.stdout.write(json.dumps(compare([item for item in loaded if item is not None]), indent=1) + "\n")
        return 0
    return open_in_fork(Path(args.path).expanduser())


if __name__ == "__main__":
    raise SystemExit(main())
