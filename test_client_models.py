"""Isolated fixtures for passive client model identity sampling."""

import datetime as dt
import json
import os
import sqlite3
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import client_models
from test_support.fixture_permissions import private_mkdir


class ClientModelsTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        root = Path(self.temp.name)
        self.roots = {
            "codex": root / "codex",
            "claude": root / "claude",
            "opencode": root / "opencode" / "opencode.db",
            "cursor": root / "Cursor/User/globalStorage/state.vscdb",
            "grok": root / "grok",
        }
        for name in ("codex", "claude", "opencode"):
            private_mkdir(root / name)
        self.now = dt.datetime.now(dt.timezone.utc).timestamp()

    def _write_jsonl(self, client, records):
        root = self.roots[client]
        if client == "codex":
            root = root / dt.date.today().strftime("%Y/%m/%d")
        else:
            root = root / "project"
        private_mkdir(root)
        path = root / "session.jsonl"
        path.write_text("\n".join(json.dumps(item) for item in records) + "\n")
        path.chmod(0o600)
        return path

    def test_records_are_observed_but_activity_remains_unknown(self):
        instant = dt.datetime.fromtimestamp(self.now - 10, dt.timezone.utc).isoformat()
        self._write_jsonl(
            "codex",
            [{"type": "turn_context", "timestamp": instant, "payload": {"model": "gpt-6-luna", "summary": "secret"}}],
        )
        self._write_jsonl(
            "claude",
            [{"type": "assistant", "timestamp": instant, "message": {"model": "claude-opus-5-5", "content": "secret"}}],
        )
        clients, sources = client_models.collect_clients(self.now, roots=self.roots)
        rows = {row["id"]: row for row in clients}
        self.assertEqual(rows["codex"]["model"], "gpt-6-luna")
        self.assertEqual(rows["claude"]["model"], "claude-opus-5-5")
        self.assertEqual(rows["codex"]["modelState"], "observed")
        self.assertEqual(rows["claude"]["activity"], "unknown")
        self.assertEqual(rows["opencode"]["modelState"], "unknown")
        self.assertEqual(len(sources), 5)
        self.assertEqual(
            {item["state"] for item in sources if item["id"] in ("codex-metadata", "claude-metadata")}, {"recorded"}
        )
        self.assertNotIn("secret", repr((clients, sources)))

    def test_codex_identity_behind_a_long_tool_tail_is_found_once(self):
        instant = dt.datetime.fromtimestamp(self.now - 10, dt.timezone.utc).isoformat()
        filler = {"type": "response_item", "timestamp": instant, "payload": {"text": "x" * 4000}}
        path = self._write_jsonl(
            "codex",
            [{"type": "turn_context", "timestamp": instant, "payload": {"model": "gpt-6-sol"}}] + [filler] * 200,
        )
        self.assertGreater(path.stat().st_size, client_models._MAX_TAIL)
        client_models._CODEX_DEEP.clear()
        clients, _ = client_models.collect_clients(self.now, roots=self.roots)
        self.assertEqual(next(r for r in clients if r["id"] == "codex")["model"], "gpt-6-sol")
        self.assertEqual(len(client_models._CODEX_DEEP), 1)
        with mock.patch.object(
            client_models, "_codex_turn_contexts", side_effect=AssertionError("deep scan must not repeat")
        ):
            clients, _ = client_models.collect_clients(self.now, roots=self.roots)
        self.assertEqual(next(r for r in clients if r["id"] == "codex")["model"], "gpt-6-sol")

    def test_future_record_is_not_fresh_identity(self):
        future = dt.datetime.fromtimestamp(self.now + 30, dt.timezone.utc).isoformat()
        self._write_jsonl(
            "codex", [{"type": "turn_context", "timestamp": future, "payload": {"model": "future-model"}}]
        )
        clients, sources = client_models.collect_clients(self.now, roots=self.roots)
        self.assertIsNone(next(row for row in clients if row["id"] == "codex")["model"])
        self.assertEqual(next(row for row in sources if row["id"] == "codex-metadata")["state"], "unavailable")

    def test_opencode_observed_wins_over_session_choice(self):
        path = self.roots["opencode"]
        db = sqlite3.connect(path)
        path.chmod(0o600)
        db.executescript("""
            CREATE TABLE session(id TEXT PRIMARY KEY, model TEXT, time_updated INTEGER);
            CREATE TABLE message(session_id TEXT, data TEXT, time_created INTEGER);
            CREATE INDEX message_session_time_created_id_idx ON message(session_id,time_created);
        """)
        ms = int((self.now - 6) * 1000)
        db.execute("INSERT INTO session VALUES(?,?,?)", ("private-session", json.dumps({"id": "configured-model"}), ms))
        db.execute(
            "INSERT INTO message VALUES(?,?,?)",
            (
                "private-session",
                json.dumps(
                    {
                        "role": "assistant",
                        "modelID": "actual-model",
                        "providerID": "opencode",
                        "time": {"created": ms},
                        "content": "secret",
                    }
                ),
                ms,
            ),
        )
        db.commit()
        db.close()
        clients, _ = client_models.collect_clients(self.now, roots=self.roots)
        row = next(row for row in clients if row["id"] == "opencode")
        self.assertEqual((row["model"], row["modelState"]), ("actual-model", "observed"))
        self.assertEqual(row["activity"], "unknown")
        self.assertNotIn("secret", repr(row))
        self.assertNotIn("private-session", repr(row))

    def test_configured_fallback_and_invalid_model_rejection(self):
        path = self.roots["opencode"]
        db = sqlite3.connect(path)
        path.chmod(0o600)
        db.executescript(
            "CREATE TABLE session(id TEXT, model TEXT, time_updated INTEGER);"
            "CREATE TABLE message(session_id TEXT, data TEXT, time_created INTEGER);"
        )
        db.execute("INSERT INTO session VALUES(?,?,?)", ("s", json.dumps({"id": "chosen-model"}), int(self.now * 1000)))
        db.commit()
        db.close()
        instant = dt.datetime.fromtimestamp(self.now - 1, dt.timezone.utc).isoformat()
        self._write_jsonl(
            "claude", [{"type": "assistant", "timestamp": instant, "message": {"model": "bad model<script>"}}]
        )
        clients, _ = client_models.collect_clients(self.now, roots=self.roots)
        rows = {row["id"]: row for row in clients}
        self.assertEqual(rows["opencode"]["modelState"], "configured")
        self.assertEqual(rows["claude"]["modelState"], "unknown")

    def test_future_observed_identity_does_not_hide_valid_configured_fallback(self):
        observations = [
            ("future-observed", self.now + 30, "opencode-assistant-record", "observed"),
            ("valid-choice", self.now - 5, "opencode-session-choice", "configured"),
        ]
        row, source = client_models._project("opencode", observations, self.now)
        self.assertEqual((row["model"], row["modelState"]), ("valid-choice", "configured"))
        self.assertEqual(source["state"], "recorded")

    def test_safe_rejects_windows_reparse_point_in_path(self):
        root = self.roots["claude"]
        project = root / "project"
        private_mkdir(project)
        record = project / "session.jsonl"
        record.write_text("{}\n")
        record.chmod(0o600)
        with mock.patch.object(client_models, "_is_windows_reparse_point", side_effect=lambda value: value == project):
            self.assertFalse(client_models._safe(record, root))

    def test_opencode_detects_path_swap_after_sqlite_open(self):
        path = self.roots["opencode"]
        original = sqlite3.connect(path)
        path.chmod(0o600)
        original.executescript(
            "CREATE TABLE session(id TEXT, model TEXT, time_updated INTEGER);"
            "CREATE TABLE message(session_id TEXT, data TEXT, time_created INTEGER);"
        )
        original.close()
        replacement = path.with_name("replacement.db")
        other = sqlite3.connect(replacement)
        replacement.chmod(0o600)
        other.executescript(
            "CREATE TABLE session(id TEXT, model TEXT, time_updated INTEGER);"
            "CREATE TABLE message(session_id TEXT, data TEXT, time_created INTEGER);"
        )
        other.close()
        real_connect = sqlite3.connect

        def swap_then_connect(*args, **kwargs):
            path.unlink()
            path.symlink_to(replacement)
            return real_connect(*args, **kwargs)

        with mock.patch.object(client_models.sqlite3, "connect", side_effect=swap_then_connect):
            with self.assertRaises(OSError):
                client_models._opencode_observations(path, __import__("time").monotonic() + 0.35)

    def test_opencode_read_only_observer_reads_live_wal(self):
        path = self.roots["opencode"]
        writer = sqlite3.connect(path)
        path.chmod(0o600)
        self.addCleanup(writer.close)
        writer.execute("PRAGMA journal_mode=WAL")
        writer.execute("PRAGMA wal_autocheckpoint=0")
        writer.executescript(
            "CREATE TABLE session(id TEXT, model TEXT, time_updated INTEGER);"
            "CREATE TABLE message(session_id TEXT, data TEXT, time_created INTEGER);"
        )
        ms = int((self.now - 2) * 1000)
        writer.execute("INSERT INTO session VALUES(?,?,?)", ("live", json.dumps({"id": "wal-model"}), ms))
        writer.commit()
        clients, _ = client_models.collect_clients(self.now, roots=self.roots)
        row = next(item for item in clients if item["id"] == "opencode")
        self.assertEqual((row["model"], row["modelState"]), ("wal-model", "configured"))

    def test_resumed_older_opencode_session_is_seen_by_recent_message(self):
        path = self.roots["opencode"]
        db = sqlite3.connect(path)
        path.chmod(0o600)
        db.executescript(
            "CREATE TABLE session(id TEXT PRIMARY KEY, model TEXT, time_updated INTEGER);"
            "CREATE TABLE message(session_id TEXT, data TEXT, time_created INTEGER);"
        )
        old = int((self.now - 3600) * 1000)
        db.execute("INSERT INTO session VALUES(?,?,?)", ("resumed-old-session", None, old))
        for index in range(40):
            db.execute("INSERT INTO session VALUES(?,?,?)", (f"newer-{index}", None, old + index))
        recent = int((self.now - 5) * 1000)
        db.execute(
            "INSERT INTO message VALUES(?,?,?)",
            (
                "resumed-old-session",
                json.dumps({"role": "assistant", "modelID": "resumed-model", "time": "malformed", "content": "secret"}),
                recent,
            ),
        )
        db.commit()
        db.close()
        clients, _ = client_models.collect_clients(self.now, roots=self.roots)
        row = next(item for item in clients if item["id"] == "opencode")
        self.assertEqual((row["model"], row["modelState"]), ("resumed-model", "observed"))
        self.assertNotIn("secret", repr(row))

    def test_missing_current_codex_day_does_not_hide_prior_day(self):
        yesterday = dt.date.today() - dt.timedelta(days=1)
        folder = self.roots["codex"] / yesterday.strftime("%Y/%m/%d")
        private_mkdir(folder)
        instant = dt.datetime.fromtimestamp(self.now - 10, dt.timezone.utc).isoformat()
        record = folder / "session.jsonl"
        record.write_text(
            json.dumps({"type": "turn_context", "timestamp": instant, "payload": {"model": "gpt-6-luna"}}) + "\n"
        )
        record.chmod(0o600)
        clients, _ = client_models.collect_clients(self.now, roots=self.roots)
        row = next(item for item in clients if item["id"] == "codex")
        self.assertEqual(row["model"], "gpt-6-luna")

    def test_symlinked_session_is_ignored(self):
        instant = dt.datetime.fromtimestamp(self.now - 1, dt.timezone.utc).isoformat()
        real = Path(self.temp.name) / "external.jsonl"
        real.write_text(
            json.dumps({"type": "assistant", "timestamp": instant, "message": {"model": "claude-secret"}}) + "\n"
        )
        link_root = self.roots["claude"] / "other"
        private_mkdir(link_root)
        (link_root / "session.jsonl").symlink_to(real)
        clients, _ = client_models.collect_clients(self.now, roots=self.roots)
        self.assertIsNone(next(row for row in clients if row["id"] == "claude")["model"])

    def test_cursor_and_grok_are_explicitly_unknown_without_supported_identity_records(self):
        cursor = self.roots["cursor"]
        private_mkdir(cursor.parent)
        # A local editor database can exist without exposing a supported,
        # identity-only model record. Presence alone must not imply a model.
        cursor.write_bytes(b"SQLite format 3\x00")
        cursor.chmod(0o600)
        clients, sources = client_models.collect_clients(self.now, roots=self.roots)
        rows = {row["id"]: row for row in clients}
        source_rows = {row["id"]: row for row in sources}
        for client in ("cursor", "grok"):
            self.assertIsNone(rows[client]["model"])
            self.assertEqual(rows[client]["modelState"], "unknown")
            self.assertEqual(rows[client]["activity"], "unknown")
            self.assertEqual(rows[client]["models"], [])
            self.assertEqual(source_rows[f"{client}-metadata"]["state"], "unavailable")
        self.assertIn("database found; no supported model identity field", rows["cursor"]["detail"])
        self.assertIn("No supported bounded local Grok model metadata source", rows["grok"]["detail"])

    def _row(self, clients, client):
        return next(row for row in clients if row["id"] == client)

    def _claude_line(self, model, when):
        instant = dt.datetime.fromtimestamp(when, dt.timezone.utc).isoformat()
        return json.dumps({"type": "assistant", "timestamp": instant, "message": {"model": model}}) + "\n"

    def _codex_line(self, model, when):
        instant = dt.datetime.fromtimestamp(when, dt.timezone.utc).isoformat()
        return json.dumps({"type": "turn_context", "timestamp": instant, "payload": {"model": model}}) + "\n"

    def _stamp(self, path, text, mtime):
        path.write_text(text)
        path.chmod(0o600)
        os.utime(path, (mtime, mtime))

    def _ordered_names(self):
        """Yield directory entries by name so the test, not the filesystem, picks the index."""
        real = client_models.os.scandir

        class Ordered:
            def __init__(self, path):
                self._inner = real(path)

            def __enter__(self):
                return self

            def __exit__(self, exc_type, exc, tb):
                self._inner.close()
                return False

            def __iter__(self):
                return iter(sorted(self._inner, key=lambda entry: entry.name))

        return mock.patch.object(client_models.os, "scandir", Ordered)

    def _plant_named_sessions(self, directory, count, line):
        """`count` jsonl files. The last name is newest; index 0 is the newest of the rest."""
        private_mkdir(directory)
        newest, older, rest = self.now - 5, self.now - 40, self.now - 80
        for index in range(count):
            path = directory / f"s{index:04d}.jsonl"
            if index == count - 1:
                self._stamp(path, line("newest-model", self.now - 5), newest)
            elif index == 0:
                self._stamp(path, line("older-model", self.now - 40), older)
            else:
                self._stamp(path, "\n", rest)

    def test_claude_file_past_readdir_order_is_the_recorded_model(self):
        project = self.roots["claude"] / "project"
        # 257 names: a 256-name cap keeps index 0 and drops the newest final name.
        self._plant_named_sessions(project, 257, self._claude_line)
        with self._ordered_names():
            clients, _ = client_models.collect_clients(self.now, roots=self.roots)
        self.assertEqual(self._row(clients, "claude")["model"], "newest-model")

    def test_claude_project_past_readdir_order_is_the_recorded_model(self):
        root = self.roots["claude"]
        # 129 project directories: a 128-directory cap never opens the last one.
        for index in range(129):
            project = root / f"p{index:04d}"
            private_mkdir(project)
            if index in (0, 128):
                model = "older-model" if index == 0 else "newest-model"
                when = self.now - 40 if index == 0 else self.now - 5
                mtime = self.now - 40 if index == 0 else self.now - 5
                self._stamp(project / "session.jsonl", self._claude_line(model, when), mtime)
        with self._ordered_names():
            clients, _ = client_models.collect_clients(self.now, roots=self.roots)
        self.assertEqual(self._row(clients, "claude")["model"], "newest-model")

    def test_codex_file_past_readdir_order_is_the_recorded_model(self):
        day = self.roots["codex"] / dt.date.today().strftime("%Y/%m/%d")
        self._plant_named_sessions(day, 257, self._codex_line)
        with self._ordered_names():
            clients, _ = client_models.collect_clients(self.now, roots=self.roots)
        self.assertEqual(self._row(clients, "codex")["model"], "newest-model")

    def test_scan_cap_is_unknown_instead_of_an_older_file(self):
        # A few thousand names, then stop. Past that, either model would be a guess.
        self.assertGreaterEqual(client_models._MAX_SCAN_ENTRIES, 2048)
        self.assertLessEqual(client_models._MAX_SCAN_ENTRIES, 8192)
        project = self.roots["claude"] / "project"
        with mock.patch.object(client_models, "_MAX_SCAN_ENTRIES", 3):
            self._plant_named_sessions(project, 4, self._claude_line)
            with self._ordered_names():
                clients, sources = client_models.collect_clients(self.now, roots=self.roots)
        row = self._row(clients, "claude")
        self.assertIsNone(row["model"])
        self.assertEqual(row["modelState"], "unknown")
        self.assertEqual(self._row(sources, "claude-metadata")["state"], "unavailable")

    def test_project_directory_cap_is_unknown_instead_of_an_older_project(self):
        root = self.roots["claude"]
        with mock.patch.object(client_models, "_MAX_SCAN_ENTRIES", 2):
            for index in range(3):
                project = root / f"p{index:04d}"
                private_mkdir(project)
                model = "newest-model" if index == 2 else "older-model"
                when = self.now - 5 if index == 2 else self.now - 40
                self._stamp(project / "session.jsonl", self._claude_line(model, when), when)
            with self._ordered_names():
                clients, _ = client_models.collect_clients(self.now, roots=self.roots)
        self.assertIsNone(self._row(clients, "claude")["model"])

    def test_directory_read_error_is_unknown_instead_of_an_older_file(self):
        root = self.roots["claude"]
        kept = root / "kept"
        private_mkdir(kept)
        self._stamp(kept / "session.jsonl", self._claude_line("older-model", self.now - 20), self.now - 20)
        private_mkdir(root / "blocked")
        real = client_models.os.scandir

        def scandir(path):
            if Path(path).name == "blocked":
                raise OSError(13, "unreadable")
            return real(path)

        with mock.patch.object(client_models.os, "scandir", scandir):
            clients, sources = client_models.collect_clients(self.now, roots=self.roots)
        row = self._row(clients, "claude")
        self.assertIsNone(row["model"])
        self.assertEqual(row["modelState"], "unknown")
        self.assertEqual(self._row(sources, "claude-metadata")["state"], "unavailable")

    def test_failed_lstat_is_unknown_instead_of_an_older_file(self):
        project = self.roots["claude"] / "project"
        private_mkdir(project)
        self._stamp(project / "older.jsonl", self._claude_line("older-model", self.now - 30), self.now - 30)
        self._stamp(project / "newer.jsonl", self._claude_line("newest-model", self.now - 5), self.now - 5)
        real = client_models.Path.lstat

        def lstat(path, *args, **kwargs):
            if path.name == "newer.jsonl":
                raise OSError(5, "lstat failed")
            return real(path, *args, **kwargs)

        with mock.patch.object(client_models.Path, "lstat", lstat):
            clients, sources = client_models.collect_clients(self.now, roots=self.roots)
        row = self._row(clients, "claude")
        self.assertIsNone(row["model"])
        self.assertEqual(row["modelState"], "unknown")
        self.assertEqual(self._row(sources, "claude-metadata")["state"], "unavailable")

    def test_time_bound_is_unknown_instead_of_an_older_file(self):
        project = self.roots["claude"] / "project"
        private_mkdir(project)
        self._stamp(project / "a.jsonl", self._claude_line("model-a", self.now - 30), self.now - 30)
        self._stamp(project / "b.jsonl", self._claude_line("model-b", self.now - 5), self.now - 5)
        clock = {"now": 50_000.0}
        real = client_models.os.scandir

        class Expiring:
            """The second name is past the deadline only while that listing is open.

            Restoring the clock on close lets a partial listing still be read.
            An incomplete scan has to ignore that listing instead.
            """

            def __init__(self, path):
                self._inner = real(path)
                self._saved = clock["now"]

            def __enter__(self):
                self._saved = clock["now"]
                return self

            def __exit__(self, exc_type, exc, tb):
                clock["now"] = self._saved
                self._inner.close()
                return False

            def __iter__(self):
                entries = sorted(self._inner, key=lambda entry: entry.name)
                for index, entry in enumerate(entries):
                    if index >= 1:
                        clock["now"] = self._saved + 10
                    yield entry

        with mock.patch.object(client_models.time, "monotonic", lambda: clock["now"]):
            with mock.patch.object(client_models.os, "scandir", Expiring):
                clients, sources = client_models.collect_clients(self.now, roots=self.roots)
        row = self._row(clients, "claude")
        self.assertIsNone(row["model"])
        self.assertEqual(self._row(sources, "claude-metadata")["state"], "unavailable")

    def _opencode_choice(self, model):
        path = self.roots["opencode"]
        db = sqlite3.connect(path)
        path.chmod(0o600)
        db.executescript(
            "CREATE TABLE session(id TEXT, model TEXT, time_updated INTEGER);"
            "CREATE TABLE message(session_id TEXT, data TEXT, time_created INTEGER);"
        )
        db.execute("INSERT INTO session VALUES(?,?,?)", ("s", json.dumps({"id": model}), int(self.now * 1000)))
        db.commit()
        db.close()

    def test_claude_overrun_leaves_codex_and_opencode_unchanged(self):
        self._write_jsonl(
            "codex",
            [
                {
                    "type": "turn_context",
                    "timestamp": dt.datetime.fromtimestamp(self.now - 10, dt.timezone.utc).isoformat(),
                    "payload": {"model": "gpt-6-luna"},
                }
            ],
        )
        self._opencode_choice("chosen-model")
        project = self.roots["claude"] / "project"
        private_mkdir(project)
        self._stamp(project / "session.jsonl", self._claude_line("claude-opus-5-5", self.now - 10), self.now - 10)
        clock = {"now": 50_000.0, "burn": False}
        real = client_models.os.scandir

        def scandir(path):
            # One Claude listing runs the clock past the whole sample budget.
            if clock["burn"] and Path(path) == self.roots["claude"]:
                clock["now"] += 10
            return real(path)

        with mock.patch.object(client_models.time, "monotonic", lambda: clock["now"]):
            with mock.patch.object(client_models.os, "scandir", scandir):
                before, _ = client_models.collect_clients(self.now, roots=self.roots)
                started = clock["now"]
                clock["burn"] = True
                after, _ = client_models.collect_clients(self.now, roots=self.roots)
        self.assertGreater(clock["now"], started + 0.35)
        self.assertEqual(self._row(before, "codex")["model"], "gpt-6-luna")
        self.assertEqual(self._row(before, "opencode")["model"], "chosen-model")
        self.assertEqual(self._row(after, "codex")["model"], "gpt-6-luna")
        self.assertEqual(self._row(after, "opencode")["model"], "chosen-model")

    def test_claude_is_read_last_with_the_remaining_budget_and_listed_first(self):
        clock = {"now": 50_000.0}
        deadlines = {}

        def observe(_root, client, deadline):
            deadlines[client] = deadline - clock["now"]
            clock["now"] += 0.02
            return []

        with (
            mock.patch.object(client_models.time, "monotonic", lambda: clock["now"]),
            mock.patch.object(client_models, "_file_observations", observe),
        ):
            clients, sources = client_models.collect_clients(self.now, roots=self.roots)
        self.assertEqual(list(deadlines), ["codex", "claude"])
        self.assertAlmostEqual(deadlines["codex"], 0.07, places=3)
        self.assertAlmostEqual(deadlines["claude"], 0.33, places=3)
        self.assertEqual([row["id"] for row in clients], list(client_models._CLIENTS))
        self.assertEqual(len(sources), len(clients))

    def _codex_hidden_context(self, model):
        instant = dt.datetime.fromtimestamp(self.now - 10, dt.timezone.utc).isoformat()
        filler = {"type": "response_item", "timestamp": instant, "payload": {"text": "x" * 4000}}
        path = self._write_jsonl(
            "codex", [{"type": "turn_context", "timestamp": instant, "payload": {"model": model}}] + [filler] * 160
        )
        self.assertGreater(path.stat().st_size, client_models._MAX_TAIL)
        self.assertLess(path.stat().st_size, client_models._MAX_CODEX_DEEP_TAIL)
        return path

    def _append_records(self, path, records):
        with path.open("a", encoding="utf-8") as handle:
            handle.write("".join(json.dumps(item) + "\n" for item in records))
        path.chmod(0o600)

    def test_appended_codex_context_replaces_the_cached_model(self):
        client_models._CODEX_DEEP.clear()
        self.addCleanup(client_models._CODEX_DEEP.clear)
        path = self._codex_hidden_context("model-a")
        clients, _ = client_models.collect_clients(self.now, roots=self.roots)
        self.assertEqual(self._row(clients, "codex")["model"], "model-a")
        before = path.stat().st_size
        instant = dt.datetime.fromtimestamp(self.now - 4, dt.timezone.utc).isoformat()
        filler = {"type": "response_item", "timestamp": instant, "payload": {"text": "y" * 4000}}
        self._append_records(
            path, [{"type": "turn_context", "timestamp": instant, "payload": {"model": "model-b"}}] + [filler] * 160
        )
        added = path.stat().st_size - before
        self.assertLess(added, client_models._MAX_CODEX_DEEP_TAIL)
        self.assertGreater(added, client_models._MAX_TAIL)
        seeks = []
        real_seek = client_models.os.lseek

        def lseek(fd, pos, how):
            seeks.append(pos)
            return real_seek(fd, pos, how)

        with mock.patch.object(client_models.os, "lseek", lseek):
            clients, _ = client_models.collect_clients(self.now, roots=self.roots)
        size = path.stat().st_size
        self.assertEqual(self._row(clients, "codex")["model"], "model-b")
        # Added bytes plus one maximum parsed line, not another 8MB walk.
        self.assertIn(size - (added + client_models._MAX_LINE), seeks)
        self.assertNotIn(0, seeks)
        seeks.clear()
        with mock.patch.object(client_models.os, "lseek", lseek):
            with mock.patch.object(
                client_models, "_codex_turn_contexts", side_effect=AssertionError("deep scan must not repeat")
            ):
                clients, _ = client_models.collect_clients(self.now, roots=self.roots)
        self.assertEqual(self._row(clients, "codex")["model"], "model-b")
        self.assertEqual(seeks, [path.stat().st_size - client_models._MAX_TAIL])

    def test_shrunk_or_oversized_codex_file_is_scanned_from_scratch(self):
        client_models._CODEX_DEEP.clear()
        self.addCleanup(client_models._CODEX_DEEP.clear)
        path = self._codex_hidden_context("model-a")
        clients, _ = client_models.collect_clients(self.now, roots=self.roots)
        self.assertEqual(self._row(clients, "codex")["model"], "model-a")
        instant = dt.datetime.fromtimestamp(self.now - 6, dt.timezone.utc).isoformat()
        filler = {"type": "response_item", "timestamp": instant, "payload": {"text": "z" * 4000}}
        replacement = [{"type": "turn_context", "timestamp": instant, "payload": {"model": "model-c"}}] + [filler] * 140
        before = path.stat().st_size
        path.write_text("".join(json.dumps(item) + "\n" for item in replacement))
        path.chmod(0o600)
        self.assertLess(path.stat().st_size, before)
        seeks = []
        real_seek = client_models.os.lseek

        def lseek(fd, pos, how):
            seeks.append(pos)
            return real_seek(fd, pos, how)

        with mock.patch.object(client_models.os, "lseek", lseek):
            clients, _ = client_models.collect_clients(self.now, roots=self.roots)
        size = path.stat().st_size
        self.assertEqual(self._row(clients, "codex")["model"], "model-c")
        self.assertIn(max(0, size - client_models._MAX_CODEX_DEEP_TAIL), seeks)

    def test_oversized_codex_append_is_scanned_from_scratch(self):
        client_models._CODEX_DEEP.clear()
        self.addCleanup(client_models._CODEX_DEEP.clear)
        path = self._codex_hidden_context("model-a")
        clients, _ = client_models.collect_clients(self.now, roots=self.roots)
        self.assertEqual(self._row(clients, "codex")["model"], "model-a")
        instant = dt.datetime.fromtimestamp(self.now - 6, dt.timezone.utc).isoformat()
        before = path.stat().st_size
        line = b'{"type":"response_item","payload":{"text":"' + (b"x" * 200_000) + b'"}}\n'
        self.assertLess(len(line), client_models._MAX_LINE)
        with path.open("ab") as handle:
            remaining = client_models._MAX_CODEX_DEEP_TAIL + len(line)
            while remaining > 0:
                handle.write(line)
                remaining -= len(line)
            context = {"type": "turn_context", "timestamp": instant, "payload": {"model": "model-b"}}
            handle.write(json.dumps(context).encode() + b"\n")
            handle.write(line * 4)
        added = path.stat().st_size - before
        self.assertGreater(added, client_models._MAX_CODEX_DEEP_TAIL)
        seeks = []
        real_seek = client_models.os.lseek

        def lseek(fd, pos, how):
            seeks.append(pos)
            return real_seek(fd, pos, how)

        with mock.patch.object(client_models.os, "lseek", lseek):
            clients, _ = client_models.collect_clients(self.now, roots=self.roots)
        size = path.stat().st_size
        self.assertEqual(self._row(clients, "codex")["model"], "model-b")
        self.assertIn(size - client_models._MAX_CODEX_DEEP_TAIL, seeks)
        self.assertNotIn(size - (added + client_models._MAX_LINE), seeks)

    def test_cursor_symlink_is_not_reported_as_a_present_local_database(self):
        cursor = self.roots["cursor"]
        private_mkdir(cursor.parent)
        target = Path(self.temp.name) / "external-cursor-db"
        target.write_bytes(b"SQLite format 3\x00")
        cursor.symlink_to(target)
        clients, _ = client_models.collect_clients(self.now, roots=self.roots)
        row = next(item for item in clients if item["id"] == "cursor")
        self.assertEqual(row["modelState"], "unknown")
        self.assertIn("No supported bounded Cursor model metadata", row["detail"])


if __name__ == "__main__":
    unittest.main()
