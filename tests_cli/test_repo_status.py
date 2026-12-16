from __future__ import annotations

import json
import os
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from agiw import repo_status as rs  # noqa: E402

GIT_ENV = {
    "GIT_AUTHOR_NAME": "t",
    "GIT_AUTHOR_EMAIL": "t@example.invalid",
    "GIT_COMMITTER_NAME": "t",
    "GIT_COMMITTER_EMAIL": "t@example.invalid",
    "GIT_CONFIG_GLOBAL": os.devnull,
    "GIT_CONFIG_NOSYSTEM": "1",
}


def git(path: Path, *args: str) -> str:
    env = {**os.environ, **GIT_ENV}
    return subprocess.run(
        ["git", "-C", str(path), *args], capture_output=True, text=True, check=True, env=env
    ).stdout.strip()


def make_repo(path: Path, branch: str = "main") -> Path:
    path.mkdir(parents=True)
    git(path, "init", "-q", "-b", branch)
    git(path, "config", "commit.gpgsign", "false")
    (path / "a.txt").write_text("a\n")
    git(path, "add", "a.txt")
    git(path, "commit", "-q", "-m", "one")
    return path


class GitConfigIsolation(unittest.TestCase):
    def setUp(self) -> None:
        patcher = mock.patch.dict(os.environ, GIT_ENV)
        patcher.start()
        self.addCleanup(patcher.stop)
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.tmp = Path(directory.name)


class UrlTests(unittest.TestCase):
    def test_clean_url_strips_userinfo(self) -> None:
        self.assertEqual(rs.clean_url("https://x:tok@github.com/a/b.git\n"), "https://github.com/a/b.git")
        self.assertEqual(rs.clean_url("git@github.com:a/b.git"), "git@github.com:a/b.git")
        self.assertIsNone(rs.clean_url(None))

    def test_github_slug_forms(self) -> None:
        for url in (
            "https://github.com/Louis/Repo.git",
            "https://github.com/louis/repo",
            "git@github.com:louis/repo.git",
            "ssh://git@github.com/louis/repo.git",
        ):
            with self.subTest(url=url):
                self.assertEqual(rs.github_slug(url), "louis/repo")
        for url in ("/Users/x/repo", "https://gitlab.com/a/b", "https://github.com/a", None):
            with self.subTest(url=url):
                self.assertIsNone(rs.github_slug(url))


class DiscoverTests(GitConfigIsolation):
    def test_finds_nested_repos_and_skips_library_hidden_and_inner(self) -> None:
        outer = make_repo(self.tmp / "work" / "outer")
        make_repo(outer / "vendor" / "inner")
        deep = make_repo(self.tmp / "drafts" / "x" / "deep")
        make_repo(self.tmp / "Library" / "hidden-by-name")
        make_repo(self.tmp / ".cache" / "hidden-by-dot")
        self.assertEqual(rs.discover([self.tmp]), sorted([outer, deep]))

    def test_depth_limit_and_duplicate_roots(self) -> None:
        repo = make_repo(self.tmp / "a" / "b" / "c")
        self.assertEqual(rs.discover([self.tmp], max_depth=2), [])
        self.assertEqual(rs.discover([self.tmp, self.tmp / "a"], max_depth=3), [repo])

    def test_snapshot_marks_truncation(self) -> None:
        for name in ("a", "b", "c"):
            make_repo(self.tmp / name)
        with mock.patch.object(rs, "MAX_REPOS", 2):
            data = rs.snapshot([self.tmp], "m", do_fetch=False, now=5)
        self.assertTrue(data["truncated"])
        self.assertEqual([Path(repo["path"]).name for repo in data["repos"]], ["a", "b"])
        with mock.patch.object(rs, "MAX_REPOS", 3):
            self.assertFalse(rs.snapshot([self.tmp], "m", do_fetch=False, now=5)["truncated"])

    def test_missing_root_is_empty(self) -> None:
        self.assertEqual(rs.discover([self.tmp / "nope"]), [])


class InspectTests(GitConfigIsolation):
    def test_clean_repo_without_origin(self) -> None:
        repo = make_repo(self.tmp / "r")
        info = rs.inspect(repo, do_fetch=True)
        self.assertEqual(info["branch"], "main")
        self.assertFalse(info["detached"])
        self.assertEqual(info["dirty_files"], 0)
        self.assertIsNone(info["origin"])
        self.assertIsNone(info["github"])
        self.assertEqual(info["fetch"], "skipped")
        self.assertEqual(info["last_commit"]["sha"], git(repo, "rev-parse", "HEAD"))
        self.assertEqual(
            info["branches"],
            [
                {
                    "name": "main",
                    "head": git(repo, "rev-parse", "HEAD"),
                    "upstream": None,
                    "upstream_gone": False,
                    "ahead": None,
                    "behind": None,
                }
            ],
        )

    def test_dirty_count_counts_a_rename_once(self) -> None:
        repo = make_repo(self.tmp / "r")
        git(repo, "mv", "a.txt", "b.txt")
        (repo / "new.txt").write_text("n\n")
        (repo / "c d.txt").write_text("space\n")
        self.assertEqual(rs.inspect(repo, do_fetch=False)["dirty_files"], 3)

    def test_ahead_behind_and_gone_against_local_origin(self) -> None:
        upstream = make_repo(self.tmp / "up")
        clone = self.tmp / "clone"
        git(self.tmp, "clone", "-q", str(upstream), str(clone))
        git(clone, "config", "commit.gpgsign", "false")
        (clone / "local.txt").write_text("l\n")
        git(clone, "add", "local.txt")
        git(clone, "commit", "-q", "-m", "local")
        (upstream / "remote.txt").write_text("r\n")
        git(upstream, "add", "remote.txt")
        git(upstream, "commit", "-q", "-m", "remote")
        git(upstream, "branch", "topic")
        git(clone, "fetch", "-q")
        git(clone, "branch", "-q", "--track", "topic", "origin/topic")
        git(upstream, "branch", "-q", "-D", "topic")
        git(clone, "fetch", "-q", "--prune")
        info = rs.inspect(clone, do_fetch=True)
        self.assertEqual(info["fetch"], "skipped")
        self.assertEqual(info["origin"], str(upstream))
        branches = {branch["name"]: branch for branch in info["branches"]}
        self.assertEqual((branches["main"]["ahead"], branches["main"]["behind"]), (1, 1))
        self.assertTrue(branches["topic"]["upstream_gone"])
        self.assertIsNone(branches["topic"]["ahead"])

    def test_detached_head(self) -> None:
        repo = make_repo(self.tmp / "r")
        git(repo, "checkout", "-q", "--detach")
        info = rs.inspect(repo, do_fetch=False)
        self.assertTrue(info["detached"])
        self.assertIsNone(info["branch"])
        self.assertEqual(info["fetch"], "not_run")

    def test_github_origin_fetch_result(self) -> None:
        repo = make_repo(self.tmp / "r")
        git(repo, "remote", "add", "origin", "https://user:secret@github.com/louis/r.git")
        calls = []
        real = rs._git

        def fake(path, args, timeout=rs.GIT_TIMEOUT):
            calls.append(list(args))
            return None if args[0] == "fetch" else real(path, args, timeout)

        fetched: set[str] = set()
        with mock.patch.object(rs, "_git", fake):
            self.assertEqual(rs.fetch(repo, "louis/r", fetched), "failed")
            self.assertEqual(rs.fetch(repo, "louis/r", fetched), "shared")
        self.assertEqual(calls.count(["fetch", "--prune", "--quiet", "origin"]), 1)
        self.assertEqual(fetched, {str((repo / ".git").resolve())})
        info = rs.inspect(repo, do_fetch=False)
        self.assertEqual(info["origin"], "https://github.com/louis/r.git")
        self.assertEqual(info["github"], "louis/r")
        self.assertNotIn("secret", json.dumps(info))

    def test_worktrees_share_one_fetch(self) -> None:
        repo = make_repo(self.tmp / "src" / "r")
        git(repo, "remote", "add", "origin", "git@github.com:louis/r.git")
        git(repo, "worktree", "add", "-q", str(self.tmp / "src" / "w"), "-b", "w")
        fetches = []
        real = rs._git

        def fake(path, args, timeout=rs.GIT_TIMEOUT):
            if args[0] == "fetch":
                fetches.append(Path(path).name)
                return ""
            return real(path, args, timeout)

        with mock.patch.object(rs, "_git", fake):
            data = rs.snapshot([self.tmp / "src"], "m", do_fetch=True, now=1)
        self.assertEqual([repo["fetch"] for repo in data["repos"]], ["ok", "shared"])
        self.assertEqual(fetches, ["r"])

    def test_git_environment_never_prompts(self) -> None:
        environment = rs._git_env()
        self.assertEqual(environment["GIT_TERMINAL_PROMPT"], "0")
        self.assertIn("BatchMode=yes", environment["GIT_SSH_COMMAND"])
        self.assertEqual(environment["GIT_OPTIONAL_LOCKS"], "0")

    def test_not_a_repo_is_unknown(self) -> None:
        (self.tmp / "plain" / ".git").mkdir(parents=True)
        info = rs.inspect(self.tmp / "plain", do_fetch=False)
        self.assertIsNone(info["dirty_files"])
        self.assertIsNone(info["branches"])
        self.assertIsNone(info["last_commit"])


class FileTests(GitConfigIsolation):
    def test_write_atomic_round_trip_mode_and_no_temp(self) -> None:
        make_repo(self.tmp / "src" / "r")
        out = self.tmp / "state" / "repos.json"
        data = rs.snapshot([self.tmp / "src"], "mbp", do_fetch=False, now=1000)
        rs.write_atomic(out, data)
        rs.write_atomic(out, data)
        self.assertEqual(rs.load(out), data)
        self.assertEqual(stat.S_IMODE(out.stat().st_mode), 0o600)
        self.assertEqual(os.listdir(out.parent), ["repos.json"])

    def test_load_rejects_bad_input(self) -> None:
        path = self.tmp / "s.json"
        for text in ("{", "[]", json.dumps({"schema": "x", "repos": []}), json.dumps({"schema": rs.SCHEMA})):
            with self.subTest(text=text):
                path.write_text(text)
                self.assertIsNone(rs.load(path))
        path.write_text(json.dumps({"schema": rs.SCHEMA, "repos": [], "machine": "m", "generated_at": 1}))
        self.assertIsNotNone(rs.load(path))
        with mock.patch.object(rs, "MAX_SNAPSHOT_BYTES", 10):
            self.assertIsNone(rs.load(path))
        self.assertIsNone(rs.load(self.tmp / "missing.json"))


def repo_row(slug, branches, **extra):
    row = {
        "path": "/p/" + (slug or "local"),
        "github": slug,
        "branch": "main",
        "detached": False,
        "dirty_files": 0,
        "fetch": "ok",
        "branches": branches,
    }
    row.update(extra)
    return row


def branch(name, head, upstream="origin/x", ahead=0, gone=False):
    return {"name": name, "head": head, "upstream": upstream, "upstream_gone": gone, "ahead": ahead, "behind": 0}


class CompareTests(unittest.TestCase):
    def test_differences_missing_and_attention(self) -> None:
        mbp = {
            "machine": "mbp",
            "generated_at": 900,
            "repos": [
                repo_row("l/a", [branch("main", "1"), branch("feat", "2", ahead=3)], dirty_files=4),
                repo_row(None, [branch("main", "9", upstream=None)], fetch="skipped"),
            ],
        }
        mini = {
            "machine": "mini",
            "generated_at": 990,
            "truncated": False,
            "repos": [repo_row("l/a", [branch("main", "1b")], fetch="failed", detached=True)],
        }
        result = rs.compare([mbp, mini], now=1000)
        self.assertEqual(result["schema"], rs.COMPARE_SCHEMA)
        self.assertEqual(result["machines"]["mbp"], {"generated_at": 900, "age_seconds": 100, "truncated": True})
        self.assertFalse(result["machines"]["mini"]["truncated"])
        self.assertEqual(
            result["branch_differences"],
            [
                {"github": "l/a", "branch": "feat", "heads": {"mbp": "2"}, "missing_on": ["mini"]},
                {"github": "l/a", "branch": "main", "heads": {"mbp": "1", "mini": "1b"}, "missing_on": []},
            ],
        )
        attention = {(row["machine"], row["github"]): row["attention"] for row in result["needs_attention"]}
        self.assertEqual(attention[("mbp", "l/a")], ["uncommitted", "unpushed"])
        self.assertEqual(attention[("mbp", None)], ["branch_without_upstream", "not_on_github"])
        self.assertEqual(attention[("mini", "l/a")], ["detached", "fetch_failed"])

    def test_single_machine_reports_no_missing(self) -> None:
        only = {"machine": "mbp", "generated_at": 1, "repos": [repo_row("l/a", [branch("main", "1")])]}
        result = rs.compare([only], now=1)
        self.assertEqual(result["branch_differences"], [])
        self.assertEqual(result["needs_attention"], [])

    def test_upstream_gone_and_unknown_dirty(self) -> None:
        row = repo_row("l/a", [branch("old", "1", gone=True)], dirty_files=None)
        result = rs.compare([{"machine": "m", "generated_at": 1, "repos": [row]}], now=1)
        self.assertEqual(result["needs_attention"][0]["attention"], ["upstream_gone"])
        self.assertIsNone(result["repos"][0]["dirty_files"])


def peer_snapshot(machine: str, heads: str = "1") -> dict:
    return {
        "schema": rs.SCHEMA,
        "machine": machine,
        "generated_at": 50,
        "truncated": False,
        "repos": [repo_row("l/a", [branch("main", heads)])],
    }


class SyncTests(GitConfigIsolation):
    def test_sync_writes_snapshot_and_compare_with_peers(self) -> None:
        make_repo(self.tmp / "src" / "r")
        state = self.tmp / "state"
        state.mkdir()
        (state / "repos-peer-mini.json").write_text(json.dumps(peer_snapshot("mini")))
        (state / "repos-peer-mbp.json").write_text(json.dumps(peer_snapshot("mbp")))
        (state / "repos-peer-bad.json").write_text("{")
        merged = rs.sync(state, [self.tmp / "src"], "mbp", do_fetch=False)
        self.assertEqual(sorted(merged["machines"]), ["mbp", "mini"])
        self.assertEqual(rs.load(state / "repos.json")["machine"], "mbp")
        self.assertEqual(json.loads((state / "repos-compare.json").read_text()), merged)
        self.assertEqual(stat.S_IMODE((state / "repos-compare.json").stat().st_mode), 0o600)

    def test_accept_peer_validates_and_names_the_file_by_machine(self) -> None:
        state = self.tmp / "state"
        self.assertEqual(rs.accept_peer(state, json.dumps(peer_snapshot("mbp")).encode()), "mbp")
        self.assertEqual(rs.load(state / "repos-peer-mbp.json"), peer_snapshot("mbp"))
        refused = [
            b"\xff",
            b"{",
            b"[" * 100000,
            json.dumps(peer_snapshot("../etc")).encode(),
            json.dumps(peer_snapshot("a" * 41)).encode(),
            json.dumps({**peer_snapshot("x"), "schema": rs.COMPARE_SCHEMA}).encode(),
            json.dumps({**peer_snapshot("x"), "generated_at": "1"}).encode(),
            json.dumps({**peer_snapshot("x"), "repos": {}}).encode(),
        ]
        for raw in refused:
            with self.subTest(raw=raw[:30]):
                self.assertIsNone(rs.accept_peer(state, raw))
        with mock.patch.object(rs, "MAX_SNAPSHOT_BYTES", 10):
            self.assertIsNone(rs.accept_peer(state, json.dumps(peer_snapshot("y")).encode()))
        self.assertEqual(sorted(os.listdir(state)), ["repos-peer-mbp.json"])

    def test_main_sync_and_accept_peer(self) -> None:
        make_repo(self.tmp / "src" / "r")
        state = self.tmp / "state"
        stdin = mock.Mock()
        stdin.buffer.read.return_value = json.dumps(peer_snapshot("mini")).encode()
        with mock.patch.object(sys, "stdin", stdin):
            self.assertEqual(rs.main(["accept-peer", "--state", str(state)], "darwin"), 0)
        stdin.buffer.read.assert_called_once_with(rs.MAX_SNAPSHOT_BYTES + 1)
        code = rs.main(["sync", "--root", str(self.tmp / "src"), "--machine", "mbp", "--state", str(state)], "darwin")
        self.assertEqual(code, 0)
        self.assertEqual(sorted(json.loads((state / "repos-compare.json").read_text())["machines"]), ["mbp", "mini"])
        stdin.buffer.read.return_value = b"{"
        with mock.patch.object(sys, "stdin", stdin), mock.patch.object(sys, "stderr") as err:
            self.assertEqual(rs.main(["accept-peer", "--state", str(state)], "darwin"), 2)
        err.write.assert_called_once_with("SNAPSHOT_INVALID\n")
        with mock.patch.object(sys, "stderr") as err:
            self.assertEqual(rs.main(["sync", "--root", "x", "--machine", "a/b", "--state", str(state)], "darwin"), 2)
        err.write.assert_called_once_with("MACHINE_INVALID\n")


class MainTests(GitConfigIsolation):
    def test_refuses_off_macos_and_changes_nothing(self) -> None:
        out = self.tmp / "out.json"
        with mock.patch.object(sys, "stderr") as err:
            code = rs.main(["scan", "--root", str(self.tmp), "--machine", "m", "--out", str(out)], platform="linux")
        self.assertEqual(code, 2)
        self.assertIn("macOS only", err.write.call_args[0][0])
        self.assertFalse(out.exists())

    def test_scan_then_compare(self) -> None:
        make_repo(self.tmp / "src" / "r")
        out = self.tmp / "out.json"
        code = rs.main(["scan", "--root", str(self.tmp / "src"), "--machine", "mbp", "--out", str(out)], "darwin")
        self.assertEqual(code, 0)
        self.assertFalse(rs.load(out)["fetch"])
        with mock.patch.object(sys, "stdout") as stdout:
            self.assertEqual(rs.main(["compare", str(out)], "darwin"), 0)
        self.assertEqual(json.loads(stdout.write.call_args[0][0])["machines"]["mbp"]["age_seconds"] >= 0, True)
        (self.tmp / "bad.json").write_text("{}")
        with mock.patch.object(sys, "stderr") as err:
            self.assertEqual(rs.main(["compare", str(out), str(self.tmp / "bad.json")], "darwin"), 2)
        err.write.assert_called_once_with("SNAPSHOT_INVALID\n")

    def test_open_in_fork(self) -> None:
        repo = make_repo(self.tmp / "r")
        with mock.patch.object(rs.subprocess, "run") as run:
            self.assertEqual(rs.open_in_fork(self.tmp / "plain"), 2)
            run.assert_not_called()
            run.return_value.returncode = 0
            self.assertEqual(rs.main(["open", str(repo)], "darwin"), 0)
        run.assert_called_once_with(["open", "-a", "Fork", str(repo)], check=False, timeout=30)


if __name__ == "__main__":
    unittest.main()
