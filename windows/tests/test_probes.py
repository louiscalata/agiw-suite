"""Probe behaviour with fakes; runs on any OS."""

import importlib
import inspect
import json
import os
import pydoc
import sys
import tempfile
import time
import unittest
from io import BytesIO
from pathlib import Path
from urllib.error import HTTPError

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from agiw_win import probes, probes_lanes

FAST = {"id": "fast", "port": 1235, "alias": "openai/gpt-oss-20b", "device": "CUDA0", "parallel": 2, "context": 32768}


def fake_fetch(routes):
    def fetch(url, _timeout, _limit):
        for suffix, value in routes.items():
            if url.endswith(suffix):
                if isinstance(value, Exception):
                    raise value
                return value
        raise ConnectionRefusedError(url)

    return fetch


def slots(*states):
    return [
        {"id": i, "is_processing": busy, "n_ctx": 16384, "next_token": [{"n_decoded": decoded}]}
        for i, (busy, decoded) in enumerate(states)
    ]


class LaneProbe(unittest.TestCase):
    def test_idle_lane(self):
        lane = probes.probe_lane(
            FAST,
            fake_fetch(
                {
                    "/health": {"status": "ok"},
                    "/v1/models": {"data": [{"id": "openai/gpt-oss-20b"}]},
                    "/slots": slots((False, 0), (False, 0)),
                }
            ),
        )
        self.assertEqual((lane["status"], lane["phase"], lane["slotsBusy"], lane["slotsTotal"]), ("idle", "idle", 0, 2))

    def test_generating_vs_prompt_phase(self):
        gen = probes.probe_lane(
            FAST,
            fake_fetch(
                {
                    "/health": {"status": "ok"},
                    "/v1/models": {"data": [{"id": "openai/gpt-oss-20b"}]},
                    "/slots": slots((True, 12), (False, 0)),
                }
            ),
        )
        self.assertEqual((gen["status"], gen["phase"], gen["slotsBusy"]), ("busy", "generating", 1))
        prompt = probes.probe_lane(
            FAST,
            fake_fetch(
                {
                    "/health": {"status": "ok"},
                    "/v1/models": {"data": [{"id": "openai/gpt-oss-20b"}]},
                    "/slots": slots((True, 0), (False, 0)),
                }
            ),
        )
        self.assertEqual(prompt["phase"], "busy")
        # A busy slot without a decode count is not proof of prompt reading.
        unknown = probes.probe_lane(
            FAST,
            fake_fetch(
                {
                    "/health": {"status": "ok"},
                    "/v1/models": {"data": [{"id": "openai/gpt-oss-20b"}]},
                    "/slots": slots((True, None), (True, 0)),
                }
            ),
        )
        self.assertEqual((unknown["status"], unknown["phase"]), ("busy", "unknown"))

    def test_identity_mismatch_never_claims_activity(self):
        lane = probes.probe_lane(
            FAST,
            fake_fetch(
                {
                    "/health": {"status": "ok"},
                    "/v1/models": {"data": [{"id": "qwen3.8-27b"}]},
                    "/slots": slots((True, 5)),
                }
            ),
        )
        self.assertEqual(lane["status"], "identity_mismatch")
        self.assertIsNone(lane["slotsBusy"])
        row = probes.lane_model_row(lane, FAST, time.time())
        self.assertIsNone(row["loaded"])
        self.assertNotIn(row["state"], ("busy", "generating", "idle"))

    def test_unreachable_and_loading(self):
        down = probes.probe_lane(FAST, fake_fetch({}))
        self.assertEqual(down["status"], "unreachable")
        # No answer is unknown residency, never "unloaded".
        row = probes.lane_model_row(down, FAST, 0)
        self.assertEqual((row["state"], row["loaded"]), ("unknown", None))
        with HTTPError("u", 503, "Loading", {}, BytesIO()) as error:
            loading = probes.probe_lane(FAST, fake_fetch({"/health": error}))
        self.assertEqual(loading["status"], "loading")

    def test_malformed_slots_are_unknown_not_idle(self):
        for payload in ([], [{"id": 0}], "text", [{"is_processing": "yes"}]):
            lane = probes.probe_lane(
                FAST,
                fake_fetch(
                    {
                        "/health": {"status": "ok"},
                        "/v1/models": {"data": [{"id": "openai/gpt-oss-20b"}]},
                        "/slots": payload,
                    }
                ),
            )
            self.assertEqual(lane["status"], "slots_unknown", payload)
            row = probes.lane_model_row(lane, FAST, 0)
            self.assertEqual((row["state"], row["source"], row["loaded"]), ("loaded", "llama-models", True))

    def test_row_shape(self):
        lane = probes.probe_lane(
            FAST,
            fake_fetch(
                {
                    "/health": {"status": "ok"},
                    "/v1/models": {"data": [{"id": "openai/gpt-oss-20b"}]},
                    "/slots": slots((True, 3), (True, 0)),
                }
            ),
        )
        row = probes.lane_model_row(lane, FAST, 0)
        self.assertEqual(row["host"], "windows")
        self.assertEqual(row["source"], "llama-slots")
        self.assertEqual(row["state"], "generating")
        self.assertEqual(row["parallel"], 2)
        self.assertEqual(row["context"], 32768)

    def test_partial_slot_context_is_not_the_lane_total(self):
        spec = dict(id="fast", port=5000, alias="model")
        replies = iter(
            [
                {"status": "ok"},
                {"data": [{"id": "model"}]},
                [dict(id=0, is_processing=False, n_ctx=4096), dict(id=1, is_processing=False)],
            ]
        )
        lane = probes.probe_lane(spec, lambda *_: next(replies))
        self.assertEqual([slot["nCtx"] for slot in lane["slots"]], [4096, None])
        self.assertIsNone(probes.lane_model_row(lane, spec, 1000)["context"])
        complete = probes.probe_lane(
            FAST,
            fake_fetch(
                {
                    "/health": {"status": "ok"},
                    "/v1/models": {"data": [{"id": "openai/gpt-oss-20b"}]},
                    "/slots": slots((False, 0), (False, 0)),
                }
            ),
        )
        self.assertEqual(probes.lane_model_row(complete, FAST, 0)["context"], 32768)

    def test_slot_speculative_counts_are_optional_evidence(self):
        raw = slots((True, 12), (False, 0))
        raw[0]["speculative"] = {"draft_n": 8, "draft_n_accepted": 4}
        lane = probes.probe_lane(
            FAST,
            fake_fetch(
                {
                    "/health": {"status": "ok"},
                    "/v1/models": {"data": [{"id": "openai/gpt-oss-20b"}]},
                    "/slots": raw,
                }
            ),
        )
        self.assertEqual((lane["status"], lane["phase"]), ("busy", "generating"))
        self.assertEqual(
            (lane["slots"][0]["draftN"], lane["slots"][0]["draftNAccepted"], lane["slots"][0]["draftAcceptanceRate"]),
            (8, 4, 0.5),
        )
        idle = probes.probe_lane(
            FAST,
            fake_fetch(
                {
                    "/health": {"status": "ok"},
                    "/v1/models": {"data": [{"id": "openai/gpt-oss-20b"}]},
                    "/slots": slots((False, 0)),
                }
            ),
        )
        self.assertEqual(idle["status"], "idle")
        self.assertEqual(
            (idle["slots"][0]["draftN"], idle["slots"][0]["draftNAccepted"], idle["slots"][0]["draftAcceptanceRate"]),
            (None, None, None),
        )
        raw_bad = slots((False, 0))
        raw_bad[0]["speculative"] = "not-a-dict"
        malformed = probes.probe_lane(
            FAST,
            fake_fetch(
                {
                    "/health": {"status": "ok"},
                    "/v1/models": {"data": [{"id": "openai/gpt-oss-20b"}]},
                    "/slots": raw_bad,
                }
            ),
        )
        self.assertEqual(malformed["status"], "idle")
        self.assertIsNone(malformed["slots"][0]["draftN"])


class SlowSlots(unittest.TestCase):
    def test_slots_get_a_longer_timeout_than_health(self):
        seen = {}

        def fetch(url, timeout, _limit):
            seen[url.rsplit("/", 1)[-1]] = timeout
            return {"/health": {"status": "ok"}, "/v1/models": {"data": [{"id": "openai/gpt-oss-20b"}]}}.get(
                url[url.index("/", 8) :], slots((True, 2))
            )

        self.assertEqual(probes.probe_lane(FAST, fetch)["status"], "busy")
        self.assertGreaterEqual(seen["slots"], 3.0)
        self.assertLess(seen["health"], 1.0)


class ProbeEdgeCases(unittest.TestCase):
    """Probe, publisher and peer-folder edge cases."""

    def test_http_query_and_validated_host_header(self):
        import socket
        import threading

        server = socket.socket()
        server.bind(("127.0.0.1", 0))
        server.listen(1)
        port = server.getsockname()[1]
        request = []

        def answer():
            conn, _ = server.accept()
            try:
                request.append(conn.recv(4096).decode("ascii"))
                conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
            finally:
                conn.close()

        thread = threading.Thread(target=answer, daemon=True)
        thread.start()
        try:
            self.assertEqual(probes.http_get_json(f"http://127.0.0.1:{port}/status?key=value"), {})
            with self.assertRaises(ValueError):
                probes.http_get_json(f"http://user@127.0.0.1:{port}/status")
        finally:
            server.close()
            thread.join(2)
        self.assertIn("GET /status?key=value HTTP/1.1", request[0])
        self.assertIn(f"Host: 127.0.0.1:{port}", request[0])

    def test_deadline_cuts_a_trickling_server(self):
        import socket as s_
        import threading as t_

        server = s_.socket()
        server.bind(("127.0.0.1", 0))
        server.listen(1)
        port = server.getsockname()[1]
        stop = t_.Event()

        def trickle():
            conn, _ = server.accept()
            conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 100000\r\n\r\n")
            while not stop.is_set():
                try:
                    conn.sendall(b"x")
                except OSError:
                    break
                time.sleep(0.15)
            conn.close()

        t_.Thread(target=trickle, daemon=True).start()
        started = time.monotonic()
        try:
            with self.assertRaises(TimeoutError):
                probes.http_get_json(f"http://127.0.0.1:{port}/slots", timeout=0.4)
        finally:
            stop.set()
            server.close()
        self.assertLess(time.monotonic() - started, 2.0)

    def test_nan_and_deep_nesting_are_malformed(self):
        with self.assertRaises(ValueError):
            probes.loads_strict('{"observedUnix": NaN}')
        with self.assertRaises(ValueError):
            probes.loads_strict("[" * 100000 + "]" * 100000)
        self.assertIsNone(
            probes._validate_peer(
                {"schemaVersion": 1, "kind": "agiw-peer", "host": "m", "observedUnix": float("nan")}, 1000.0
            )
        )

    def test_duplicate_or_missing_slot_ids_are_not_evidence(self):
        for payload in (
            [{"id": 0, "is_processing": False}, {"id": 0, "is_processing": False}],
            [{"is_processing": False}, {"id": 1, "is_processing": False}],
            [{"id": 0.5, "is_processing": False}],
        ):
            lane = probes.probe_lane(
                FAST,
                fake_fetch(
                    {
                        "/health": {"status": "ok"},
                        "/v1/models": {"data": [{"id": "openai/gpt-oss-20b"}]},
                        "/slots": payload,
                    }
                ),
            )
            self.assertEqual(lane["status"], "slots_unknown", payload)


class Hardening(unittest.TestCase):
    """Codex security review (2026-10-10, PC-run): share inputs are untrusted."""

    def peer(self, host, observed=995.0):
        return {
            "schemaVersion": 1,
            "kind": "agiw-peer",
            "host": host,
            "platform": "macos",
            "observedUnix": observed,
            "models": [{"id": "m", "loadedState": "loaded"}],
        }

    def test_file_name_must_match_host_and_hosts_count_once(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = probes.peer_dir(Path(tmp))
            directory.mkdir(parents=True)
            (directory / "evil.json").write_text(json.dumps(self.peer("example-mac")))  # name != host
            (directory / "example-mac.json").write_text(json.dumps(self.peer("example-mac")))
            (directory / "not a host!.json").write_text(json.dumps(self.peer("x")))
            peers, source = probes.read_peers(Path(tmp), "pc", 1000.0)
        self.assertEqual([p["host"] for p in peers], ["example-mac"])
        self.assertFalse(peers[0]["verified"])
        self.assertIn("not verified", source["detail"])

    def test_flooded_peer_folder_is_bounded(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = probes.peer_dir(Path(tmp))
            directory.mkdir(parents=True)
            for i in range(probes.PEER_SCAN_LIMIT + 50):
                (directory / f"junk{i}.txt").write_text("x")
            _, source = probes.read_peers(Path(tmp), "pc", 1000.0)
        self.assertIn("scan limited", source["detail"])

    def test_publishing_refuses_a_linked_directory(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            real = root / "elsewhere"
            real.mkdir()
            (root / "llm-lab").mkdir()
            os.symlink(real, root / "llm-lab" / "status", target_is_directory=True)
            with self.assertRaises(ValueError):
                probes.write_json_atomic(root / "llm-lab" / "status" / "x.json", {"a": 1}, stop_at=root)
            self.assertEqual(list(real.iterdir()), [])
            probes.write_json_atomic(root / "llm-lab" / "ok" / "x.json", {"a": 1}, stop_at=root)
            self.assertEqual(json.loads((root / "llm-lab" / "ok" / "x.json").read_text()), {"a": 1})
            self.assertEqual([p.name for p in (root / "llm-lab" / "ok").iterdir()], ["x.json"])  # no temp left

    def test_a_symlink_above_the_publish_root_is_not_a_planted_redirect(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            real = base / "real"
            (real / "share").mkdir(parents=True)
            via = base / "via"
            os.symlink(real, via, target_is_directory=True)
            root = via / "share"
            probes.write_json_atomic(root / "nested" / "x.json", {"a": 1}, stop_at=root)
            self.assertEqual(json.loads((real / "share" / "nested" / "x.json").read_text()), {"a": 1})
            planted = root / "status"
            os.symlink(real, planted, target_is_directory=True)
            with self.assertRaises(ValueError):
                probes.write_json_atomic(planted / "x.json", {"a": 2}, stop_at=root)

    def test_replace_retries_a_transiently_locked_target(self):
        if os.name == "nt":
            import ctypes
            import threading

            with tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                target = root / "x.json"
                target.write_text("old")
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
                held = create(str(target), 0x80000000, 0x1, None, 3, 0, None)
                self.assertNotEqual(held, ctypes.c_void_p(-1).value)

                def release():
                    time.sleep(0.15)
                    kernel32.CloseHandle(ctypes.c_void_p(held))

                thread = threading.Thread(target=release)
                thread.start()
                try:
                    import unittest.mock as m

                    with m.patch.object(probes.time, "sleep", wraps=time.sleep) as retry_sleep:
                        probes.write_json_atomic(target, {"ok": 1}, stop_at=root)
                    self.assertTrue(any(call.args == (0.05,) for call in retry_sleep.call_args_list))
                finally:
                    thread.join(2)
                self.assertEqual(json.loads(target.read_text()), {"ok": 1})
            return
        import unittest.mock as m

        real = os.replace
        calls = []

        def flaky(src, dst, **kwargs):
            calls.append(1)
            if len(calls) < 3:
                raise PermissionError(13, "Access is denied")
            return real(src, dst, **kwargs)

        with tempfile.TemporaryDirectory() as tmp, m.patch.object(probes.os, "replace", flaky):
            probes.write_json_atomic(Path(tmp) / "a" / "x.json", {"ok": 1}, stop_at=Path(tmp))
            self.assertEqual(json.loads((Path(tmp) / "a" / "x.json").read_text()), {"ok": 1})
        self.assertEqual(len(calls), 3)

    @unittest.skipUnless(sys.platform == "win32", "Windows file sharing semantics")
    def test_publish_replaces_a_file_a_share_reader_holds_open(self):
        # Live 2026-10-10: the SMB server held windows-status.json open for the Mac with delete sharing,
        # and classic rename failed with access denied on every publish.
        import ctypes

        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel32.CreateFileW.argtypes = (
            ctypes.c_wchar_p,
            ctypes.c_uint32,
            ctypes.c_uint32,
            ctypes.c_void_p,
            ctypes.c_uint32,
            ctypes.c_uint32,
            ctypes.c_void_p,
        )
        kernel32.CreateFileW.restype = ctypes.c_void_p
        kernel32.CloseHandle.argtypes = (ctypes.c_void_p,)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            target = root / "llm-lab" / "status" / "x.json"
            probes.write_json_atomic(target, {"n": 0}, stop_at=root)
            reader = kernel32.CreateFileW(str(target), 0x80000000, 0x7, None, 3, 0x80, None)  # read, share all
            self.assertNotEqual(reader, ctypes.c_void_p(-1).value)
            try:
                probes.write_json_atomic(target, {"n": 1}, stop_at=root)
            finally:
                kernel32.CloseHandle(reader)
            self.assertEqual(json.loads(target.read_text()), {"n": 1})
            self.assertEqual([p.name for p in target.parent.iterdir()], ["x.json"])

    def test_publisher_holds_parent_against_directory_swap(self):
        from unittest import mock

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            directory = root / "publish"
            directory.mkdir()
            outside = root / "outside"
            outside.mkdir()
            original_check = probes.is_link_or_junction
            attempted = []

            def swap_during_check(path):
                result = original_check(path)
                if path == directory and not attempted:
                    try:
                        directory.rename(root / "old-publish")
                        os.symlink(outside, directory, target_is_directory=True)
                        attempted.append(True)
                    except OSError:
                        attempted.append(False)  # the open directory handle blocks replacement
                return result

            with mock.patch.object(probes, "is_link_or_junction", side_effect=swap_during_check):
                try:
                    probes.write_json_atomic(directory / "x.json", {"ok": 1}, stop_at=root)
                except (OSError, ValueError):
                    pass
            self.assertEqual(attempted, [True])
            self.assertEqual(list(outside.iterdir()), [])

    def test_path_shaped_model_ids_are_not_published(self):
        self.assertEqual(probes.public_id(r"C:\Users\user\.lmstudio\models\Qwen.gguf"), "Qwen.gguf")
        self.assertEqual(probes.public_id("/home/x/m.gguf"), "m.gguf")
        self.assertEqual(probes.public_id("models/foo.gguf"), "foo.gguf")
        self.assertEqual(probes.public_id("openai/gpt-oss-20b"), "openai/gpt-oss-20b")

    def test_peer_removed_during_stat_does_not_hide_other_peers(self):
        import contextlib
        from unittest import mock

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            directory = probes.peer_dir(root)
            directory.mkdir(parents=True)
            (directory / "mac.json").write_text(json.dumps(self.peer("mac")))
            with os.scandir(directory) as scan:
                live = next(iter(scan))

            class Vanished:
                name = "gone.json"
                path = str(directory / name)

                def is_file(self, follow_symlinks=False):
                    return True

                def stat(self, follow_symlinks=False):
                    raise FileNotFoundError()

            with mock.patch.object(probes.os, "scandir", return_value=contextlib.nullcontext(iter([Vanished(), live]))):
                peers, _ = probes.read_peers(root, "pc", 1000.0)
        self.assertEqual([peer["host"] for peer in peers], ["mac"])

    def test_legacy_mac_replaces_stale_duplicate(self):
        import datetime as dt

        now = 2_000_000_000.0
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            directory = probes.peer_dir(root)
            directory.mkdir(parents=True)
            (directory / "mac.json").write_text(json.dumps(self.peer("mac", now - 3600)))
            status = directory.parent / "mac-status.json"
            observed = dt.datetime.fromtimestamp(now - 5, dt.timezone.utc).isoformat().replace("+00:00", "Z")
            status.write_text(json.dumps({"schemaVersion": 1, "host": "mac", "observedAt": observed, "models": []}))
            peers, _ = probes.read_peers(root, "pc", now)
        self.assertEqual([(peer["host"], peer["source"]) for peer in peers], [("mac", "mac-status.json")])

    def test_legacy_mac_keeps_a_newer_stale_peer_and_survives_bad_models(self):
        import datetime as dt

        now = 2_000_000_000.0
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            directory = probes.peer_dir(root)
            directory.mkdir(parents=True)
            (directory / "mac.json").write_text(json.dumps(self.peer("mac", now - 60)))
            status = directory.parent / "mac-status.json"
            observed = dt.datetime.fromtimestamp(now - 3600, dt.timezone.utc).isoformat().replace("+00:00", "Z")
            status.write_text(json.dumps({"schemaVersion": 1, "host": "mac", "observedAt": observed, "models": []}))
            peers, _ = probes.read_peers(root, "pc", now)
            self.assertEqual([(peer["host"], peer["source"]) for peer in peers], [("mac", "agiw-peers")])
            for models in (5, {"id": "x"}):
                status.write_text(
                    json.dumps({"schemaVersion": 1, "host": "mac", "observedAt": observed, "models": models})
                )
                peers, _ = probes.read_peers(root, "pc", now)  # malformed legacy file is ignored, not fatal
                self.assertEqual([peer["source"] for peer in peers], ["agiw-peers"])

    def test_nvidia_path_does_not_search_user_path(self):
        from unittest import mock

        with (
            mock.patch.object(Path, "is_file", return_value=False),
            mock.patch.dict(os.environ, {"PATH": "C:\\untrusted"}),
        ):
            self.assertIsNone(probes.nvidia_smi_path())

    def test_the_mac_lan_probe_is_gone(self):
        # 0.2.0 reads the Mac from its presence only: nothing on the PC sends a request to the Mac's LM Studio.
        for name in (
            "MacPeer",
            "probe_mac",
            "mac_hosts",
            "candidate_addresses",
            "parse_mac_models",
            "PEER_PROBE_MAX_AGE",
            "DEFAULT_LANES",
        ):
            self.assertFalse(hasattr(probes, name), name)
        shim = Path(probes.__file__)
        for path in (shim, *sorted(shim.parent.glob("probes_*.py"))):
            with self.subTest(path=path.name):
                source = path.read_text(encoding="utf-8")
                self.assertNotIn("/api/v0/models", source)
                self.assertNotIn("lm_studio_port", source)

    def test_dictionary_patch_reaches_moved_probes_and_restores_binding(self):
        from unittest import mock

        lane = {"status": "fixture"}
        original = probes.LANE_UP
        self.assertIn("LANE_UP", dir(probes))
        self.assertEqual(probes.lane_health(lane)["state"], "unknown")
        with mock.patch.dict(vars(probes), {"LANE_UP": {"fixture"}}):
            self.assertEqual(probes.lane_health(lane)["state"], "up")
        self.assertIs(probes.LANE_UP, original)
        self.assertEqual(probes.lane_health(lane)["state"], "unknown")

    def test_reload_keeps_standard_module_introspection_and_patch_forwarding(self):
        from unittest import mock

        def fixture():
            return None

        fixture.__module__ = None
        lane = {"status": "fixture"}
        namespace = vars(probes)
        self.assertIs(type(namespace), dict)
        with mock.patch.dict(namespace, {"fixture": fixture, "fixture_alias": probes_lanes.lane_health}):
            self.addCleanup(probes.LANE_UP.discard, "fixture")
            probes.LANE_UP.add("fixture")
            self.assertEqual(probes.lane_health(lane)["state"], "up")
            self.assertIs(importlib.reload(probes), probes)
            self.assertIs(vars(probes), namespace)
            self.assertIs(namespace["fixture"], fixture)
            self.assertIs(namespace["fixture_alias"], probes_lanes.lane_health)
            self.assertEqual(probes.lane_health(lane)["state"], "unknown")
            if sys.version_info >= (3, 10):
                self.assertEqual(inspect.get_annotations(probes), {})
            self.assertIn("lane_health", pydoc.render_doc(probes, renderer=pydoc.plaintext))
            with mock.patch.object(probes, "LANE_UP", {"fixture"}):
                self.assertEqual(probes.lane_health(lane)["state"], "up")
            self.assertEqual(probes.lane_health(lane)["state"], "unknown")


class LiveRate(unittest.TestCase):
    def lane(self, *slots, task=7):
        return {
            "slots": [
                {"id": i, "isProcessing": busy, "decodedTokens": dec, "taskId": task + i}
                for i, (busy, dec) in enumerate(slots)
            ]
        }

    def test_rate_from_two_polls_of_one_request(self):
        rate, prev = probes.live_decode_rate({}, self.lane((True, 10), (False, None)), 100.0)
        self.assertIsNone(rate)
        rate, prev = probes.live_decode_rate(prev, self.lane((True, 110), (False, None)), 101.0)
        self.assertEqual(rate, 100.0)

    def test_new_request_or_long_gap_is_not_a_rate(self):
        _, prev = probes.live_decode_rate({}, self.lane((True, 500)), 100.0)
        self.assertIsNone(probes.live_decode_rate(prev, self.lane((True, 5)), 101.0)[0])
        _, prev = probes.live_decode_rate({}, self.lane((True, 5)), 100.0)
        self.assertIsNone(probes.live_decode_rate(prev, self.lane((True, 900)), 130.0)[0])

    def test_a_new_request_in_the_same_slot_is_not_a_rate(self):
        # 5 -> 120 decoded across two requests must not read as 115 tok/s.
        _, prev = probes.live_decode_rate({}, self.lane((True, 5), task=7), 100.0)
        self.assertIsNone(probes.live_decode_rate(prev, self.lane((True, 120), task=8), 101.0)[0])

    def test_no_task_id_means_no_rate(self):
        lane = {"slots": [{"id": 0, "isProcessing": True, "decodedTokens": 5, "taskId": None}]}
        _, prev = probes.live_decode_rate({}, lane, 100.0)
        lane["slots"][0]["decodedTokens"] = 50
        self.assertIsNone(probes.live_decode_rate(prev, lane, 101.0)[0])

    def test_two_busy_slots_sum(self):
        _, prev = probes.live_decode_rate({}, self.lane((True, 0), (True, 0)), 10.0)
        self.assertEqual(probes.live_decode_rate(prev, self.lane((True, 20), (True, 30)), 11.0)[0], 50.0)

    def test_a_busy_slot_without_a_prior_sample_makes_the_lane_rate_unknown_not_partial(self):
        # Slot 1 starts generating between polls: 20 tok/s from slot 0 alone would under-report the lane.
        _, prev = probes.live_decode_rate({}, self.lane((True, 0), (False, None)), 10.0)
        self.assertIsNone(probes.live_decode_rate(prev, self.lane((True, 20), (True, 30)), 11.0)[0])

    def test_one_good_slot_beside_an_unmeasurable_busy_slot_is_no_rate(self):
        for second_now in ((True, 5), (True, float("nan"))):  # count went down / odd count
            _, prev = probes.live_decode_rate({}, self.lane((True, 0), (True, 40)), 10.0)
            self.assertIsNone(probes.live_decode_rate(prev, self.lane((True, 20), second_now), 11.0)[0], second_now)
        lane = self.lane((True, 0), (True, 0))
        _, prev = probes.live_decode_rate({}, lane, 10.0)
        later = self.lane((True, 20), (True, 30))
        later["slots"][1]["taskId"] = None
        self.assertIsNone(probes.live_decode_rate(prev, later, 11.0)[0])

    def test_a_huge_count_is_not_an_infinite_rate(self):
        _, prev = probes.live_decode_rate({}, self.lane((True, 0)), 10.0)
        self.assertIsNone(probes.live_decode_rate(prev, self.lane((True, 1e308)), 10.2)[0])

    def test_a_busy_slot_with_no_new_tokens_counts_as_zero(self):
        _, prev = probes.live_decode_rate({}, self.lane((True, 0), (True, 40)), 10.0)
        self.assertEqual(probes.live_decode_rate(prev, self.lane((True, 20), (True, 40)), 11.0)[0], 20.0)

    def test_odd_decoded_counts_are_not_rates(self):
        for odd in (True, float("nan"), float("inf"), -5):
            lane = {"slots": [{"id": 0, "isProcessing": True, "decodedTokens": 5, "taskId": 7}]}
            _, prev = probes.live_decode_rate({}, lane, 100.0)
            lane["slots"][0]["decodedTokens"] = odd
            self.assertIsNone(probes.live_decode_rate(prev, lane, 101.0)[0], odd)


class Codemode(unittest.TestCase):
    def test_malformed_manifests_are_skipped_not_fatal(self):
        # [] or {"metrics": {}} must not stop sampling.
        with tempfile.TemporaryDirectory() as tmp:
            for i, value in enumerate(([], {"metrics": {}}, {"metrics": ["x", 3]})):
                run = Path(tmp) / f"2026092{i}-000000-aaaaaa"
                run.mkdir()
                (run / "manifest.json").write_text(json.dumps(value))
            jobs, source = probes.codemode_jobs(Path(tmp), [], time.time())
        self.assertEqual(jobs["recent"], [])
        self.assertIn("3 malformed manifests skipped", source["detail"])

    def test_runs_become_lane_jobs_with_whole_request_rates(self):
        specs = [{"id": "fast", "port": 1235, "alias": "g"}, {"id": "deep", "port": 1234, "alias": "q"}]
        with tempfile.TemporaryDirectory() as tmp:
            run = Path(tmp) / "20260924-053702-fd15a3"
            run.mkdir()
            (run / "manifest.json").write_text(
                json.dumps(
                    {
                        "run_id": run.name,
                        "verification": "CERTIFIED",
                        "metrics": [
                            {
                                "stage": "draft",
                                "kind": "local",
                                "served": "q",
                                "endpoint": "http://127.0.0.1:1234",
                                "tok": 334,
                                "sec": 32.2,
                                "finish": "stop",
                            },
                            {
                                "stage": "verify",
                                "kind": "local",
                                "served": "g",
                                "endpoint": "http://127.0.0.1:1235",
                                "tok": 499,
                                "sec": 6.4,
                                "finish": "length",
                            },
                            {
                                "stage": "verify",
                                "kind": "cloud",
                                "served": "x",
                                "endpoint": "https://e",
                                "tok": 1,
                                "sec": 1,
                            },
                        ],
                    }
                )
            )
            jobs, source = probes.codemode_jobs(Path(tmp), specs, time.time())
        rows = {r["stage"]: r for r in jobs["recent"]}
        self.assertEqual(set(rows), {"draft", "verify"})
        self.assertEqual((rows["draft"]["lane"], rows["draft"]["state"]), ("deep", "success"))
        self.assertEqual(rows["verify"]["flags"], ["hit-token-limit"])
        self.assertIsNone(rows["draft"]["predictedPerSecond"])
        self.assertEqual(rows["draft"]["approxPerSecond"], 10.4)
        self.assertEqual(jobs["lastSuccess"]["model"], "q")
        self.assertIn("not decode", source["detail"])

    def test_codemode_stages_newest_first(self):
        specs = [{"id": "deep", "port": 1234}, {"id": "fast", "port": 1235}]
        with tempfile.TemporaryDirectory() as tmp:
            run = Path(tmp) / "20260924-053702-fd15a3"
            run.mkdir()
            manifest = run / "manifest.json"
            for finish, state, latest_success in (("stop", "success", "g"), ("error", "error", "q")):
                with self.subTest(finish=finish):
                    metrics = [
                        {
                            "stage": stage,
                            "kind": "local",
                            "served": model,
                            "finish": outcome,
                            "endpoint": f"http://127.0.0.1:{port}",
                            "tok": 10,
                            "sec": 1,
                        }
                        for stage, model, outcome, port in (("draft", "q", "stop", 1234), ("verify", "g", finish, 1235))
                    ]
                    manifest.write_text(json.dumps({"run_id": "run", "metrics": metrics}))
                    jobs, _ = probes.codemode_jobs(Path(tmp), specs, time.time())
                    self.assertEqual(jobs["lastSuccess"]["model"], latest_success)
                    self.assertEqual(
                        [(row["id"], row["lane"], row["state"]) for row in jobs["recent"]],
                        [(f"{run.name}:run:verify:1", "fast", state), (f"{run.name}:run:draft:0", "deep", "success")],
                    )

    def test_codemode_stage_limit_keeps_newest_indices(self):
        with tempfile.TemporaryDirectory() as tmp:
            run = Path(tmp) / "20260924-053702-fd15a3"
            run.mkdir()
            metrics = [
                {"stage": "verify", "kind": "local", "served": f"model-{index}", "finish": "stop", "tok": 10, "sec": 1}
                for index in range(9)
            ]
            (run / "manifest.json").write_text(json.dumps({"run_id": "run", "metrics": metrics}))
            jobs, _ = probes.codemode_jobs(Path(tmp), [], time.time())

        self.assertEqual(
            [row["id"] for row in jobs["recent"]],
            [f"{run.name}:run:verify:{index}" for index in range(8, 0, -1)],
        )
        self.assertEqual(jobs["lastSuccess"]["model"], "model-8")
        self.assertTrue(jobs["truncated"])

    def test_a_manifest_a_few_milliseconds_ahead_of_the_clock_is_read(self):
        specs = [{"id": "deep", "port": 1234, "alias": "q"}]
        with tempfile.TemporaryDirectory() as tmp:
            run = Path(tmp) / "20260924-053702-fd15a3"
            run.mkdir()
            manifest = run / "manifest.json"
            manifest.write_text(
                json.dumps(
                    {
                        "run_id": run.name,
                        "metrics": [
                            {
                                "stage": "draft",
                                "kind": "local",
                                "served": "q",
                                "endpoint": "http://127.0.0.1:1234",
                                "tok": 10,
                                "sec": 1.0,
                                "finish": "stop",
                            }
                        ],
                    }
                )
            )
            now = time.time()
            os.utime(manifest, (now + 0.05, now + 0.05))
            jobs, _ = probes.codemode_jobs(Path(tmp), specs, now)
            self.assertEqual([r["stage"] for r in jobs["recent"]], ["draft"])
            self.assertEqual(jobs["recent"][0]["ageSeconds"], 0.0)
            os.utime(manifest, (now + 60, now + 60))
            jobs, _ = probes.codemode_jobs(Path(tmp), specs, now)
            self.assertEqual(jobs["recent"], [])

    def test_missing_folder(self):
        jobs, source = probes.codemode_jobs(Path("/nonexistent"), [], 0)
        self.assertEqual((jobs["recent"], source["state"]), ([], "unavailable"))

    def test_job_without_an_endpoint_port_is_not_attributed_to_an_undeclared_lane(self):
        specs, _ = probes.lane_specs(Path("/nonexistent-share-for-undeclared-lanes"))
        self.assertEqual([spec["port"] for spec in specs], [None, None])
        with tempfile.TemporaryDirectory() as tmp:
            run = Path(tmp) / "20261227-120000"
            run.mkdir()
            (run / "manifest.json").write_text(
                json.dumps(
                    {
                        "metrics": [
                            {
                                "kind": "local",
                                "endpoint": "http://localhost/v1",
                                "stage": "code",
                                "tok": 3,
                                "sec": 1,
                                "model": "m",
                                "finish": "stop",
                            }
                        ]
                    }
                )
            )
            jobs, _ = probes.codemode_jobs(Path(tmp), specs, time.time())
        self.assertIsNone(jobs["recent"][0]["lane"])
        self.assertIsNone(jobs["lastSuccess"]["lane"])
        declared = [{"id": "fast", "port": 1235, "alias": "g"}, {"id": "deep", "port": 1234, "alias": "q"}]
        with tempfile.TemporaryDirectory() as tmp:
            run = Path(tmp) / "20261227-120001"
            run.mkdir()
            (run / "manifest.json").write_text(
                json.dumps(
                    {
                        "metrics": [
                            {
                                "kind": "local",
                                "endpoint": "http://127.0.0.1:1234",
                                "stage": "code",
                                "tok": 3,
                                "sec": 1,
                                "model": "q",
                                "finish": "stop",
                            }
                        ]
                    }
                )
            )
            jobs, _ = probes.codemode_jobs(Path(tmp), declared, time.time())
        self.assertEqual(jobs["recent"][0]["lane"], "deep")


class PeerLink(unittest.TestCase):
    def write(self, root, name, value, age=0.0):
        directory = probes.peer_dir(root)
        directory.mkdir(parents=True, exist_ok=True)
        (directory / name).write_text(json.dumps(value))

    def peer(self, host, observed, **extra):
        return {
            "schemaVersion": 1,
            "kind": "agiw-peer",
            "host": host,
            "platform": "macos",
            "edition": "mac",
            "version": "1.0.0",
            "observedUnix": observed,
            "health": "ok",
            "models": [{"id": "qwen/qwen3.8-27b", "loadedState": "loaded", "activity": "idle"}],
            **extra,
        }

    def test_reads_fresh_and_stale_peers_and_skips_itself(self):
        now = 1000.0
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.write(root, "example-mbp.json", self.peer("example-mbp", now - 4))
            self.write(root, "linux-tower.json", self.peer("linux-tower", now - 7200, platform="linux"))
            self.write(root, "winpc01.json", self.peer("winpc01", now - 1, platform="windows"))
            self.write(root, "junk.json", {"kind": "other"})
            peers, source = probes.read_peers(root, "winpc01", now)
        self.assertEqual([p["host"] for p in peers], ["example-mbp", "linux-tower"])
        self.assertEqual([p["fresh"] for p in peers], [True, False])
        self.assertEqual(source["state"], "live")
        self.assertIn("1 reported (example-mbp;", source["detail"])

    def test_legacy_mac_status_counts_when_no_fresh_mac_peer(self):
        import datetime as dt

        now = 2_000_000_000.0
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            status = root / "llm-lab" / "status"
            status.mkdir(parents=True)
            observed = dt.datetime.fromtimestamp(now - 10, dt.timezone.utc).isoformat().replace("+00:00", "Z")
            (status / "mac-status.json").write_text(
                json.dumps(
                    {
                        "schemaVersion": 1,
                        "host": "mac",
                        "observedAt": observed,
                        "health": "partial",
                        "models": [
                            {"id": "qwen/qwen3.8-27b", "host": "mac", "loadedState": "loaded"},
                            {"id": "x", "host": "windows", "loadedState": "loaded"},
                        ],
                    }
                )
            )
            peers, source = probes.read_peers(root, "pc", now)
        self.assertEqual((peers[0]["host"], peers[0]["source"], peers[0]["fresh"]), ("mac", "mac-status.json", True))
        self.assertEqual([m["id"] for m in peers[0]["models"]], ["qwen/qwen3.8-27b"])

    def test_presence_freshness_uses_unrounded_age(self):
        now = 2_000_000_000.0
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for age in (29.999, 30.0, 30.04, 30.05):
                with self.subTest(age=age):
                    self.write(root, "mac.json", self.peer("mac", now - age))
                    peers, source = probes.read_peers(root, "pc", now)
                    self.assertEqual(len(peers), 1)
                    self.assertEqual(peers[0]["fresh"], age <= 30)
                    self.assertEqual(peers[0]["ageSeconds"], now - (now - age))
                    self.assertEqual(source["state"], "live" if age <= 30 else "unavailable")
                    self.assertFalse(peers[0]["verified"])
                    self.assertEqual(peers[0]["models"][0]["loadedState"], "loaded")

    def test_legacy_freshness_uses_unrounded_age(self):
        import datetime as dt

        now = 2_000_000_000.0
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            status = root / "llm-lab" / "status"
            status.mkdir(parents=True)
            for age in (29.999, 30.0, 30.04, 30.05):
                with self.subTest(age=age):
                    observed = dt.datetime.fromtimestamp(now - age, dt.timezone.utc).isoformat()
                    (status / "mac-status.json").write_text(
                        json.dumps(
                            {
                                "schemaVersion": 1,
                                "host": "mac",
                                "observedAt": observed,
                                "models": [{"id": "reported-model", "host": "mac", "loadedState": "loaded"}],
                            }
                        )
                    )
                    peers, source = probes.read_peers(root, "pc", now)
                    self.assertEqual(len(peers), 1)
                    self.assertEqual(peers[0]["fresh"], age <= 30)
                    self.assertEqual(peers[0]["ageSeconds"], now - (now - age))
                    self.assertEqual(source["state"], "live" if age <= 30 else "unavailable")
                    self.assertFalse(peers[0]["verified"])
                    self.assertEqual(peers[0]["models"][0]["loadedState"], "loaded")

    def test_expired_presence_allows_a_fresh_legacy_fallback(self):
        import datetime as dt

        now = 2_000_000_000.0
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for presence_age, legacy_age, expected in ((30.04, 10, "mac-status.json"), (10, 30.04, "agiw-peers")):
                with self.subTest(presence_age=presence_age, legacy_age=legacy_age):
                    self.write(root, "mac.json", self.peer("mac", now - presence_age))
                    observed = dt.datetime.fromtimestamp(now - legacy_age, dt.timezone.utc).isoformat()
                    (probes.peer_dir(root).parent / "mac-status.json").write_text(
                        json.dumps(
                            {
                                "schemaVersion": 1,
                                "host": "mac",
                                "observedAt": observed,
                                "models": [{"id": "legacy-model", "host": "mac", "loadedState": "inactive"}],
                            }
                        )
                    )
                    peers, source = probes.read_peers(root, "pc", now)
                    self.assertEqual([(p["source"], p["fresh"]) for p in peers], [(expected, True)])
                    self.assertEqual(peers[0]["ageSeconds"], 10)
                    self.assertEqual(source["state"], "live")
                    self.assertFalse(peers[0]["verified"])

    def test_future_or_malformed_presence_is_ignored(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.write(root, "f.json", self.peer("future", 5000.0))
            self.write(root, "h.json", self.peer("bad host!", 990.0))
            peers, source = probes.read_peers(root, "pc", 1000.0)
        self.assertEqual(peers, [])
        self.assertEqual(source["state"], "unavailable")

    def test_invalid_clock_keeps_a_valid_peer(self):
        now = 2_000_000_000.0
        invalid = (
            10**1000,
            -(10**1000),
            10**12 + 1,
            -(10**12) - 1,
            1e12 + 1,
            -1e12 - 1,
            True,
            None,
            "2000000000",
            float("nan"),
            float("inf"),
        )
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for index, observed in enumerate(invalid):
                with self.subTest(clock=index):
                    bad = self.peer("bad-peer", observed)
                    # Both validation and file isolation must handle invalid clocks.
                    self.assertIsNone(probes._validate_peer(bad, now))
                    for bad_newest in (False, True):
                        with self.subTest(bad_newest=bad_newest):
                            self.write(root, "bad-peer.json", bad)
                            self.write(root, "good-peer.json", self.peer("good-peer", now - 4))
                            for name, mtime in (
                                ("bad-peer.json", now if bad_newest else now - 1),
                                ("good-peer.json", now - 1 if bad_newest else now),
                            ):
                                os.utime(probes.peer_dir(root) / name, (mtime, mtime))
                            peers, source = probes.read_peers(root, "pc", now)
                            self.assertEqual([(p["host"], p["fresh"]) for p in peers], [("good-peer", True)])
                            self.assertEqual(source["state"], "live")

    def test_oversized_clock_keeps_fresh_legacy_fallback(self):
        import datetime as dt

        now = 2_000_000_000.0
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for sign in (1, -1):
                with self.subTest(sign=sign):
                    self.write(root, "bad-peer.json", self.peer("bad-peer", sign * 10**1000))
                    observed = dt.datetime.fromtimestamp(now - 4, dt.timezone.utc).isoformat()
                    (probes.peer_dir(root).parent / "mac-status.json").write_text(
                        json.dumps(
                            {
                                "schemaVersion": 1,
                                "host": "mac",
                                "observedAt": observed,
                                "models": [{"id": "legacy-model", "host": "mac", "loadedState": "loaded"}],
                            }
                        )
                    )
                    peers, source = probes.read_peers(root, "pc", now)
                    self.assertEqual(
                        [(p["host"], p["source"], p["fresh"]) for p in peers], [("mac", "mac-status.json", True)]
                    )
                    self.assertEqual(peers[0]["models"][0]["id"], "legacy-model")
                    self.assertEqual(source["state"], "live")

    def test_clock_future_and_freshness_boundaries(self):
        now = 2_000_000_000.0
        # The future limit is the Mac reader's 2 s (PEER_FUTURE_SKEW), so both editions refuse the same reports.
        for offset, accepted, fresh in (
            (1, True, True),
            (2, True, True),
            (2.5, False, None),
            (5, False, None),
            (-30, True, True),
            (-30.04, True, False),
        ):
            with self.subTest(offset=offset):
                peer = probes._validate_peer(self.peer("mac", now + offset), now)
                if accepted:
                    self.assertEqual(peer["fresh"], fresh)
                    self.assertEqual(peer["ageSeconds"], max(0.0, now - (now + offset)))
                else:
                    self.assertIsNone(peer)
        self.assertFalse(probes._validate_peer(self.peer("mac", -1), now)["fresh"])

    def test_non_canonical_schema_is_not_a_peer(self):
        now = 2_000_000_000.0
        for schema in (True, False, 1.0, "1", None, 2):
            with self.subTest(schema=schema):
                self.assertIsNone(probes._validate_peer(self.peer("mac", now - 1, schemaVersion=schema), now))

    def test_overflow_in_one_candidate_keeps_other_peer_reports(self):
        from unittest import mock

        now = 2_000_000_000.0
        validate = probes._validate_peer

        def validate_with_overflow(value, at):
            if value["host"] == "bad-peer":
                raise OverflowError("Test numeric overflow")
            return validate(value, at)

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.write(root, "good-peer.json", self.peer("good-peer", now - 4))
            self.write(root, "bad-peer.json", self.peer("bad-peer", now - 4))
            with mock.patch.object(probes, "_validate_peer", side_effect=validate_with_overflow):
                peers, source = probes.read_peers(root, "pc", now)
        self.assertEqual([p["host"] for p in peers], ["good-peer"])
        self.assertEqual(source["state"], "live")


class PeerInventoryCompleteness(unittest.TestCase):
    NOW = 2_000_000_000.0

    def row(self, model_id, loaded="loaded"):
        return {"id": model_id, "loadedState": loaded, "activity": "idle"}

    def peer(self, models, **extra):
        return {
            "schemaVersion": 1,
            "kind": "agiw-peer",
            "host": "configured-mac",
            "platform": "macos",
            "observedUnix": self.NOW - 4,
            "models": models,
            **extra,
        }

    def validate(self, document):
        peer = probes._validate_peer(document, self.NOW)
        self.assertIsNotNone(peer, "inventory defects must preserve a valid peer report")
        return peer

    def test_old_paths_are_projected_but_published_names_are_unchanged(self):
        rows = [self.row(name) for name in ("llama", "llama.gguf", "foo%bar", "~foo")]
        self.assertEqual(self.validate(self.peer(rows, modelsTotal=4))["models"], rows)
        paths = [self.row("/tmp/foo.gguf"), self.row(r"C:\models\foo.gguf")]
        peer = self.validate(self.peer(paths, modelsTotal=2))
        self.assertFalse(peer["modelsComplete"])
        self.assertEqual(peer["models"], [self.row("foo")])
        doc = self.peer(paths, platform="mac", observedAt="2033-05-18T03:33:20Z")
        self.assertIsNone(probes._peer_link_status(doc, "mac", self.NOW))
        doc["models"] = rows + paths[:1]
        self.assertEqual(probes._peer_link_status(doc, "mac", self.NOW)["models"], rows + [self.row("foo")])

    def test_complete_inventory_requires_the_exact_integer_row_count(self):
        rows = [self.row("fast"), self.row("deep", "inactive")]
        peer = self.validate(self.peer(rows, modelsTotal=2))
        self.assertIs(peer.get("modelsComplete"), True)
        self.assertEqual(peer["models"], rows)
        self.assertEqual((peer["fresh"], peer["ageSeconds"]), (True, 4.0))
        empty = self.validate(self.peer([], modelsTotal=0))
        self.assertIs(empty.get("modelsComplete"), True)
        self.assertEqual(empty["models"], [])

    def test_missing_invalid_and_mismatched_totals_preserve_rows_without_a_count_claim(self):
        rows = [self.row("fast"), self.row("deep", "inactive")]
        totals = (None, "2", 2.0, -1, 0, 1, 3, [], {}, float("nan"), float("inf"), 10**1000)
        for index, total in enumerate(totals):
            with self.subTest(total_case=index):
                peer = self.validate(self.peer(rows, modelsTotal=total))
                self.assertIs(peer.get("modelsComplete"), False)
                self.assertEqual(peer["models"], rows)
        missing = self.validate(self.peer(rows))
        self.assertIs(missing.get("modelsComplete"), False)
        self.assertEqual(missing["models"], rows)
        for total, models in ((True, [self.row("fast")]), (False, [])):
            with self.subTest(boolean_total=total):
                self.assertIs(self.validate(self.peer(models, modelsTotal=total)).get("modelsComplete"), False)

    def test_missing_model_list_is_incomplete_even_with_a_zero_total(self):
        document = self.peer([], modelsTotal=0)
        del document["models"]
        peer = self.validate(document)
        self.assertEqual(peer["models"], [])
        self.assertIs(peer.get("modelsComplete"), False)
        for models in (None, False, 0, "model", {}):
            with self.subTest(models=models):
                peer = self.validate(self.peer(models, modelsTotal=0))
                self.assertEqual((peer["models"], peer["modelsComplete"]), ([], False))

    def test_capped_inventory_never_becomes_complete_from_a_forged_retained_total(self):
        for count in (32, 33, 40):
            rows = [self.row(f"model-{index}", "inactive") for index in range(count)]
            for total in {32, count}:
                with self.subTest(rows=count, total=total):
                    peer = self.validate(self.peer(rows, modelsTotal=total))
                    self.assertEqual(peer["models"], rows[:32])
                    self.assertIs(peer.get("modelsComplete"), count == 32)
        retained = [self.row(f"model-{index}") for index in range(32)]
        self.assertIs(self.validate(self.peer(retained, modelsTotal=40)).get("modelsComplete"), False)

    def test_dropped_model_rows_keep_valid_neighbors_and_make_inventory_incomplete(self):
        invalid = (None, [], "model", {}, {"id": None}, {"id": True}, {"id": 12}, {"id": ""}, {"id": " \t "})
        first, last = self.row("first", "inactive"), self.row("last")
        for index, bad in enumerate(invalid):
            for total in (2, 3):
                with self.subTest(row_case=index, total=total):
                    peer = self.validate(self.peer([first, bad, last], modelsTotal=total))
                    self.assertEqual(peer["models"], [first, last])
                    self.assertIs(peer.get("modelsComplete"), False)

    def test_duplicate_ids_and_truncation_collisions_keep_only_the_first_row(self):
        cases = (("same-model", "same-model"), ("x" * 120 + "-first", "x" * 120 + "-second"))
        for first_id, second_id in cases:
            for total in (1, 2):
                with self.subTest(truncated=len(first_id) > 120, total=total):
                    peer = self.validate(
                        self.peer([self.row(first_id, "inactive"), self.row(second_id)], modelsTotal=total)
                    )
                    self.assertEqual(peer["models"], [self.row(first_id[:120], "inactive")])
                    self.assertIs(peer.get("modelsComplete"), False)

    def test_invalid_residency_stays_unknown_and_incomplete(self):
        for loaded in (None, True, False, 1, 7, "LOADED", "loading", "not-loaded", [], {}):
            with self.subTest(loaded=loaded):
                peer = self.validate(self.peer([self.row("reported", loaded)], modelsTotal=1))
                self.assertEqual(peer["models"], [self.row("reported", "unknown")])
                self.assertIs(peer.get("modelsComplete"), False)

    def test_canonical_unknown_residency_preserves_structural_completeness(self):
        rows = [self.row("reported", "unknown")]
        peer = self.validate(self.peer(rows, modelsTotal=1))
        self.assertEqual(peer["models"], rows)
        self.assertIs(peer.get("modelsComplete"), True)


class PeerPresenceCompleteness(unittest.TestCase):
    def test_loaded_models_are_first_stable_and_total_precedes_the_cap(self):
        lanes = [
            {"id": f"lane-{i}", "expectedModel": f"model-{i}", "status": "idle" if i in (33, 35) else "unknown"}
            for i in range(36)
        ]
        snapshot = {"sampledAt": 1000.0, "lanes": lanes}
        presence = probes.peer_presence(snapshot, "pc")
        self.assertEqual(presence["modelsTotal"], 36)
        self.assertEqual(
            [row["id"] for row in presence["models"]], ["model-33", "model-35"] + [f"model-{i}" for i in range(30)]
        )
        row = probes._validate_peer(presence, 1001.0)
        self.assertFalse(row["modelsComplete"])
        self.assertEqual(sum(model["loadedState"] == "loaded" for model in row["models"]), 2)
        self.assertEqual(snapshot["lanes"], lanes)

    def test_uncapped_and_empty_presence_lists_are_complete(self):
        for lanes in ([], [{"id": "fast", "expectedModel": "model", "status": "idle"}]):
            with self.subTest(lanes=lanes):
                presence = probes.peer_presence({"sampledAt": 1000.0, "lanes": lanes}, "pc")
                self.assertEqual(presence["modelsTotal"], len(lanes))
                self.assertTrue(probes._validate_peer(presence, 1001.0)["modelsComplete"])


class LegacyPeerCompleteness(unittest.TestCase):
    def row(self, age=1.0, **over):
        import datetime as dt

        now = 2_000_000_000.0
        observed = dt.datetime.fromtimestamp(now - age, dt.timezone.utc).isoformat().replace("+00:00", "Z")
        value = {
            "schemaVersion": 1,
            "host": "mac",
            "observedAt": observed,
            "models": [{"id": "model", "host": "mac", "loadedState": "loaded", "activity": "idle"}],
            **over,
        }
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            path = root / "llm-lab" / "status" / "mac-status.json"
            path.parent.mkdir(parents=True)
            path.write_text(json.dumps(value))
            return probes._legacy_mac_status(root, now)

    def test_complete_empty_and_32_row_inventories_need_no_total(self):
        self.assertTrue(self.row()["modelsComplete"])
        for count in (0, 32):
            row = self.row(models=[{"id": f"model-{i}", "host": "mac", "loadedState": "unknown"} for i in range(count)])
            self.assertEqual((len(row["models"]), row["modelsComplete"]), (count, True))

    def test_nonlists_invalid_dropped_and_capped_rows_are_incomplete(self):
        for models in (
            None,
            False,
            0,
            "model",
            {},
            [{"id": ""}],
            [{"id": "model", "host": "windows"}],
            [None],
            [{"id": "m", "host": "mac"}, {"id": 7, "host": "mac"}],
        ):
            with self.subTest(models=models):
                self.assertFalse(self.row(models=models)["modelsComplete"])
        row = self.row(models=[{"id": f"model-{i}", "host": "mac"} for i in range(33)])
        self.assertEqual((len(row["models"]), row["modelsComplete"]), (32, False))

    def test_duplicates_keep_the_first_occurrence(self):
        row = self.row(
            models=[
                {"id": "same", "host": "mac", "loadedState": "inactive"},
                {"id": "same", "host": "mac", "loadedState": "loaded"},
            ]
        )
        self.assertEqual(row["models"], [{"id": "same", "loadedState": "inactive", "activity": "unknown"}])
        self.assertFalse(row["modelsComplete"])

    def test_invalid_residency_is_unknown_and_incomplete(self):
        for state in (None, True, False, 7, "loading", [], {}):
            with self.subTest(state=state):
                row = self.row(models=[{"id": "model", "host": "mac", "loadedState": state}])
                self.assertEqual(row["models"], [{"id": "model", "loadedState": "unknown", "activity": "unknown"}])
                self.assertFalse(row["modelsComplete"])
        self.assertFalse(self.row(models=[{"id": "model", "host": "mac"}])["modelsComplete"])

    def test_schema_and_freshness_use_canonical_values(self):
        for schema in (True, False, 1.0, "1", None, 2):
            with self.subTest(schema=schema):
                self.assertIsNone(self.row(schemaVersion=schema))
        for age, fresh in ((30.0, True), (30.049, False)):
            row = self.row(age=age)
            self.assertEqual((row["ageSeconds"], row["fresh"]), (2_000_000_000.0 - (2_000_000_000.0 - age), fresh))


class LaneConfig(unittest.TestCase):
    def test_reads_declared_lanes(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "windows-llm-pipeline"
            path.mkdir()
            (path / "config.json").write_text(
                json.dumps(
                    {
                        "runtime": {
                            "lane_layout": {"name": "L"},
                            "lanes": {
                                "fast": {"port": 1235, "alias": "a", "device": "CUDA0"},
                                "deep": {"port": 1234, "alias": "b", "device": "none"},
                            },
                        }
                    }
                ),
                encoding="utf-8-sig",
            )
            specs, source = probes.lane_specs(Path(tmp))
        self.assertEqual([(s["id"], s["port"], s["alias"]) for s in specs], [("fast", 1235, "a"), ("deep", 1234, "b")])
        self.assertEqual(source["state"], "live")
        self.assertIn("layout L", source["detail"])

    def test_missing_lane_stays_as_explicit_unknown(self):
        # A config with only the fast lane must not drop the deep lane silently.
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "windows-llm-pipeline"
            path.mkdir()
            (path / "config.json").write_text(
                json.dumps({"runtime": {"lanes": {"fast": {"port": 1235, "alias": "a"}}}})
            )
            specs, source = probes.lane_specs(Path(tmp))
        self.assertEqual([s["id"] for s in specs], ["fast", "deep"])
        self.assertTrue(specs[1]["undeclared"])
        # The missing lane carries no port or model: nothing about it is guessed (fail closed).
        self.assertEqual((specs[1]["port"], specs[1]["alias"]), (None, "deep lane (not configured)"))
        self.assertEqual(source["state"], "error")
        lane = probes.probe_lane(specs[1], fake_fetch({"/health": {"status": "ok"}}))
        self.assertEqual((lane["status"], lane["endpoint"], lane["port"]), ("undeclared", None, None))

    def write_lanes(self, tmp, lanes):
        path = Path(tmp) / "windows-llm-pipeline"
        path.mkdir()
        (path / "config.json").write_text(json.dumps({"runtime": {"lanes": lanes}}))

    def test_lanes_sharing_a_port_are_ambiguous_and_never_probed(self):
        # Ownership is attributed by port: two lanes on one port would collapse into one owner.
        with tempfile.TemporaryDirectory() as tmp:
            self.write_lanes(tmp, {"fast": {"port": 1235, "alias": "a"}, "deep": {"port": 1235, "alias": "b"}})
            specs, source = probes.lane_specs(Path(tmp))
        self.assertEqual(
            [(s["id"], s["port"], s["undeclared"], s["configReason"]) for s in specs],
            [("fast", None, True, "ambiguous"), ("deep", None, True, "ambiguous")],
        )
        self.assertEqual(source["state"], "error")
        self.assertIn("fast, deep lane port or alias declared more than once", source["detail"])
        # Neither declared value is carried forward, so nothing can be probed or attributed by it.
        self.assertNotIn("1235", json.dumps([specs, source]))
        fetch = fake_fetch({"/health": {"status": "ok"}})
        calls = []
        lanes = [probes.probe_lane(spec, lambda *args: calls.append(args) or fetch(*args)) for spec in specs]
        self.assertEqual(calls, [])
        self.assertEqual(
            [(lane["status"], lane["port"], lane["endpoint"], lane["configReason"]) for lane in lanes],
            [("undeclared", None, None, "ambiguous")] * 2,
        )
        self.assertTrue(all("more than once" in lane["detail"] and "not probed" in lane["detail"] for lane in lanes))
        self.assertEqual(probes.lanes_health(lanes), "unknown")
        status = probes.pc_status({"observedAt": "2026-10-17T00:00:00Z", "observerVersion": "0.2.0", "lanes": lanes})
        self.assertEqual((status["health"], status["models"]), ("unknown", []))
        self.assertIn(
            "lane port or alias declared more than once; lane ambiguous, not probed: fast, deep", status["limitations"]
        )
        self.assertFalse(any("lanes not configured" in item for item in status["limitations"]))

    def test_lanes_sharing_an_alias_are_ambiguous_and_never_probed(self):
        # Model rows and the public inventory are keyed by alias, so one alias on two lanes would collapse.
        with tempfile.TemporaryDirectory() as tmp:
            self.write_lanes(tmp, {"fast": {"port": 1235, "alias": "same"}, "deep": {"port": 1234, "alias": "same"}})
            specs, source = probes.lane_specs(Path(tmp))
        self.assertEqual(
            [(s["id"], s["port"], s["configReason"]) for s in specs],
            [("fast", None, "ambiguous"), ("deep", None, "ambiguous")],
        )
        self.assertEqual(source["state"], "error")
        self.assertNotIn("same", json.dumps(specs))

    def test_a_malformed_lane_is_missing_not_ambiguous_and_distinct_lanes_stay_live(self):
        # A lane that never validated cannot clash: the other declared lane keeps working.
        with tempfile.TemporaryDirectory() as tmp:
            self.write_lanes(tmp, {"fast": {"port": 1235, "alias": "a"}, "deep": {"port": 1235, "alias": 5}})
            specs, source = probes.lane_specs(Path(tmp))
        self.assertEqual(
            [(s["id"], s["port"], s.get("configReason")) for s in specs],
            [("fast", 1235, None), ("deep", None, "missing")],
        )
        self.assertIn("deep lane missing or malformed", source["detail"])
        self.assertNotIn("more than once", source["detail"])
        with tempfile.TemporaryDirectory() as tmp:
            self.write_lanes(tmp, {"fast": {"port": 1235, "alias": "a"}, "deep": {"port": 1236, "alias": "b"}})
            specs, source = probes.lane_specs(Path(tmp))
        self.assertEqual(
            (source["state"], [(s["id"], s["port"]) for s in specs]), ("live", [("fast", 1235), ("deep", 1236)])
        )
        self.assertEqual(probes.ambiguous_lane_ids(specs), [])

    def test_malformed_shapes_fall_back(self):
        # Valid JSON with the wrong shape must not raise.
        for config in (
            [],
            {"runtime": []},
            {"runtime": {"lanes": []}},
            {
                "runtime": {
                    "lane_layout": "x",
                    "lanes": {"fast": {"port": 1, "alias": "a"}, "deep": {"port": 2, "alias": "b"}},
                }
            },
        ):
            with tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "windows-llm-pipeline"
                path.mkdir()
                (path / "config.json").write_text(json.dumps(config))
                specs, _ = probes.lane_specs(Path(tmp))
            self.assertEqual(len(specs), 2, config)

    def test_unreadable_config_fails_closed(self):
        specs, source = probes.lane_specs(Path("/nonexistent"))
        self.assertEqual(
            [(s["id"], s["port"], s.get("undeclared")) for s in specs], [("fast", None, True), ("deep", None, True)]
        )
        self.assertEqual(source["state"], "unavailable")
        self.assertIn("no lane is probed", source["detail"])
        self.assertNotIn("1234", json.dumps([specs, source]))


class Memory(unittest.TestCase):
    def assert_reading(
        self,
        available_units,
        commit_available_units,
        level,
        available_percent,
        commit_percent,
        available_reason,
        commit_reason,
    ):
        from unittest import mock

        unit = 2**20
        status = mock.Mock(
            return_value={
                "totalPhys": 10000 * unit,
                "availPhys": available_units * unit,
                "commitLimit": 10000 * unit,
                "commitAvail": commit_available_units * unit,
            }
        )
        rows = [{"label": "fixture.exe", "residentBytes": unit, "processCount": 1, "gpuAllocBytes": None}]
        consumers = mock.Mock(return_value=rows)
        block, source = probes.memory_block(status_fn=status, consumers_fn=consumers)
        # Publication remains rounded even when the raw reading changes the level.
        self.assertEqual(
            set(block),
            {
                "level",
                "availablePercent",
                "totalBytes",
                "availableBytes",
                "commitPercent",
                "swapUsedBytes",
                "compressedBytes",
                "gpuAllocBytes",
                "consumers",
                "consumersKnown",
                "suggestions",
                "reasons",
                "paused",
            },
        )
        self.assertEqual(block["availablePercent"], available_percent)
        self.assertEqual(block["commitPercent"], commit_percent)
        self.assertEqual((block["totalBytes"], block["availableBytes"]), (10000 * unit, available_units * unit))
        self.assertEqual(
            block["reasons"],
            [f"{available_reason}% of 10 GB RAM available", f"commit charge {commit_reason}% of limit"],
        )
        self.assertEqual(
            (block["swapUsedBytes"], block["compressedBytes"], block["gpuAllocBytes"], block["paused"]),
            (None, None, None, []),
        )
        self.assertEqual(source["state"], "live")
        status.assert_called_once_with()
        self.assertEqual(block["level"], level)
        self.assertEqual(
            block["suggestions"],
            ["Close apps you are not using before loading another model"] if level in ("tight", "critical") else [],
        )
        self.assertEqual(block["consumers"], rows if level != "ok" else [])
        self.assertEqual(consumers.call_count, int(level != "ok"))

    def test_physical_thresholds_classify_raw_readings_and_preserve_rounded_publication(self):
        # Below and at 20, 12, 6 percent, then ordinary readings exercising one decimal place.
        cases = (
            (1996, "watch", 20.0, "20"),
            (2000, "ok", 20.0, "20"),
            (1196, "tight", 12.0, "12"),
            (1200, "watch", 12.0, "12"),
            (596, "critical", 6.0, "6"),
            (600, "tight", 6.0, "6"),
            (3012, "ok", 30.1, "30"),
            (1513, "watch", 15.1, "15"),
            (812, "tight", 8.1, "8"),
            (312, "critical", 3.1, "3"),
        )
        for available, level, display, reason in cases:
            with self.subTest(raw_available_percent=available / 100):
                self.assert_reading(available, 2500, level, display, 75.0, reason, "75")

    def test_commit_threshold_classifies_raw_reading_despite_the_same_rounded_publication(self):
        for commit_available, level in ((504, "ok"), (500, "tight")):
            with self.subTest(raw_commit_percent=(10000 - commit_available) / 100):
                self.assert_reading(3000, commit_available, level, 30.0, 95.0, "30", "95")

    def test_levels(self):
        self.assertEqual(probes.memory_level(50, 40), "ok")
        self.assertEqual(probes.memory_level(15, 40), "watch")
        self.assertEqual(probes.memory_level(8, 40), "tight")
        self.assertEqual(probes.memory_level(3, 40), "critical")
        self.assertEqual(probes.memory_level(50, 97), "tight")

    def test_block(self):
        gib = 2**30
        block, source = probes.memory_block(
            lambda: {"totalPhys": 64 * gib, "availPhys": 4 * gib, "commitLimit": 80 * gib, "commitAvail": 20 * gib},
            lambda: [
                {
                    "label": "llama-server.exe",
                    "residentBytes": 30 * gib,
                    "processCount": 2,
                    "gpuAllocBytes": None,
                    "lane": True,
                }
            ],
        )
        self.assertEqual(block["level"], "tight")
        self.assertEqual(block["availablePercent"], 6.2)
        self.assertEqual(block["consumers"][0]["label"], "Local LLM server")
        self.assertEqual(source["state"], "live")

    def test_unreadable(self):
        def broken():
            raise OSError("no")

        block, source = probes.memory_block(broken)
        self.assertEqual(block["level"], "unknown")
        self.assertEqual(source["state"], "unavailable")


class Gpu(unittest.TestCase):
    def test_parse(self):
        rows = probes.parse_nvidia_csv("0, NVIDIA GeForce RTX 3080 Ti, 37, 11000, 12288, 61, 220.5\n")
        self.assertEqual(rows[0]["name"], "NVIDIA GeForce RTX 3080 Ti")
        self.assertEqual(rows[0]["utilizationPercent"], 37.0)
        self.assertEqual((rows[0]["memoryUsedMiB"], rows[0]["memoryTotalMiB"]), (11000, 12288))
        self.assertIs(type(rows[0]["memoryUsedMiB"]), int)
        self.assertIs(type(rows[0]["memoryTotalMiB"]), int)
        sys.path.append(str(Path(__file__).resolve().parents[2]))
        from inference_collect import attach, vram_from_gpus

        parsed = probes.parse_nvidia_csv("0, RTX, 25, 512, 8192, 45, 90")
        document = attach(
            {},
            "pc",
            fetch=lambda *_: (_ for _ in ()).throw(AssertionError("unexpected fetch")),
            vram=vram_from_gpus(parsed),
            targets=[],
        )
        node = next(item for item in document["nodes"] if item["id"] == "pc")
        self.assertEqual((parsed[0]["memoryUsedMiB"], parsed[0]["memoryTotalMiB"]), (512, 8192))
        self.assertEqual((node["vramUsedMiB"], node["vramTotalMiB"]), (512, 8192))

    def test_unreported_fields_are_none_not_zero(self):
        row = probes.parse_nvidia_csv("0, X, [N/A], 1, 2, 30, [N/A]")[0]
        self.assertIsNone(row["powerW"])
        self.assertIsNone(row["utilizationPercent"])

    def test_bad_reading_voids(self):
        for text in ("0, X, 140, 1, 2, 30, 1", "0, X, 1, 5, 2, 30, 1", "0, X, 1"):
            with self.assertRaises(ValueError):
                probes.parse_nvidia_csv(text)

    def test_runner_failure_is_a_source_not_a_crash(self):
        def runner(*_):
            raise RuntimeError("exit 9")

        gpus, source = probes.nvidia_gpus(runner)
        self.assertEqual((gpus, source["state"]), ([], "error"))


class Queue(unittest.TestCase):
    def test_counts_and_stale_claims(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for state, names in (("pending", ["a", "b"]), ("claimed", ["c", "d"]), ("completed", ["e"])):
                (root / state).mkdir()
                for name in names:
                    (root / state / f"{name}.json").write_text("{}")
            old = time.time() - 1800
            os.utime(root / "claimed" / "c.json", (old, old))
            pipeline, source = probes.route_queue(root)
        self.assertEqual(pipeline["queue"]["staleClaimed"], 1)
        # A recent claim is "claimed" (execution unknown), never "running".
        self.assertEqual(pipeline["status"], "claimed")
        self.assertIn("execution unknown", source["detail"])
        self.assertIn("older than 15 min", source["detail"])

    def test_day_old_pending_is_stale_not_queued(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "pending").mkdir()
            (root / "claimed").mkdir()
            (root / "pending" / "p.json").write_text("{}")
            old = time.time() - 16 * 86400
            os.utime(root / "pending" / "p.json", (old, old))
            pipeline, source = probes.route_queue(root)
        self.assertEqual(pipeline["status"], "idle")
        self.assertIn("stale, not queued", source["detail"])

    def test_missing_queue_is_unavailable_not_idle(self):
        pipeline, source = probes.route_queue(Path("/nonexistent/queue"))
        self.assertIsNone(pipeline["status"])
        self.assertEqual(source["state"], "unavailable")

    def test_a_stale_pending_job_does_not_hide_a_fresh_one(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "pending").mkdir()
            (root / "claimed").mkdir()
            for name in ("old", "new"):
                (root / "pending" / f"{name}.json").write_text("{}")
            old = time.time() - 3 * 86400
            os.utime(root / "pending" / "old.json", (old, old))
            pipeline, source = probes.route_queue(root)
        self.assertEqual(pipeline["status"], "queued")
        self.assertEqual(pipeline["queue"]["stalePending"], 1)

    def test_a_file_a_few_milliseconds_ahead_of_the_clock_is_not_future_dated(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "pending").mkdir()
            (root / "claimed").mkdir()
            (root / "pending" / "new.json").write_text("{}")
            now = time.time()
            os.utime(root / "pending" / "new.json", (now + 0.05, now + 0.05))
            pipeline, _ = probes.route_queue(root, now)
        self.assertEqual(pipeline["status"], "queued")
        self.assertEqual(pipeline["queue"]["oldestPendingSeconds"], 0.0)

    def test_a_file_well_ahead_of_the_clock_is_still_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "pending").mkdir()
            (root / "claimed").mkdir()
            (root / "pending" / "new.json").write_text("{}")
            now = time.time()
            os.utime(root / "pending" / "new.json", (now + 60, now + 60))
            pipeline, source = probes.route_queue(root, now)
        self.assertIsNone(pipeline["status"])
        self.assertEqual(source["state"], "unavailable")

    def test_only_stale_claims_reads_queued_or_idle(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "claimed").mkdir()
            (root / "pending").mkdir()
            (root / "claimed" / "x.json").write_text("{}")
            old = time.time() - 9000
            os.utime(root / "claimed" / "x.json", (old, old))
            pipeline, _ = probes.route_queue(root)
        self.assertEqual(pipeline["status"], "idle")


class ConfiguredMacName(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.path = self.root / "llm-lab" / "mac-reach" / "hosts.json"
        self.path.parent.mkdir(parents=True)

    def name(self, value):
        self.path.write_text(json.dumps(value), encoding="utf-8")
        return self.read_name()

    def read_name(self):
        helper = getattr(probes, "configured_mac_name", None)
        self.assertTrue(callable(helper), "configured identity needs a validated independent reader")
        return helper(self.root)

    def test_hostname_wins_over_mdns_without_depending_on_probe_configuration(self):
        self.assertEqual(
            self.name(
                {"mac": {"hostname": "Configured-Mac", "mdns": "different.local", "ips": None, "lm_studio_port": []}}
            ),
            "Configured-Mac",
        )

    def test_mdns_is_used_when_hostname_is_missing_or_invalid(self):
        for hostname in (None, "", " ", True, [], "bad/name", "bad..name"):
            with self.subTest(hostname=hostname):
                self.assertEqual(
                    self.name({"mac": {"hostname": hostname, "mdns": "Configured-Mac.local"}}), "Configured-Mac.local"
                )
        self.assertEqual(self.name({"mac": {"mdns": "Configured-Mac.local"}}), "Configured-Mac.local")

    def test_case_domain_and_trailing_dns_dot_preserve_the_configured_identity(self):
        for field in ("hostname", "mdns"):
            for value in (
                "Configured-Mac",
                "CONFIGURED-MAC.local",
                "Configured-Mac.EXAMPLE.local.",
                "  Configured-Mac.local  ",
            ):
                with self.subTest(field=field, value=value):
                    name = self.name({"mac": {field: value}})
                    self.assertEqual(name, value.strip())
                    self.assertEqual(name.split(".")[0].casefold(), "configured-mac")

    def test_malformed_shapes_and_names_return_none(self):
        shapes = (None, [], True, {}, {"mac": None}, {"mac": []}, {"mac": True})
        for value in shapes:
            with self.subTest(config=value):
                self.assertIsNone(self.name(value))
        names = (
            None,
            False,
            [],
            {},
            "",
            " ",
            ".",
            ".mac",
            "mac..local",
            "mac/name",
            "mac:1234",
            "mac\n.local",
            "mac\x00.local",
            "x" * 64,
            ".".join(["x" * 63] * 5),
        )
        for field in ("hostname", "mdns"):
            for index, value in enumerate(names):
                with self.subTest(field=field, name_case=index):
                    self.assertIsNone(self.name({"mac": {field: value}}))

    def test_missing_malformed_and_oversized_files_return_none(self):
        self.assertIsNone(self.read_name())
        for raw in ("{", '{"mac":{"hostname":"mac"},"padding":"' + "x" * 256_001 + '"}'):
            with self.subTest(size=len(raw)):
                self.path.write_text(raw, encoding="utf-8")
                self.assertIsNone(self.read_name())


class PCPresenceModels(unittest.TestCase):
    NOW = 2_000_000_000.0

    def snapshot(self):
        import datetime as dt

        return {
            "sampledAt": self.NOW,
            "observedAt": dt.datetime.fromtimestamp(self.NOW, dt.timezone.utc).isoformat(),
            "observerVersion": "test",
            "dashboardPort": 8767,
            "lanes": [
                {
                    "id": "fast",
                    "port": 1235,
                    "expectedModel": "openai/gpt-oss-20b",
                    "status": "busy",
                    "phase": "decoding",
                    "slotsBusy": 1,
                    "slotsTotal": 2,
                    "servedModel": r"C:\private\models\gpt-oss-20b.gguf",
                    "liveTokensPerSecond": 12.5,
                },
                {
                    "id": "deep",
                    "port": 1234,
                    "expectedModel": "qwen3.8-27b",
                    "status": "idle",
                    "phase": "idle",
                    "slotsBusy": 0,
                    "slotsTotal": 2,
                    "servedModel": "/private/models/qwen.gguf",
                    "liveTokensPerSecond": 0,
                },
            ],
        }

    def mixed_snapshot(self, count):
        snapshot = self.snapshot()
        template = snapshot["lanes"][0]
        loaded = {1, 5, count - 2, count - 1}
        snapshot["lanes"] = [
            {
                **template,
                "id": f"lane-{index:02d}",
                "port": 2000 + index,
                "expectedModel": f"model-{index:02d}",
                "servedModel": f"model-{index:02d}",
                "status": "idle" if index in loaded else "stale",
                "phase": "idle",
                "slotsBusy": 0,
                "liveTokensPerSecond": 0 if index in loaded else None,
            }
            for index in range(count)
        ]
        return snapshot

    def test_presence_total_counts_both_required_model_rows(self):
        presence = probes.peer_presence(self.snapshot(), "test-pc")
        self.assertEqual(
            presence["models"],
            [
                {
                    "id": "gpt-oss-20b",
                    "aliases": ["openai/gpt-oss-20b"],
                    "loadedState": "loaded",
                    "activity": "decoding",
                    "slotsBusy": 1,
                    "slotsTotal": 2,
                    "lane": "fast",
                    "servedModel": "gpt-oss-20b.gguf",
                    "liveTokensPerSecond": 12.5,
                },
                {
                    "id": "Qwen3.8-27B Q4_K_M",
                    "aliases": ["qwen3.8-27b"],
                    "loadedState": "loaded",
                    "activity": "idle",
                    "slotsBusy": 0,
                    "slotsTotal": 2,
                    "lane": "deep",
                    "servedModel": "qwen.gguf",
                    "liveTokensPerSecond": 0,
                },
            ],
        )
        self.assertIs(type(presence.get("modelsTotal")), int)
        self.assertEqual(presence["modelsTotal"], 2)

    def test_presence_total_keeps_unknown_rows_and_uncapped_order(self):
        for state in ("unknown", "stale", "unreachable", "loading", "identity_mismatch"):
            with self.subTest(state=state):
                snapshot = self.snapshot()
                snapshot["lanes"][0]["status"] = state
                presence = probes.peer_presence(snapshot, "test-pc")
                self.assertEqual([row["id"] for row in presence["models"]], ["gpt-oss-20b", "Qwen3.8-27B Q4_K_M"])
                self.assertEqual([row["loadedState"] for row in presence["models"]], ["unknown", "loaded"])
                self.assertEqual([row["activity"] for row in presence["models"]], ["unknown", "idle"])
                self.assertIs(type(presence.get("modelsTotal")), int)
                self.assertEqual(presence["modelsTotal"], 2)
        for count in (31, 32):
            with self.subTest(count=count):
                presence = probes.peer_presence(self.mixed_snapshot(count), "test-pc")
                self.assertEqual(
                    [row["id"] for row in presence["models"]], [f"model-{index:02d}" for index in range(count)]
                )
                self.assertEqual(presence["models"][0]["loadedState"], "unknown")
                self.assertIs(type(presence.get("modelsTotal")), int)
                self.assertEqual(presence["modelsTotal"], count)

    def test_capped_presence_keeps_loaded_tail_and_uncapped_total(self):
        from copy import deepcopy

        for count in (33, 40):
            with self.subTest(count=count):
                snapshot = self.mixed_snapshot(count)
                original = deepcopy(snapshot)
                presence = probes.peer_presence(snapshot, "test-pc")
                self.assertEqual(len(presence["models"]), 32)
                loaded = [1, 5, count - 2, count - 1]
                retained = loaded + [index for index in range(count) if index not in loaded][:28]
                self.assertEqual(
                    [row["id"] for row in presence["models"]], [f"model-{index:02d}" for index in retained]
                )
                self.assertEqual([row["loadedState"] for row in presence["models"]], ["loaded"] * 4 + ["unknown"] * 28)
                self.assertEqual(
                    [row["lane"] for row in presence["models"]], [f"lane-{index:02d}" for index in retained]
                )
                self.assertIs(type(presence.get("modelsTotal")), int)
                self.assertEqual(presence["modelsTotal"], count)
                self.assertLessEqual(len(json.dumps(presence, allow_nan=False).encode("utf-8")), probes.PEER_MAX_BYTES)
                self.assertEqual(snapshot, original, "capping must not alter the sampled evidence")

    def test_legacy_status_over_32_models_still_refuses_and_keeps_previous_file(self):
        import contextlib
        import io
        from copy import deepcopy
        from types import SimpleNamespace
        from unittest import mock

        from agiw_win.server import SnapshotStore, sample

        snapshot = self.mixed_snapshot(33)
        status = probes.pc_status(snapshot)
        self.assertEqual(len(status["models"]), 33)
        self.assertNotIn("modelsTotal", status)
        with self.assertRaisesRegex(ValueError, "status header invalid"):
            probes.validate_status(status)
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            target = root / "llm-lab" / "status" / probes.STATUS_FILE_NAME
            previous = probes.pc_status(self.snapshot())
            probes.validate_status(previous)
            probes.write_json_atomic(target, previous, probes.STATUS_MAX_BYTES, stop_at=root)
            previous_bytes = target.read_bytes()
            collector = SimpleNamespace(share_root=root, host="test-pc", collect=lambda **_: deepcopy(snapshot))
            stop = mock.Mock()
            stop.is_set.side_effect = [False, True]
            store, errors = SnapshotStore(), io.StringIO()
            with contextlib.redirect_stderr(errors):
                sample(store, collector, stop, publish_to=target, publish_every=0.0)
            self.assertEqual(store.sequence, 1, "the actual publisher must process the oversized sample")
            self.assertIn("status header invalid", errors.getvalue())
            self.assertEqual(target.read_bytes(), previous_bytes)
            self.assertEqual([path.name for path in target.parent.iterdir()], [target.name])

    def test_presence_keeps_status_model_details_from_the_same_sample(self):
        from copy import deepcopy

        snapshot = self.snapshot()
        original = deepcopy(snapshot)
        status = probes.pc_status(snapshot)
        presence = probes.peer_presence(snapshot, "test-pc")
        self.assertEqual(presence["observedAt"], status["observedAt"])
        self.assertEqual(presence["observedUnix"], snapshot["sampledAt"])
        self.assertEqual([row["id"] for row in presence["models"]], ["gpt-oss-20b", "Qwen3.8-27B Q4_K_M"])
        for row, status_row in zip(presence["models"], status["models"]):
            for key in (
                "id",
                "aliases",
                "loadedState",
                "activity",
                "slotsBusy",
                "slotsTotal",
                "lane",
                "servedModel",
                "liveTokensPerSecond",
            ):
                with self.subTest(model=row["id"], key=key):
                    self.assertIn(key, row)
                    self.assertEqual(row[key], status_row[key])
        payload = json.dumps(presence, allow_nan=False).encode("utf-8")
        self.assertNotIn(b"private", payload)
        self.assertLessEqual(len(payload), probes.PEER_MAX_BYTES)
        self.assertEqual(snapshot, original, "publishing must not alter the sampled evidence")

    def test_presence_omits_invalid_optional_model_details(self):
        bad_text = (None, True, 4, [], {}, "", "fast\n", "fast\x00")
        bad_rates = (None, True, False, "12.5", [], {}, -0.01, float("nan"), float("inf"), -float("inf"), 10**1000)
        for key, values in (("id", bad_text), ("servedModel", bad_text), ("liveTokensPerSecond", bad_rates)):
            for value in values:
                with self.subTest(key=key, value_type=type(value).__name__, value=repr(value)[:80]):
                    snapshot = self.snapshot()
                    snapshot["lanes"][0][key] = value
                    presence = probes.peer_presence(snapshot, "test-pc")
                    self.assertNotIn("lane" if key == "id" else key, presence["models"][0])
                    self.assertEqual(len(presence["models"]), 2, "invalid optional fields must keep the sample")
                    self.assertEqual(presence["models"][1]["id"], "Qwen3.8-27B Q4_K_M")
                    json.dumps(presence, allow_nan=False)
                    self.assertIs(type(presence.get("modelsTotal")), int)
                    self.assertEqual(presence["modelsTotal"], 2)

    def test_extra_presence_details_do_not_change_the_pc_peer_reader(self):
        from copy import deepcopy

        presence = probes.peer_presence(self.snapshot(), "other-pc")
        # Exercise the reader independently of the publisher, including fields
        # that it deliberately does not project into an unsigned peer report.
        presence["models"][0].update(lane="fast", servedModel="gpt-oss-20b.gguf", liveTokensPerSecond=12.5)
        legacy = deepcopy(presence)
        for row in legacy["models"]:
            for key in ("lane", "servedModel", "liveTokensPerSecond"):
                row.pop(key, None)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            target = probes.peer_dir(root) / "other-pc.json"
            probes.write_json_atomic(target, legacy, probes.PEER_MAX_BYTES)
            before = probes.read_peers(root, "test-pc", self.NOW)
            probes.write_json_atomic(target, presence, probes.PEER_MAX_BYTES)
            after = probes.read_peers(root, "test-pc", self.NOW)
        self.assertEqual(after, before)
        self.assertTrue(after[0][0]["fresh"])
        self.assertFalse(after[0][0]["verified"])


class PCStatusComponents(unittest.TestCase):
    def publish(self, *components):
        snapshot = {
            "observedAt": "2023-11-14T22:13:20Z",
            "observerVersion": "test",
            "lanes": [
                {"id": "fast", "expectedModel": "openai/gpt-oss-20b", "status": "idle"},
                {"id": "deep", "expectedModel": "qwen3.8-27b", "status": "busy"},
            ],
        }
        baseline = probes.pc_status(snapshot)
        out = probes.pc_status({**snapshot, "components": list(components)})
        probes.validate_status(out)
        self.assertEqual(
            {k: v for k, v in out.items() if k != "components"},
            {k: v for k, v in baseline.items() if k != "components"},
        )
        return out

    def test_known_components_keep_peer_fields_and_legacy_reader_fields(self):
        nisi = {
            "id": "nisi",
            "label": "Nisi gate",
            "state": "ready",
            "detail": "pins verified",
            "authorModel": "private-extra",
            "secretPath": "do not publish",
        }
        jev = {
            "id": "jev",
            "label": "Jev",
            "state": "unknown",
            "detail": "no passive record",
            "lastJudgedAgeSeconds": 12.5,
            "prompt": "do not publish",
        }
        out = self.publish(nisi, jev)
        self.assertEqual(
            out["components"],
            [
                {
                    "id": "nisi",
                    "label": "Nisi gate",
                    "state": "ready",
                    "detail": "pins verified",
                    "name": "Nisi gate",
                    "status": "ready",
                },
                {
                    "id": "jev",
                    "label": "Jev",
                    "state": "unknown",
                    "detail": "no passive record",
                    "lastJudgedAgeSeconds": 12.5,
                    "name": "Jev",
                    "status": "unknown",
                },
            ],
        )
        self.assertLessEqual(len(json.dumps(out, allow_nan=False).encode("utf-8")), probes.STATUS_MAX_BYTES)
        self.assertEqual(nisi["secretPath"], "do not publish")  # publishing does not mutate its snapshot

    def test_canonical_text_removes_controls_then_caps_without_changing_legacy_fields(self):
        text = "\x00\n" + "a\t" * 130 + "\x7f\x85"
        row = self.publish({"id": "nisi", "label": text, "state": text, "detail": text})["components"][0]
        self.assertEqual(
            {k: row[k] for k in ("label", "state", "detail")}, {k: "a" * 128 for k in ("label", "state", "detail")}
        )
        self.assertEqual((row["name"], row["status"]), (text, text))
        row = self.publish({"id": "jev", "label": "Jev", "state": "unknown", "detail": "caf\u00e9"})["components"][0]
        self.assertEqual(row["detail"], "caf\u00e9")

    def test_missing_or_invalid_canonical_text_is_omitted_without_guesses(self):
        for value in (None, True, 123, [], {}, "", "\x00\n\t", "   "):
            with self.subTest(value=value):
                row = self.publish({"id": "jev", "label": value, "state": value, "detail": value})["components"][0]
                self.assertEqual(row, {"id": "jev", "name": value, "status": value})
        self.assertEqual(self.publish({"id": "nisi"})["components"], [{"id": "nisi", "name": None, "status": None}])

    def test_judgment_age_requires_a_finite_nonnegative_number_and_preserves_zero(self):
        for age in (0, -0.0, 12.5, 10**13, 1e300, sys.float_info.max):
            with self.subTest(age=age):
                row = self.publish({"id": "jev", "lastJudgedAgeSeconds": age})["components"][0]
                self.assertEqual(row["lastJudgedAgeSeconds"], age)
        for age in (None, True, False, -0.001, float("nan"), float("inf"), -float("inf"), "12", [], {}, 10**400):
            with self.subTest(age_type=type(age).__name__):
                row = self.publish({"id": "jev", "lastJudgedAgeSeconds": age})["components"][0]
                self.assertNotIn("lastJudgedAgeSeconds", row)

    def test_other_or_missing_ids_keep_exactly_the_existing_reader_shape(self):
        for component_id in ("other", "NISI", "", None, True, [], {}):
            with self.subTest(component_id=component_id):
                component = {
                    "id": component_id,
                    "label": "original\nlabel",
                    "state": ["unknown"],
                    "detail": "not exported",
                    "lastJudgedAgeSeconds": 4,
                }
                self.assertEqual(
                    self.publish(component)["components"], [{"name": "original\nlabel", "status": ["unknown"]}]
                )
        self.assertEqual(
            self.publish({"label": "Jev", "state": "unknown"})["components"], [{"name": "Jev", "status": "unknown"}]
        )

    def test_malformed_component_rows_cannot_drop_the_status_sample(self):
        out = self.publish(None, True, [], "nisi", {"id": "nisi", "label": "Nisi gate", "state": "ready"})
        self.assertEqual(
            out["components"],
            [{"id": "nisi", "label": "Nisi gate", "state": "ready", "name": "Nisi gate", "status": "ready"}],
        )
        for malformed in (True, 123, "nisi", {"id": "nisi"}):
            with self.subTest(container=malformed):
                self.assertEqual(probes.pc_status({"components": malformed})["components"], [])


class PCStatusLimitations(unittest.TestCase):
    NOW = 1700000000.0

    def status(self, peer=Ellipsis, mismatch=False, sampled_at=1700000000.0):
        data = {
            "observedAt": "2023-11-14T22:13:20Z",
            "sampledAt": sampled_at,
            "observerVersion": "test",
            "lanes": [
                {
                    "id": "fast",
                    "expectedModel": "openai/gpt-oss-20b",
                    "port": 1235,
                    "status": "idle",
                    "phase": "idle",
                    "slotsBusy": 0,
                    "slotsTotal": 2,
                },
                {
                    "id": "deep",
                    "expectedModel": "qwen3.8-27b",
                    "port": 1236,
                    "status": "identity_mismatch" if mismatch else "busy",
                    "phase": "generating",
                    "slotsBusy": 1,
                    "slotsTotal": 2,
                },
            ],
        }
        if peer is not Ellipsis:
            data["macPeer"] = peer
        status = probes.pc_status(data)
        probes.validate_status(status)
        self.assertEqual((status["schemaVersion"], status["host"]), (1, "windows"))
        self.assertEqual([m["id"] for m in status["models"]], ["gpt-oss-20b", "Qwen3.8-27B Q4_K_M"])
        self.assertEqual([m["aliases"] for m in status["models"]], [["openai/gpt-oss-20b"], ["qwen3.8-27b"]])
        self.assertEqual([m["loadedState"] for m in status["models"]], ["loaded", "unknown" if mismatch else "loaded"])
        self.assertEqual(status["observedAt"], data["observedAt"])
        self.assertEqual(
            set(status),
            {
                "schemaVersion",
                "observedAt",
                "host",
                "producer",
                "health",
                "tasks",
                "models",
                "modelsComplete",
                "gpus",
                "adapters",
                "memory",
                "routeQueue",
                "components",
                "limitations",
                "handsOff",
            },
        )
        self.assertLessEqual(len(status["limitations"]), 3)
        for limitation in status["limitations"]:
            self.assertIsInstance(limitation, str)
            self.assertLessEqual(len(limitation), 80)
            self.assertTrue(all(32 <= ord(c) <= 126 for c in limitation))
        return status

    def test_a_linked_mac_needs_no_limitation(self):
        for extra in ({}, {"reason": "refused"}, {"reason": ["timeout"]}):
            with self.subTest(extra=extra):
                self.assertEqual(self.status({"state": "linked", **extra})["limitations"], [])

    def test_no_lan_wording_survives(self):
        for peer in (
            Ellipsis,
            None,
            {},
            {"state": "reachable"},
            {"state": "unreachable", "reason": "refused"},
            {"state": "unknown", "reason": "no-report"},
            {"state": "unknown", "reason": "stale"},
        ):
            with self.subTest(peer=peer):
                limitations = self.status(peer)["limitations"]
                self.assertNotIn("LAN", " ".join(limitations))
                self.assertNotIn("LM Studio", " ".join(limitations))

    def test_missing_stale_and_malformed_mac_evidence_is_unknown(self):
        for peer in (
            Ellipsis,
            None,
            {},
            {"state": "unknown"},
            {"state": "unknown", "reason": "no-report"},
            {"state": "unknown", "reason": "stale"},
            {"state": "reachable"},
            [],
            ["linked"],
            "linked",
            True,
            {"state": ["linked"]},
            {"state": {"value": "linked"}},
        ):
            with self.subTest(peer=peer):
                self.assertEqual(
                    self.status(peer)["limitations"], ["mac presence on SharedChami not fresh; Mac state unknown"]
                )

    def test_an_unconfigured_mac_is_named_as_such(self):
        self.assertEqual(
            self.status({"state": "unknown", "reason": "unconfigured"})["limitations"],
            ["no Mac configured in hosts.json; Mac reports not attributed"],
        )

    def test_identity_mismatch_and_pair_owned_lanes_are_listed_first(self):
        status = self.status({"state": "unknown", "reason": "stale"}, mismatch=True)
        self.assertEqual(
            status["limitations"],
            ["lane identity mismatch: deep", "mac presence on SharedChami not fresh; Mac state unknown"],
        )
        data = {
            "observedAt": "2023-11-14T22:13:20Z",
            "observerVersion": "test",
            "macPeer": {"state": "linked"},
            "lanes": [
                {"id": "fast", "expectedModel": "openai/gpt-oss-20b", "status": "idle", "phase": "idle"},
                {"id": "deep", "expectedModel": "qwen3.8-27b", "status": "not_agiw"},
            ],
        }
        out = probes.pc_status(data)
        self.assertEqual(out["limitations"], ["lane port held by NVIDIA PAIR, not counted: deep"])
        self.assertEqual([m["loadedState"] for m in out["models"]], ["loaded", "unknown"])
        self.assertEqual(out["health"], "degraded")


class Nisi(unittest.TestCase):
    def lanes(self, fast, deep):
        return [
            {"id": "fast", "status": fast, "expectedModel": "gpt"},
            {"id": "deep", "status": deep, "expectedModel": "qwen"},
        ]

    def test_states(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.assertEqual(probes.nisi_component(self.lanes("idle", "idle"), root)["state"], "unknown")
            (root / "nisi-gate-v0.2").mkdir()
            (root / "nisi-gate-v0.2" / "nisi_gate.mjs").write_text("")
            ready = probes.nisi_component(self.lanes("idle", "busy"), root)
            self.assertEqual((ready["state"], ready["authorModel"], ready["reviewerModel"]), ("ready", "qwen", "gpt"))
            self.assertEqual(probes.nisi_component(self.lanes("idle", "unreachable"), root)["state"], "unknown")
            self.assertEqual(
                probes.nisi_component(self.lanes("identity_mismatch", "idle"), root)["state"], "needs-action"
            )


class Share(unittest.TestCase):
    def test_states(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.assertEqual(probes.share_health(root)[0]["state"], "missing")
            (root / "llm-lab").mkdir()
            self.assertEqual(probes.share_health(root)[0]["state"], "degraded")
            (root / "llm-lab" / "config.json").write_text("{}")
            self.assertEqual(probes.share_health(root)[0]["state"], "ready")


if __name__ == "__main__":
    unittest.main()
