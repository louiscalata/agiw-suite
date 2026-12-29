import ctypes
import http.client
import io
import json
import os
import random
import socket
import string
import threading
import time
import unittest
from contextlib import redirect_stdout
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import Mock, patch
from urllib import error as urlerror

from agiw import free_pool_call as fpc

SHIPPED = Path(fpc.__file__).with_name("free_pool_routing.json")
FAKE_KEY = "fixture-only-key-value"
SMALL = "Fix the bug: def add(a, b): return a - b"


class FakeResponse:
    def __init__(self, payload):
        self.payload = json.dumps(payload).encode()

    def read(self, _limit=None):
        return self.payload

    def __enter__(self):
        return self

    def __exit__(self, *_exc):
        return False


def api_payload(model="gpt-5.6-terra", payer="openai", text="def add(a, b): return a + b", total=120):
    return {
        "id": "resp_fixture_1",
        "model": model,
        "billing": {"payer": payer},
        "usage": {"input_tokens": total - 20, "output_tokens": 20, "total_tokens": total},
        "output": [{"type": "message", "content": [{"type": "output_text", "text": text}]}],
    }


def mechanics_config():
    cfg = json.loads(SHIPPED.read_text(encoding="utf-8"))
    for group in cfg["groups"].values():
        group.pop("disabled", None)
        group.pop("blocked_utc_days", None)
    for key, entry in cfg["models"].items():
        entry.pop("verified_machines", None)
        if entry.get("doc_status") == "active" and entry["group"] != "official_10M":
            entry["enabled"] = key != "gpt-6.2-sol"
            entry["code_trusted"] = key in ("gpt-6.1-sol", "gpt-6-sol", "gpt-6-astra")
    cfg["routes"].update(cfg["routes_1m_when_reenabled"])
    cfg["routes"]["large_change"] = ["gpt-6-astra", "gpt-6.1-sol", "gpt-5.5", "gpt-6-sol", "gpt-6.2-astra"]
    cfg["local_lanes_only"] = []
    return cfg


class PoolResponseTests(unittest.TestCase):
    def test_interim_responses_before_final_status(self):
        def reply(prefix):
            stream = io.BytesIO(prefix + b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")

            def connect(conn):
                conn.sock = unittest.mock.Mock()
                conn.sock.makefile.return_value = stream

            with patch.object(http.client.HTTPSConnection, "connect", connect):
                with fpc._urlopen(fpc.ENDPOINT, timeout=2) as response:
                    return response.read()

        self.assertEqual(reply(b""), b"{}")
        hints = b"HTTP/1.1 103 Early Hints\r\nLink: /example\r\n\r\n"
        self.assertEqual(reply(b"HTTP/1.1 100 Continue\r\n\r\n" + hints * 2), b"{}")
        with self.assertRaises(urlerror.URLError):
            reply(hints * 100)


class RoutingBase(unittest.TestCase):
    def setUp(self):
        self.tmp = TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.machine_path = self.root / "free_pool_machine.json"
        # Guard mechanics are tested on the shipped config with the 1M and empirical groups switched back on (as they
        # would be once their billing is explained). ShippedConfigTests checks the config exactly as shipped.
        self.routing = self.root / "mechanics-routing.json"
        self.routing.write_text(json.dumps(mechanics_config()), encoding="utf-8")
        self.write_machine("m5")
        self.cfg = fpc.load_routing(self.routing)
        self.calls = []
        env = {"OPENAI_FREE_POOL_API_KEY": FAKE_KEY}
        self.env = patch.dict(os.environ, env, clear=False)
        self.env.start()
        self.addCleanup(self.env.stop)
        self.addCleanup(self.tmp.cleanup)
        self.prompt = self.root / "prompt.txt"
        self.prompt.write_text(SMALL, encoding="utf-8")

    def write_machine(self, machine_id, **extra):
        data = {
            "machine_id": machine_id,
            "receipts_dir": str(self.root / "receipts"),
            "disabled_file": str(self.root / "free-pool-disabled.json"),
            **extra,
        }
        self.machine_path.write_text(json.dumps(data), encoding="utf-8")

    def machine(self):
        return fpc.load_machine(self.cfg, self.machine_path)

    def opener(self, *responses):
        queue = list(responses)

        def fake(req, timeout=None):
            body = json.loads(req.data)
            self.calls.append(body)
            item = queue.pop(0)
            if isinstance(item, BaseException):
                raise item
            return FakeResponse(item)

        return patch.object(fpc, "_urlopen", side_effect=fake)

    def run_cli(self, *args, routing=None):
        argv = [*args, "--machine-config", str(self.machine_path), "--routing", str(routing or self.routing)]
        out = io.StringIO()
        with redirect_stdout(out):
            code = fpc.main(argv)
        text = out.getvalue()
        self.assertNotIn(FAKE_KEY, text)
        lines = [line for line in text.splitlines() if line.strip()]
        return code, (json.loads(lines[-1]) if lines and lines[-1].startswith("{") else text)

    def real(self, *extra):
        return (str(self.prompt), "--project", "agiw-suite", "--source", "code", "--lane", "unit-test", *extra)

    def ledger_rows(self):
        path = self.root / "receipts" / fpc.LEDGER_NAME
        if not path.exists():
            return []
        return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()]

    def seed(self, **row):
        path = self.root / "receipts" / fpc.LEDGER_NAME
        path.parent.mkdir(parents=True, exist_ok=True)
        row.setdefault("utc_day", fpc.utc_day())
        with path.open("a", encoding="utf-8") as handle:
            handle.write(json.dumps(row) + "\n")


class ConfigTests(RoutingBase):
    def test_every_listed_model_has_group_and_active_ones_have_caps_and_strengths(self):
        groups = self.cfg["groups"]
        self.assertEqual(groups["official_1M"]["daily_cap"], 1_000_000)
        self.assertEqual(groups["official_10M"]["daily_cap"], 10_000_000)
        self.assertFalse(groups["empirical_6.2"]["official"])
        for key, entry in self.cfg["models"].items():
            self.assertIn(entry["group"], groups, key)
            if entry.get("doc_status") == "active":
                self.assertIn("max_total_tokens", entry, key)
                self.assertIn("max_output_tokens", entry, key)
                self.assertTrue(entry["strengths"], key)
        self.assertFalse(self.cfg["models"]["gpt-6.2-sol"]["enabled"])
        self.assertTrue(self.cfg["models"]["gpt-6.2-astra"]["requires_hard"])

    def test_fleet_split_sums_to_one(self):
        split = self.cfg["fleet"]["split"]
        self.assertEqual(split, {"m5": 0.6, "pc": 0.25, "macpro": 0.15})
        self.assertAlmostEqual(sum(split.values()), 1.0)

    def test_routing_order_per_kind_and_mini_off_code_routes(self):
        routes = self.cfg["routes"]
        self.assertEqual(
            set(routes), {"small_patch", "large_change", "review", "docs_text", "extraction", "long_context"}
        )
        for kind in self.cfg["code_kinds"]:
            self.assertNotIn("gpt-5.4-mini", routes[kind])
        self.assertEqual(routes["docs_text"][0], "gpt-5.6-terra")
        code, out = self.run_cli(str(self.prompt), "--kind", "docs_text", "--dry-run")
        self.assertEqual((code, out["model"]), (0, "gpt-5.6-terra"))
        code, out = self.run_cli(str(self.prompt), "--kind", "extraction", "--dry-run")
        self.assertEqual((code, out["model"]), (0, "gpt-5.6-luna"))

    def test_code_kinds_need_a_code_trusted_model(self):
        code, out = self.run_cli(str(self.prompt), "--kind", "small_patch", "--dry-run")
        self.assertEqual((code, out["model"]), (0, "gpt-6.1-sol"))
        cfg = json.loads(self.routing.read_text(encoding="utf-8"))
        for key in cfg["models"]:
            cfg["models"][key]["code_trusted"] = key == "gpt-5.4-mini"
        routing = self.root / "routing.json"
        routing.write_text(json.dumps(cfg), encoding="utf-8")
        code, out = self.run_cli(str(self.prompt), "--kind", "small_patch", "--dry-run", routing=routing)
        self.assertEqual(code, fpc.EXIT_BUDGET)
        self.assertTrue(all(r.get("skipped") for r in out["route"]))
        cfg["models"]["gpt-6-sol"]["code_trusted"] = True
        routing.write_text(json.dumps(cfg), encoding="utf-8")
        code, out = self.run_cli(str(self.prompt), "--kind", "small_patch", "--dry-run", routing=routing)
        self.assertEqual((code, out["model"]), (0, "gpt-6-sol"))

    def test_hard_blocks_deprecated_and_snapshot_mapping(self):
        for model in ("gpt-5.5-pro", "o3-pro", "gpt-5.3-codex", "gpt-5.3-codex-2026-01-01", "gpt-4.5-preview"):
            with self.assertRaises(fpc.Refused) as caught:
                fpc.resolve_model(self.cfg, model)
            self.assertEqual(caught.exception.exit_code, fpc.EXIT_MODEL)
        self.assertEqual(fpc.resolve_model(self.cfg, "gpt-5.4-mini-2026-03-17"), "gpt-5.4-mini")
        self.assertEqual(fpc.classify_group(self.cfg, "gpt-5.5-2026-04-23"), "official_1M")
        self.assertEqual(fpc.classify_group(self.cfg, "gpt-4o-2024-05-13"), "official_1M")
        with self.assertRaises(fpc.Refused):
            fpc.resolve_model(self.cfg, "gpt-5.5-2025-01-01")
        code, out = self.run_cli(str(self.prompt), "--model", "gpt-5-nano", "--dry-run")
        self.assertEqual(code, fpc.EXIT_BUDGET)
        self.assertIn("deprecated", out["route"][0]["skipped"])


class GuardTests(RoutingBase):
    def test_unreadable_ledger_blocks_planning_and_reports_unknown(self):
        self.seed(model="gpt-5.4-mini", total_tokens=9_000_000)
        with patch.object(fpc, "open", side_effect=PermissionError):
            code, out = self.run_cli("--dry-run", "--kind", "docs_text")
            self.assertEqual((code, out.get("refused")), (fpc.EXIT_BUDGET, "BUDGET_UNAVAILABLE"))
            code, report = self.run_cli("--budget-only")
        self.assertEqual((code, report["error"]), (fpc.EXIT_BUDGET, "BUDGET_UNAVAILABLE"))
        for group in report["groups"].values():
            self.assertIsNone(group["used"])
            self.assertIsNone(group["billed_models_today"])

    def test_stale_lock_retries_back_off_and_time_out(self):
        held = fpc._Lock(self.root, wait_s=1)
        held.__enter__()
        self.addCleanup(held.__exit__)
        os.utime(held.path, (1, 1))
        waiter = fpc._Lock(self.root, wait_s=1, stale_s=0)
        with patch("time.monotonic", side_effect=[0, 0.5, 2]):
            with patch("time.sleep") as sleep, self.assertRaises(fpc.Refused) as ctx, waiter:
                self.fail("lock acquired")
        self.assertEqual(ctx.exception.code, "LEDGER_LOCK_BUSY")
        sleep.assert_called_once_with(0.1)

    def test_leftover_plan_lock_file_can_be_taken(self):
        lock = fpc._Lock(self.root, wait_s=1, stale_s=0)
        Path(lock.path).touch()
        os.utime(lock.path, (1, 1))
        with lock:
            self.assertTrue(Path(lock.path).exists())
            self.assertGreater(os.path.getmtime(lock.path), time.time() - 5)

    def test_windows_plan_lock_stamps_only_the_held_handle(self):
        lock = fpc._Lock(self.root)
        handle = 2**33 + 7
        crt = Mock()
        crt.get_osfhandle.return_value = handle
        kernel = Mock()
        with (
            patch.object(os, "name", "nt"),
            patch.object(os, "supports_fd", os.supports_fd - {os.utime}),
            patch.object(os, "utime", side_effect=TypeError("utime requires a path")),
            patch.dict("sys.modules", msvcrt=crt),
            patch.object(ctypes, "windll", create=True, kernel32=kernel),
        ):
            with lock:
                fd = lock.fd
            with self.assertRaises(OSError):
                os.fstat(fd)
        self.assertEqual(crt.get_osfhandle.call_count, 2)
        self.assertEqual(kernel.SetFileTime.call_count, 2)
        stamps = []
        for call in kernel.SetFileTime.call_args_list:
            target, _, _, modified = call.args
            self.assertEqual(target.value, handle)
            stamps.append(ctypes.cast(modified, ctypes.POINTER(ctypes.c_uint64)).contents.value)
        self.assertAlmostEqual((stamps[0] - stamps[1]) / 10_000_000, time.time(), delta=5)
        self.assertEqual(stamps[1], 116444736000000000)

    def test_plan_lock_closes_on_interrupted_entry(self):
        lock = fpc._Lock(self.root, wait_s=0)
        with patch.object(fpc, "_lock_matches_path", side_effect=KeyboardInterrupt) as check:
            with self.assertRaises(KeyboardInterrupt), lock:
                self.fail("lock acquired")
        with self.assertRaises(OSError):
            os.fstat(check.call_args.args[0])
        self.assertIsNone(lock.fd)
        with fpc._Lock(self.root, wait_s=0):
            pass

    def test_lock_stamp_failure_closes_and_refuses_before_post(self):
        for failure in ([OSError()], [None, OSError()]):
            with (
                self.subTest(stage="entry" if len(failure) == 1 else "exit"),
                patch.object(fpc, "_stamp_lock", side_effect=failure) as stamp,
                patch.object(fpc, "post") as post,
            ):
                code, out = self.run_cli(*self.real("--kind", "docs_text"))
                self.assertEqual((code, out["refused"]), (fpc.EXIT_USAGE, "INPUT_UNAVAILABLE"))
                post.assert_not_called()
                with self.assertRaises(OSError):
                    os.fstat(stamp.call_args.args[0])

    def test_replaced_plan_lock_does_not_admit_two_holders(self):
        holder = fpc._Lock(self.root, wait_s=1)
        holder.__enter__()
        self.addCleanup(holder.__exit__)

        def replace():
            try:
                os.remove(holder.path)
            except FileNotFoundError:
                pass
            Path(holder.path).touch()

        try:
            replace()
        except PermissionError as exc:
            if getattr(exc, "winerror", None) != 32:
                raise
            # Windows denies removal while the lock is open.
            with self.assertRaises(fpc.Refused) as caught, fpc._Lock(self.root, wait_s=0):
                self.fail("two holders")
            self.assertEqual(caught.exception.code, "LEDGER_LOCK_BUSY")
            return
        opened, resume = threading.Event(), threading.Event()
        held, waiter_b = [], fpc._Lock(self.root, wait_s=5)
        waiter_c = fpc._Lock(self.root, wait_s=1)
        real_open = os.open
        b_thread = []

        def opener(path, flags, mode=0o777):
            fd = real_open(path, flags, mode)
            if path == holder.path and b_thread and threading.current_thread() is b_thread[0]:
                opened.set()
                resume.wait(2)
            return fd

        def run_b():
            try:
                waiter_b.__enter__()
            except fpc.Refused:
                return
            held.append("B")
            waiter_b.__exit__(None, None, None)

        with patch.object(fpc.os, "open", side_effect=opener):
            thread = threading.Thread(target=run_b)
            b_thread.append(thread)
            thread.start()
            self.assertTrue(opened.wait(2))
            replace()
            waiter_c.__enter__()
            held.append("C")
            resume.set()
            thread.join(0.3)
            self.assertEqual(held, ["C"])
            waiter_c.__exit__(None, None, None)
            thread.join(2)

    def test_released_plan_lock_lets_an_old_excl_client_in_at_once(self):
        lock = fpc._Lock(self.root, wait_s=1)
        with lock:
            pass
        try:
            fd = os.open(lock.path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        except FileExistsError:
            self.assertGreater(time.time() - os.path.getmtime(lock.path), 120)
            os.remove(lock.path)
            fd = os.open(lock.path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        os.close(fd)

    def test_suspended_owner_keeps_the_plan_lock(self):
        machine = self.machine()
        req = {
            "est_in": 50,
            "max_out": 45,
            "kind": "docs_text",
            "model": None,
            "source": "code",
            "lane": "unit-test",
            "project": "agiw-suite",
            "prompt_sha256": "",
        }
        plan = fpc._plan_for_machine
        real_lock = fpc._Lock

        def short_lock(directory, wait_s=15.0, stale_s=120.0):
            return real_lock(directory, wait_s=0.2, stale_s=stale_s)

        def suspended(*args):
            answer = plan(*args)
            os.utime(real_lock(machine["receipts_dir"]).path, (1, 1))
            with patch.object(fpc, "_plan_for_machine", plan), self.assertRaises(fpc.Refused) as caught:
                fpc._reserve(*args)
            self.assertEqual(caught.exception.code, "LEDGER_LOCK_BUSY")
            return answer

        with patch.object(fpc, "_Lock", short_lock), patch.object(fpc, "_plan_for_machine", suspended):
            fpc._reserve(self.cfg, machine, req)
        used, _ = fpc.usage_today(self.cfg, machine)
        reserved = [row for row in self.ledger_rows() if row.get("kind") == "reservation"]
        self.assertEqual(len(reserved), 1)
        self.assertEqual(used[reserved[0]["group"]], reserved[0]["est_tokens"])

    def test_null_usage_does_not_retire_a_reservation_or_count_as_zero(self):
        self.seed(kind="reservation", reservation_id="r", model="gpt-5.4-mini", group="official_10M", est_tokens=95)
        used, _ = fpc.usage_today(self.cfg, self.machine())
        self.assertEqual(used["official_10M"], 95)
        self.seed(kind="usage", reservation_id="r", model="gpt-5.4-mini", group="official_10M", total_tokens=None)
        used, _ = fpc.usage_today(self.cfg, self.machine())
        self.assertEqual(used["official_10M"], 95)
        code, report = self.run_cli("--budget-only")
        self.assertEqual(code, 0)
        self.assertEqual(report["groups"]["official_10M"]["used"], 95)
        self.assertEqual(self.run_cli("--dry-run", "--kind", "docs_text")[0], 0)
        self.seed(kind="usage", reservation_id="r", model="gpt-5.4-mini", group="official_10M", total_tokens=40)
        used, _ = fpc.usage_today(self.cfg, self.machine())
        self.assertEqual(used["official_10M"], 40)

    def test_null_usage_without_a_reservation_is_unavailable(self):
        self.seed(kind="usage", reservation_id="missing", model="gpt-5.4-mini", group="official_10M", total_tokens=None)
        with self.assertRaises(fpc.Refused) as caught:
            fpc.usage_today(self.cfg, self.machine())
        self.assertEqual(caught.exception.code, "BUDGET_UNAVAILABLE")
        code, report = self.run_cli("--budget-only")
        self.assertEqual((code, report["error"]), (fpc.EXIT_BUDGET, "BUDGET_UNAVAILABLE"))
        self.assertIsNone(report["groups"]["official_10M"]["used"])

    def test_response_without_usage_charges_the_estimate_on_the_next_plan(self):
        payload = api_payload()
        payload.pop("usage")
        with self.opener(payload):
            code, out = self.run_cli(*self.real("--kind", "docs_text"))
        self.assertEqual(code, 0)
        reservation = [row for row in self.ledger_rows() if row.get("kind") == "reservation"][-1]
        usage = [row for row in self.ledger_rows() if row.get("kind") == "usage"][-1]
        self.assertEqual(usage["total_tokens"], reservation["est_tokens"])
        self.assertIsNone(usage["input_tokens"])
        self.assertIsNone(usage["output_tokens"])
        used, _ = fpc.usage_today(self.cfg, self.machine())
        self.assertEqual(used[reservation["group"]], reservation["est_tokens"])
        self.assertEqual(self.run_cli(str(self.prompt), "--kind", "docs_text", "--dry-run")[0], 0)
        self.assertEqual(out["usage"], {})

    def test_a_developer_billed_row_without_token_counts_still_counts_as_billed(self):
        path = self.root / "receipts" / fpc.LEDGER_NAME
        path.parent.mkdir(parents=True, exist_ok=True)
        row = {"utc_day": fpc.utc_day(), "group": "official_10M", "reservation_id": "r", "model": "gpt-5.4-mini"}
        rows = [
            dict(row, kind="reservation", est_tokens=100),
            dict(row, kind="usage", total_tokens=None, payer="developer"),
        ]
        path.write_text("".join(json.dumps(item) + "\n" for item in rows), encoding="utf-8")
        _, billed = fpc.usage_today(self.cfg, self.machine())
        self.assertEqual(billed.get("official_10M"), ["gpt-5.4-mini"])

    def test_secrets_in_billing_lists_are_dropped(self):
        billing = {"payer": "openai", "notes": ["lin_api_example", "kept"]}
        self.assertEqual(fpc._drop_secret(billing), {"payer": "openai", "notes": [None, "kept"]})

    def test_old_null_usage_row_does_not_block_today(self):
        path = self.root / "receipts" / fpc.LEDGER_NAME
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(
            json.dumps(
                {
                    "kind": "usage",
                    "utc_day": "2000-01-01",
                    "group": "official_10M",
                    "reservation_id": "old",
                    "model": "gpt-5.4-mini",
                    "total_tokens": None,
                }
            )
            + "\n",
            encoding="utf-8",
        )
        used, _ = fpc.usage_today(self.cfg, self.machine())
        self.assertEqual(used.get("official_10M", 0), 0)
        self.assertEqual(self.run_cli("--dry-run", "--kind", "docs_text")[0], 0)

    def test_append_retries_short_writes_and_separates_a_torn_line(self):
        path = self.root / fpc.LEDGER_NAME
        path.write_bytes(b'{"torn":')
        write = os.write
        with patch("os.write", side_effect=lambda fd, data: write(fd, data[:3])):
            fpc._append(path, {"tokens": 123})
        self.assertEqual(path.read_bytes(), b'{"torn":\n{"tokens": 123}\n')

    def test_append_rejects_no_progress(self):
        with patch("os.write", return_value=0), self.assertRaises(OSError):
            fpc._append(self.root / fpc.LEDGER_NAME, {"tokens": 123})

    def test_damaged_ledger_blocks_today_and_expires(self):
        path = self.root / "receipts" / fpc.LEDGER_NAME
        path.parent.mkdir()
        path.write_text("{broken", encoding="utf-8")
        code, out = self.run_cli("--dry-run", "--kind", "docs_text")
        self.assertEqual((code, out.get("refused")), (fpc.EXIT_BUDGET, "BUDGET_UNAVAILABLE"))
        os.utime(path, (1, 1))
        self.assertEqual(self.run_cli("--dry-run", "--kind", "docs_text")[0], 0)
        self.assertEqual(self.run_cli("--record", "gpt-5.4-mini", "9")[0], 0)
        used, _ = fpc.usage_today(self.cfg, self.machine())
        self.assertEqual(used["official_10M"], 9)
        with path.open("ab") as handle:
            handle.write(b"\xff\n")
        self.assertEqual(self.run_cli("--budget-only")[0], fpc.EXIT_BUDGET)

    def test_incomplete_response_keeps_text_and_charges_usage(self):
        response = api_payload(text="partial")
        response.update(status="incomplete", incomplete_details={"reason": "max_output_tokens"})
        with self.opener(response):
            code, out = self.run_cli(*self.real("--kind", "docs_text"))
        self.assertNotEqual(code, 0)
        self.assertEqual((out["status"], out["output_text"]), ("incomplete", "partial"))
        self.assertEqual(out["usage"], response["usage"])
        self.assertEqual(self.ledger_rows()[-1]["outcome"], "INCOMPLETE")
        used, _ = fpc.usage_today(self.cfg, self.machine())
        self.assertEqual(used[out["receipt"]["group"]], 120)
        response["billing"]["payer"] = "developer"
        with self.opener(response):
            code, out = self.run_cli(*self.real("--kind", "docs_text"))
        self.assertEqual((code, out["status"]), (fpc.EXIT_PAYER, "payer_refused"))

    def test_near_cap_fails_over_within_the_same_kind(self):
        allowed = int(9_000_000 * 0.6 * 0.95)
        self.seed(model="gpt-5.4-mini", group="official_10M", total_tokens=allowed - 100, response_id="r1")
        code, out = self.run_cli(str(self.prompt), "--kind", "docs_text", "--dry-run")
        self.assertEqual((code, out["model"]), (0, "gpt-5.6-sol"))
        self.assertIn("near cap", out["route"][0]["skipped"])

    def test_share_split_changes_allowance(self):
        self.write_machine("macpro")
        report = fpc._budget_report(self.cfg, self.machine())
        self.assertEqual(report["groups"]["official_1M"]["allowed"], int(800_000 * 0.15 * 0.95))

    def test_request_size_caps_reroute_to_a_model_with_evidence(self):
        self.prompt.write_text("x = 1\n" * 1200, encoding="utf-8")
        code, out = self.run_cli(str(self.prompt), "--kind", "docs_text", "--dry-run")
        self.assertEqual((code, out["model"]), (0, "gpt-5.4-mini"))
        self.assertIn("free request cap", out["route"][0]["skipped"])

    def test_run_cost_cap(self):
        cfg = json.loads(self.routing.read_text(encoding="utf-8"))
        cfg["models"]["gpt-5.6-terra"]["price_usd_per_1m"] = [2000.0, 2000.0]
        routing = self.root / "routing.json"
        routing.write_text(json.dumps(cfg), encoding="utf-8")
        code, out = self.run_cli(str(self.prompt), "--kind", "docs_text", "--dry-run", routing=routing)
        self.assertEqual((code, out["model"]), (0, "gpt-5.6-sol"))
        self.assertIn("run cap", out["route"][0]["skipped"])

    def test_exhausted_credit_fails_closed(self):
        body = io.BytesIO(json.dumps({"error": {"code": "insufficient_quota"}}).encode())
        err = urlerror.HTTPError(fpc.ENDPOINT, 429, "quota", {}, body)
        with self.opener(err):
            code, out = self.run_cli(*self.real("--kind", "docs_text"))
        self.assertEqual((code, out["refused"]), (fpc.EXIT_CREDIT, "CREDIT_EXHAUSTED"))
        with self.opener():
            code, out = self.run_cli(*self.real("--kind", "docs_text"))
        self.assertEqual(code, fpc.EXIT_CREDIT)
        self.assertEqual(len(self.calls), 1)

    def test_payer_developer_stops_disables_for_day_and_next_call_reroutes_in_kind(self):
        with self.opener(api_payload(payer="developer")):
            code, out = self.run_cli(*self.real("--kind", "docs_text"))
        self.assertEqual((code, out["status"]), (fpc.EXIT_PAYER, "payer_refused"))
        disabled = json.loads((self.root / "free-pool-disabled.json").read_text(encoding="utf-8"))
        self.assertEqual(disabled["gpt-5.6-terra"]["utc_day"], fpc.utc_day())
        credit = (self.root / "receipts" / fpc.CREDIT_LEDGER_NAME).read_text(encoding="utf-8")
        self.assertIn('"payer": "developer"', credit)
        code, out = self.run_cli(str(self.prompt), "--kind", "docs_text", "--dry-run")
        self.assertEqual((code, out["model"]), (0, "gpt-5.6-sol"))
        self.assertNotEqual(out["model"], "gpt-5.4-mini")

    def test_missing_payer_is_not_treated_as_free(self):
        payload = api_payload()
        payload.pop("billing")
        with self.opener(payload):
            code, _out = self.run_cli(*self.real("--kind", "docs_text"))
        self.assertEqual(code, fpc.EXIT_PAYER)

    def test_timeout_is_not_retried_and_counts_as_possibly_billed(self):
        with self.opener(socket.timeout("slow"), api_payload()):
            code, out = self.run_cli(*self.real("--kind", "docs_text"))
        self.assertEqual((code, out["refused"]), (fpc.EXIT_TIMEOUT, "CLIENT_TIMEOUT"))
        self.assertEqual(len(self.calls), 1)
        final = [r for r in self.ledger_rows() if r["kind"] == "usage"]
        self.assertTrue(final[-1]["possibly_billed"])
        self.assertGreater(final[-1]["total_tokens"], 0)

    def test_receipts_carry_source_lane_and_listed_snapshot(self):
        with self.opener(api_payload(model="gpt-5.6-terra")):
            code, out = self.run_cli(*self.real("--kind", "docs_text"))
        self.assertEqual(code, 0)
        self.assertEqual((out["receipt"]["source"], out["receipt"]["lane"]), ("code", "unit-test"))
        self.assertEqual(out["receipt"]["task_kind"], "docs_text")
        for row in self.ledger_rows():
            self.assertEqual((row["source"], row["lane"]), ("code", "unit-test"))
        with self.opener(api_payload(model="gpt-5.4-mini-2026-03-17")):
            self.run_cli(*self.real("--model", "gpt-5.4-mini"))
        self.assertEqual(self.calls[-1]["model"], "gpt-5.4-mini")
        self.assertFalse(self.calls[-1]["store"])
        self.assertNotIn("tools", self.calls[-1])

    def test_served_snapshot_must_be_the_listed_one(self):
        with self.opener(api_payload(model="gpt-5.4-mini-2027-01-01")):
            code, out = self.run_cli(*self.real("--model", "gpt-5.4-mini"))
        self.assertEqual(code, fpc.EXIT_PAYER)
        self.assertFalse(out["receipt"]["served_model_ok"])
        self.assertIn("gpt-5.4-mini", json.loads((self.root / "free-pool-disabled.json").read_text(encoding="utf-8")))

    def test_repo_flag_selects_a_project_and_unknown_repos_are_refused(self):
        with self.opener(api_payload()):
            code, out = self.run_cli(
                str(self.prompt),
                "--repo",
                "louiscalata/nisi",
                "--source",
                "claude-code",
                "--lane",
                "claude-free-pool",
                "--kind",
                "docs_text",
            )
        self.assertEqual((code, out["receipt"]["project"], out["receipt"]["lane"]), (0, "nisi", "claude-free-pool"))
        code, out = self.run_cli(
            str(self.prompt),
            "--repo",
            "someone/other",
            "--source",
            "claude-code",
            "--lane",
            "claude-free-pool",
            "--kind",
            "docs_text",
        )
        self.assertEqual((code, out["refused"]), (fpc.EXIT_GATE, "PROJECT_REFUSED"))

    def test_public_repo_flags_use_the_four_project_allow_list(self):
        with self.opener(api_payload(), api_payload()):
            code, out = self.run_cli(
                str(self.prompt),
                "--existing-public",
                "louiscalata/nisi",
                "--source",
                "code",
                "--lane",
                "unit-test",
                "--kind",
                "docs_text",
            )
            with self.subTest("canonical project"):
                self.assertEqual((code, out["receipt"]["project"]), (0, "nisi"))
            sent = len(self.calls)
            for flag in ("--existing-public", "--destined-public"):
                with self.subTest(flag=flag):
                    code, out = self.run_cli(
                        str(self.prompt),
                        flag,
                        "someone/other",
                        "--source",
                        "code",
                        "--lane",
                        "test",
                        "--kind",
                        "review",
                    )
                    self.assertEqual((code, out["refused"]), (fpc.EXIT_GATE, "PROJECT_REFUSED"))
            self.assertEqual(len(self.calls), sent)
            code, out = self.run_cli(
                str(self.prompt),
                "--destined-public",
                "jaryo",
                "--source",
                "code",
                "--lane",
                "unit-test",
                "--kind",
                "docs_text",
            )
            self.assertEqual((code, out["receipt"]["project"]), (0, "jaryo"))

    def test_overlapping_disables_keep_both_models_and_replace_failure_is_payer(self):
        path = self.root / "free-pool-disabled.json"
        path.write_text("{}\n", encoding="utf-8")
        machine = self.machine()
        target = machine["disabled_file"]
        entered = threading.Event()
        release = threading.Event()
        second_at_replace = threading.Event()
        errors = []
        real_replace = os.replace

        def watching_replace(src, dst):
            if dst == target:
                if not entered.is_set():
                    entered.set()
                    if not release.wait(5):
                        raise TimeoutError("release")
                else:
                    second_at_replace.set()
            return real_replace(src, dst)

        def disable(model):
            try:
                fpc.disable_for_day(machine, model, {"source": "code", "lane": "unit-test"})
            except Exception as exc:  # noqa: BLE001 - the test records a raced writer
                errors.append(exc)

        with patch("os.replace", side_effect=watching_replace):
            first = threading.Thread(target=disable, args=("gpt-5.6-terra",))
            second = threading.Thread(target=disable, args=("gpt-5.6-sol",))
            first.start()
            self.assertTrue(entered.wait(2))
            second.start()
            second_at_replace.wait(0.2)
            release.set()
            first.join(5)
            second.join(5)
        self.assertFalse(first.is_alive() or second.is_alive())
        with self.subTest("both models"):
            self.assertEqual(errors, [])
            saved = json.loads(path.read_text(encoding="utf-8"))
            self.assertEqual(set(saved), {"gpt-5.6-terra", "gpt-5.6-sol"})

        with self.subTest("replace failure"):
            with self.opener(api_payload(payer="developer")), patch("os.replace", side_effect=FileNotFoundError):
                code, out = self.run_cli(*self.real("--kind", "docs_text"))
            self.assertEqual((code, out.get("refused")), (fpc.EXIT_PAYER, "PAYER_REFUSED"))

    def test_shared_disabled_file_keeps_both_models(self):
        disabled = self.root / "shared-disabled.json"
        disabled.write_text("{}\n", encoding="utf-8")
        target = str(disabled)
        machines = [
            {"disabled_file": target, "receipts_dir": str(self.root / "receipts-a")},
            {"disabled_file": target, "receipts_dir": str(self.root / "receipts-b")},
        ]
        entered = threading.Event()
        release = threading.Event()
        second_at_replace = threading.Event()
        errors = []
        real_replace = os.replace

        def watching_replace(src, dst):
            if dst == target:
                if not entered.is_set():
                    entered.set()
                    if not release.wait(5):
                        raise TimeoutError("release")
                else:
                    second_at_replace.set()
            return real_replace(src, dst)

        def disable(machine, model):
            try:
                fpc.disable_for_day(machine, model, {"source": "code", "lane": "unit-test"})
            except Exception as exc:  # noqa: BLE001 - the test records a raced writer
                errors.append(exc)

        with patch("os.replace", side_effect=watching_replace):
            first = threading.Thread(target=disable, args=(machines[0], "gpt-5.6-terra"))
            second = threading.Thread(target=disable, args=(machines[1], "gpt-5.6-sol"))
            first.start()
            self.assertTrue(entered.wait(2))
            second.start()
            second_at_replace.wait(0.3)
            release.set()
            first.join(5)
            second.join(5)
        self.assertFalse(first.is_alive() or second.is_alive())
        self.assertEqual(errors, [])
        saved = json.loads(disabled.read_text(encoding="utf-8"))
        self.assertEqual(set(saved), {"gpt-5.6-terra", "gpt-5.6-sol"})

    def test_disable_lock_failure_is_payer_refusal(self):
        failures = {"cannot create": PermissionError("lock"), "still held": BlockingIOError("lock")}
        for name, error in failures.items():
            with self.subTest(name), self.opener(api_payload(payer="developer")):
                with patch.object(fpc, "_exclusive", side_effect=error):
                    code, out = self.run_cli(*self.real("--kind", "docs_text"))
                self.assertEqual((code, out.get("refused")), (fpc.EXIT_PAYER, "PAYER_REFUSED"))

    def test_unreadable_disabled_file_is_kept(self):
        machine = self.machine()
        path = Path(machine["disabled_file"])
        path.write_text('{"gpt-5.6-sol": {"utc_day": "2026-12-22"}}', encoding="utf-8")
        before = path.read_bytes()
        with patch("json.load", side_effect=PermissionError("unreadable")), self.assertRaises(fpc.Refused) as caught:
            fpc.disable_for_day(machine, "gpt-5.6-terra", {"source": "code", "lane": "unit-test"})
        self.assertEqual(caught.exception.code, "PAYER_REFUSED")
        self.assertEqual(path.read_bytes(), before)

    def test_exclusive_lock_times_out_and_is_released(self):
        path = str(self.root / "disabled.json")
        with fpc._exclusive(path):
            with self.assertRaises(OSError), fpc._exclusive(path, wait_s=0.1):
                self.fail("two holders")
        with fpc._exclusive(path, wait_s=0.1):
            pass

    def test_real_calls_need_source_and_lane(self):
        with self.opener():
            code, out = self.run_cli(str(self.prompt), "--project", "nisi", "--kind", "docs_text", "--source", "code")
        self.assertEqual((code, out["refused"]), (fpc.EXIT_USAGE, "TAGS_REQUIRED"))
        self.assertEqual(self.calls, [])

    def test_reservation_counts_until_finished(self):
        self.seed(kind="reservation", reservation_id="abc", model="gpt-6-luna", group="official_1M", est_tokens=500)
        used, _ = fpc.usage_today(self.cfg, self.machine())
        self.assertEqual(used["official_1M"], 500)
        self.seed(kind="usage", reservation_id="abc", model="gpt-6-luna", total_tokens=120, response_id="r9")
        used, _ = fpc.usage_today(self.cfg, self.machine())
        self.assertEqual(used["official_1M"], 120)

    def test_legacy_m5_ledger_rows_count(self):
        self.seed(model="gpt-6.2-sol", group="unlisted_6.2", tokens=900, response_id="old1", payer="openai")
        self.seed(model="gpt-6.2-sol", tokens=950, response_id="old1")
        other = self.root / "legacy.jsonl"
        other.write_text(json.dumps({"bucket": "gpt-6.2-astra", "total_tokens": 40, "entry_id": "e1"}) + "\n")
        self.write_machine("m5", extra_ledgers=[str(other)])
        with patch.object(fpc, "_row_day", side_effect=lambda row: fpc.utc_day()):
            used, _ = fpc.usage_today(self.cfg, self.machine())
        self.assertEqual(used["empirical_6.2"], 990)


class ShippedConfigTests(RoutingBase):
    def use_shipped(self, machine_id):
        self.write_machine(machine_id)
        return SHIPPED

    def test_only_the_10m_group_is_enabled_and_1m_is_disabled_with_the_note(self):
        cfg = fpc.load_routing(SHIPPED)
        note = "Billing status has not been verified."
        for name in ("official_1M", "empirical_6.2"):
            self.assertTrue(cfg["groups"][name]["disabled"])
            self.assertEqual(cfg["groups"][name]["disabled_reason"], note)
        for key, entry in cfg["models"].items():
            if entry.get("enabled"):
                self.assertEqual(entry["group"], "official_10M", key)
            if entry["group"] != "official_10M" and entry.get("doc_status") == "active":
                self.assertIn(note, entry["disabled_reason"], key)
        for order in cfg["routes"].values():
            for key in order:
                self.assertEqual(cfg["models"][key]["group"], "official_10M")

    def test_1m_and_empirical_models_are_refused_on_every_machine(self):
        for machine_id in ("m5", "pc", "macpro"):
            routing = self.use_shipped(machine_id)
            for model in ("gpt-5.5", "gpt-6.1-sol", "gpt-6-luna", "gpt-6.2-astra"):
                code, out = self.run_cli(
                    str(self.prompt), "--model", model, "--hard", "--no-reroute", "--dry-run", routing=routing
                )
                self.assertEqual(code, fpc.EXIT_BUDGET, (machine_id, model))
                self.assertIn("Billing status has not been verified.", out["route"][0]["skipped"])

    def test_large_change_is_local_lanes_only(self):
        code, out = self.run_cli(
            str(self.prompt), "--kind", "large_change", "--dry-run", routing=self.use_shipped("m5")
        )
        self.assertEqual((code, out["refused"]), (fpc.EXIT_BUDGET, "LOCAL_LANES_ONLY"))

    def test_models_need_a_probe_on_this_machine(self):
        cfg = fpc.load_routing(SHIPPED)
        routing = self.use_shipped("m5")
        code, out = self.run_cli(str(self.prompt), "--kind", "small_patch", "--dry-run", routing=routing)
        self.assertEqual((code, out["model"]), (0, "gpt-5.6-terra"))
        self.write_machine("lab-box")
        code, out = self.run_cli(str(self.prompt), "--kind", "docs_text", "--dry-run", routing=routing)
        self.assertEqual(code, fpc.EXIT_BUDGET)
        self.assertTrue(all("not yet probed" in r["skipped"] for r in out["route"]))
        self.assertNotIn("gpt-5.4-mini", cfg["routes"]["small_patch"])


class PoolTests(RoutingBase):
    def test_empirical_usage_counts_toward_the_1m_pool(self):
        self.seed(model="gpt-6.2-astra", group="empirical_6.2", total_tokens=700, response_id="a1", payer="openai")
        used, _ = fpc.usage_today(self.cfg, self.machine())
        self.assertEqual((used["empirical_6.2"], used["official_1M"]), (700, 700))

    def test_billed_1m_row_reroutes_the_kind_to_the_10m_group(self):
        self.seed(model="gpt-5.5", group="official_1M", total_tokens=136, response_id="b5", payer="developer")
        code, out = self.run_cli(str(self.prompt), "--kind", "review", "--dry-run")
        self.assertEqual((code, out["model"]), (0, "gpt-5.6-terra"))
        code, out = self.run_cli(str(self.prompt), "--model", "gpt-6.2-astra", "--hard", "--no-reroute", "--dry-run")
        self.assertEqual(code, fpc.EXIT_BUDGET)

    def test_shipped_day_block_applies_fleet_wide(self):
        cfg = json.loads(self.routing.read_text(encoding="utf-8"))
        cfg["groups"]["official_1M"]["blocked_utc_days"] = [fpc.utc_day()]
        routing = self.root / "blocked.json"
        routing.write_text(json.dumps(cfg), encoding="utf-8")
        code, out = self.run_cli(str(self.prompt), "--kind", "small_patch", "--dry-run", routing=routing)
        self.assertEqual((code, out["model"]), (0, "gpt-5.6-terra"))
        self.assertIn("blocked for", out["route"][0]["skipped"])


class EmpiricalTests(RoutingBase):
    def test_sol_is_off_and_astra_needs_hard(self):
        code, out = self.run_cli(str(self.prompt), "--model", "gpt-6.2-sol", "--no-reroute", "--dry-run")
        self.assertEqual(code, fpc.EXIT_BUDGET)
        code, out = self.run_cli(str(self.prompt), "--model", "gpt-6.2-astra", "--no-reroute", "--dry-run")
        self.assertEqual(code, fpc.EXIT_BUDGET)
        self.assertEqual(out["route"][0]["skipped"], "needs --hard")
        code, out = self.run_cli(str(self.prompt), "--model", "gpt-6.2-astra", "--hard", "--dry-run")
        self.assertEqual((code, out["model"]), (0, "gpt-6.2-astra"))

    def test_hard_does_not_bypass_size_caps(self):
        code, out = self.run_cli(
            str(self.prompt), "--model", "gpt-6.2-astra", "--hard", "--max-output", "1001", "--no-reroute", "--dry-run"
        )
        self.assertEqual(code, fpc.EXIT_BUDGET)
        self.assertIn("--max-output 1001", out["route"][0]["skipped"])
        self.prompt.write_text("y" * 6000, encoding="utf-8")
        code, out = self.run_cli(str(self.prompt), "--model", "gpt-6.2-astra", "--hard", "--no-reroute", "--dry-run")
        self.assertEqual(code, fpc.EXIT_BUDGET)
        self.assertIn("free request cap 2900", out["route"][0]["skipped"])

    def test_agiw_helper_sized_astra_session_is_refused(self):
        code, out = self.run_cli(
            "--precheck-only", "--model", "gpt-6.2-astra", "--hard", "--est-tokens", "25000", "--max-output", "16000"
        )
        self.assertEqual(code, fpc.EXIT_BUDGET)
        with self.assertRaises(SystemExit) as caught, redirect_stdout(io.StringIO()):
            fpc.check_model("gpt-6.2-astra", {})
        self.assertEqual(caught.exception.code, fpc.EXIT_MODEL)

    def test_billed_row_today_blocks_the_empirical_group(self):
        self.seed(model="gpt-6.2-sol", group="unlisted_6.2", tokens=3145, response_id="b1", payer="developer")
        code, out = self.run_cli(str(self.prompt), "--model", "gpt-6.2-astra", "--hard", "--no-reroute", "--dry-run")
        self.assertEqual(code, fpc.EXIT_BUDGET)
        self.assertIn("developer-billed", out["route"][0]["skipped"])


class GateTests(RoutingBase):
    def assert_gate(self, *args, text=None):
        if text is not None:
            self.prompt.write_text(text, encoding="utf-8")
        with self.opener():
            code, out = self.run_cli(*args)
        self.assertEqual(code, fpc.EXIT_GATE, out)
        self.assertEqual(self.calls, [])

    def test_refusals_never_reach_the_api(self):
        self.assert_gate(*self.real("--kind", "review"), text="see https://www." + "notion" + ".so/page-123")
        self.assert_gate(*self.real("--kind", "review"), text="key = sk-proj-abcdefghijklmnopqrstuvwxyz")
        self.assert_gate(*self.real("--kind", "review"), text="\n".join(["2026-11-19 10:00:00 INFO ok"] * 6))
        self.assert_gate(*self.real("--kind", "review", "--security"), text=SMALL)
        self.assert_gate(
            str(self.prompt), "--project", "nisi", "--source", "linear", "--lane", "t", "--kind", "review", text=SMALL
        )
        env_file = self.root / ".env"
        env_file.write_text("A=1", encoding="utf-8")
        self.assert_gate(str(env_file), "--project", "nisi", "--source", "code", "--lane", "t", "--kind", "review")

    def test_secret_receipt_metadata_is_refused_before_write_or_print(self):
        secret = "sk-proj-" + "A" * 24
        code, out = self.run_cli(*self.real("--kind", "docs_text", "--dry-run"))
        self.assertEqual(code, 0, out)
        self.assertEqual(out["precheck"], "pass")
        for flag in ("--source", "--lane"):
            with self.subTest(flag=flag):
                args = [
                    str(self.prompt),
                    "--project",
                    "agiw-suite",
                    "--source",
                    "code",
                    "--lane",
                    "unit-test",
                    "--kind",
                    "docs_text",
                    "--dry-run",
                ]
                args[args.index(flag) + 1] = secret
                code, out = self.run_cli(*args)
                self.assertEqual(code, fpc.EXIT_GATE, out)
                self.assertEqual(out["refused"], "SECRET_VALUE_REFUSED")
                self.assertNotIn(secret, json.dumps(out))
                self.assertEqual(self.ledger_rows(), [])
        with self.opener(api_payload()):
            code, out = self.run_cli(
                str(self.prompt),
                "--project",
                "agiw-suite",
                "--source",
                secret,
                "--lane",
                "unit-test",
                "--kind",
                "docs_text",
            )
        self.assertEqual(code, fpc.EXIT_GATE, out)
        self.assertEqual(self.calls, [])
        self.assertEqual(self.ledger_rows(), [])
        self.assertNotIn(secret, json.dumps(out))
        code, out = self.run_cli(*self.real("--kind", "docs_text", "--dry-run"))
        self.assertEqual((code, out["precheck"]), (0, "pass"))

    def test_key_loader_does_not_recurse_and_reads_env_file(self):
        env_path = self.root / "fp.env"
        env_path.write_text('export OPENAI_API_KEY="from-file-value"\n', encoding="utf-8")
        os.chmod(env_path, 0o600)
        with patch.dict(os.environ, {"CODEX_API_FREE_POOL_ENV": str(env_path)}, clear=True):
            self.assertEqual(fpc.load_api_key({}), "from-file-value")

    def test_windows_key_loader_discards_descriptor_and_uses_private_fallback(self):
        with (
            patch.dict(os.environ, {"OPENAI_FREE_POOL_KEY_FD": "77"}, clear=True),
            patch.object(os, "name", "nt"),
            patch.object(os, "read") as read,
            patch.object(os, "close") as close,
            patch.object(fpc, "_read_env_file", return_value=FAKE_KEY) as fallback,
        ):
            self.assertEqual(fpc.load_api_key({"key_env_file": "fixture"}), FAKE_KEY)
            self.assertNotIn("OPENAI_FREE_POOL_KEY_FD", os.environ)
        fallback.assert_called_once_with("fixture")
        read.assert_not_called()
        close.assert_not_called()

    @unittest.skipIf(os.name == "nt", "Windows does not inherit free-pool pipe descriptors")
    def test_key_loader_reads_inherited_descriptor_once_then_falls_back(self):
        env_path = self.root / "fixture"
        fallback = patch.object(
            fpc, "_read_private_key_file", return_value='OPENAI_FREE_POOL_API_KEY="from-file-value"'
        )
        fallback.start()
        self.addCleanup(fallback.stop)
        read_fd, write_fd = os.pipe()
        try:
            os.write(write_fd, FAKE_KEY.encode("utf-8"))
        finally:
            os.close(write_fd)
        try:
            with patch.dict(
                os.environ,
                {"CODEX_API_FREE_POOL_ENV": str(env_path), "OPENAI_FREE_POOL_KEY_FD": str(read_fd)},
                clear=True,
            ):
                self.assertEqual(fpc.load_api_key({}), FAKE_KEY)
                self.assertNotIn("OPENAI_FREE_POOL_KEY_FD", os.environ)
                with self.assertRaises(OSError):
                    os.fstat(read_fd)
        finally:
            try:
                os.close(read_fd)
            except OSError:
                pass
        empty_r, empty_w = os.pipe()
        os.close(empty_w)
        try:
            with patch.dict(
                os.environ,
                {"CODEX_API_FREE_POOL_ENV": str(env_path), "OPENAI_FREE_POOL_KEY_FD": str(empty_r)},
                clear=True,
            ):
                self.assertEqual(fpc.load_api_key({}), "from-file-value")
                self.assertNotIn("OPENAI_FREE_POOL_KEY_FD", os.environ)
        finally:
            try:
                os.close(empty_r)
            except OSError:
                pass
        with patch.dict(
            os.environ,
            {"CODEX_API_FREE_POOL_ENV": str(env_path), "OPENAI_FREE_POOL_KEY_FD": "999999"},
            clear=True,
        ):
            self.assertEqual(fpc.load_api_key({}), "from-file-value")
            self.assertNotIn("OPENAI_FREE_POOL_KEY_FD", os.environ)


PAID_KEY = "paid-fixture-key-value"
FREE_FILE_KEY = "free-file-fixture-key-value"


class PaidKeyTests(RoutingBase):
    def key_file(self, name, text, mode=0o600):
        path = self.root / name
        path.write_text(text, encoding="utf-8")
        os.chmod(path, mode)
        return path

    def missing(self):
        return str(self.root / "absent.env")

    def refused(self, env, machine=None):
        with patch.dict(os.environ, env, clear=True), self.assertRaises(fpc.Refused) as ctx:
            fpc.load_api_key(machine or {})
        self.assertNotIn(PAID_KEY, repr(ctx.exception.detail))
        self.assertNotIn(FREE_FILE_KEY, repr(ctx.exception.detail))
        return ctx.exception

    def loaded(self, env, machine=None):
        with patch.dict(os.environ, env, clear=True):
            return fpc.load_api_key(machine or {})

    def test_paid_key_alone_is_refused_loudly(self):
        exc = self.refused({"OPENAI_API_KEY": PAID_KEY, "CODEX_API_FREE_POOL_ENV": self.missing()})
        self.assertEqual((exc.code, exc.exit_code), ("PAID_KEY_REFUSED", fpc.EXIT_USAGE))

    def test_no_key_at_all_is_unavailable_not_paid(self):
        self.assertEqual(self.loaded({"CODEX_API_FREE_POOL_ENV": self.missing()}), "")

    def test_free_pool_env_key_wins_over_paid_key(self):
        env = {
            "OPENAI_API_KEY": PAID_KEY,
            "OPENAI_FREE_POOL_API_KEY": FAKE_KEY,
            "CODEX_API_FREE_POOL_ENV": self.missing(),
        }
        self.assertEqual(self.loaded(env), FAKE_KEY)

    def test_free_pool_file_wins_over_paid_key(self):
        for name in ("OPENAI_API_KEY", "OPENAI_FREE_POOL_API_KEY"):
            with self.subTest(name=name):
                path = self.key_file(f"{name}.env", f'export {name}="{FREE_FILE_KEY}"\n')
                env = {"OPENAI_API_KEY": PAID_KEY, "CODEX_API_FREE_POOL_ENV": str(path)}
                self.assertEqual(self.loaded(env), FREE_FILE_KEY)

    def test_machine_key_file_wins_over_paid_key(self):
        path = self.key_file("free.key", FREE_FILE_KEY + "\n")
        env = {"OPENAI_API_KEY": PAID_KEY, "CODEX_API_FREE_POOL_ENV": self.missing()}
        self.assertEqual(self.loaded(env, {"key_file": str(path)}), FREE_FILE_KEY)

    @unittest.skipIf(os.name == "nt", "POSIX permission bits")
    def test_key_file_readable_by_others_is_refused(self):
        for mode in (0o644, 0o640, 0o604, 0o660):
            with self.subTest(mode=oct(mode)):
                path = self.key_file(f"loose-{mode:o}.env", f'OPENAI_API_KEY="{FREE_FILE_KEY}"\n', mode)
                exc = self.refused({"OPENAI_API_KEY": PAID_KEY, "CODEX_API_FREE_POOL_ENV": str(path)})
                self.assertEqual((exc.code, exc.exit_code), ("KEY_FILE_REFUSED", fpc.EXIT_USAGE))
                self.assertIn("readable by other users", exc.detail["reason"])

    @unittest.skipIf(os.name == "nt", "POSIX symlinks")
    def test_key_file_symlink_and_directory_are_refused(self):
        target = self.key_file("target.env", f'OPENAI_API_KEY="{FREE_FILE_KEY}"\n')
        link = self.root / "link.env"
        link.symlink_to(target)
        folder = self.root / "folder.env"
        folder.mkdir()
        for path in (link, folder):
            with self.subTest(path=path.name):
                exc = self.refused({"CODEX_API_FREE_POOL_ENV": str(path)})
                self.assertEqual(exc.code, "KEY_FILE_REFUSED")

    def test_cli_with_only_the_paid_key_never_reaches_the_api(self):
        env = {"OPENAI_API_KEY": PAID_KEY, "CODEX_API_FREE_POOL_ENV": self.missing()}
        out = io.StringIO()
        argv = [
            *self.real("--kind", "review"),
            "--machine-config",
            str(self.machine_path),
            "--routing",
            str(self.routing),
        ]
        with patch.dict(os.environ, env, clear=True), self.opener(api_payload()), redirect_stdout(out):
            code = fpc.main(argv)
        self.assertEqual(code, fpc.EXIT_USAGE)
        self.assertEqual(self.calls, [])
        self.assertNotIn(PAID_KEY, out.getvalue())
        self.assertEqual(json.loads(out.getvalue().splitlines()[-1])["refused"], "PAID_KEY_REFUSED")
        self.assertEqual(self.ledger_rows()[-1]["outcome"], "PAID_KEY_REFUSED")

    def test_fuzz_key_sources_never_yield_the_paid_key(self):
        rng = random.Random(20261214)
        alphabet = string.ascii_letters + string.digits + "-_"
        for case in range(400):
            paid = "paid-" + "".join(rng.choice(alphabet) for _ in range(rng.randint(8, 40)))
            free = "free-" + "".join(rng.choice(alphabet) for _ in range(rng.randint(8, 40)))
            env = {"OPENAI_API_KEY": paid} if rng.random() < 0.8 else {}
            free_env = rng.random() < 0.3
            file_kind = rng.choice(("none", "private", "loose", "paid_only_name_other"))
            if free_env:
                env["OPENAI_FREE_POOL_API_KEY"] = rng.choice(("", " ", free))
            if file_kind == "none":
                env["CODEX_API_FREE_POOL_ENV"] = self.missing()
            else:
                name = rng.choice(("OPENAI_API_KEY", "OPENAI_FREE_POOL_API_KEY"))
                if file_kind == "paid_only_name_other":
                    name = "OTHER_KEY"
                mode = 0o644 if file_kind == "loose" and os.name != "nt" else 0o600
                path = self.key_file(f"fuzz-{case}.env", f"export {name}='{free}'\n", mode)
                env["CODEX_API_FREE_POOL_ENV"] = str(path)
            with self.subTest(case=case), patch.dict(os.environ, env, clear=True):
                try:
                    key = fpc.load_api_key({})
                except fpc.Refused as exc:
                    self.assertIn(exc.code, ("PAID_KEY_REFUSED", "KEY_FILE_REFUSED"))
                    self.assertNotIn(paid, repr(exc.detail))
                    continue
                self.assertNotEqual(key, paid)
                self.assertIn(key, ("", free))


class RedirectKeyTests(unittest.TestCase):
    def serve(self, handler_cls):
        server = HTTPServer(("127.0.0.1", 0), handler_cls)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(thread.join, 5)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        return server

    def test_redirect_is_refused_and_key_not_forwarded(self):
        seen = []

        class Target(BaseHTTPRequestHandler):
            def do_POST(self):
                seen.append(self.headers.get("Authorization"))
                self.send_response(200)
                self.end_headers()

            do_GET = do_POST  # noqa: N815

            def log_message(self, *_args):
                pass

        target = self.serve(Target)
        target_url = f"http://127.0.0.1:{target.server_address[1]}/stolen"

        class Origin(BaseHTTPRequestHandler):
            def do_POST(self):
                self.rfile.read(int(self.headers.get("Content-Length") or 0))
                self.send_response(302)
                self.send_header("Location", target_url)
                self.end_headers()

            def log_message(self, *_args):
                pass

        origin = self.serve(Origin)
        endpoint = f"http://127.0.0.1:{origin.server_address[1]}/v1/responses"
        env = {"OPENAI_FREE_POOL_API_KEY": FAKE_KEY}
        with patch.dict(os.environ, env, clear=False), patch.object(fpc, "ENDPOINT", endpoint):
            with self.assertRaises(fpc.Refused) as ctx:
                fpc.post({}, "gpt-5.6-terra", SMALL, 16, 5)
        self.assertEqual(ctx.exception.code, "API_ERROR")
        self.assertEqual(seen, [])


if __name__ == "__main__":
    unittest.main()
