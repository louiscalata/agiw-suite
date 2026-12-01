import json
import os
import socket
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor
from dataclasses import replace
from fractions import Fraction
from ipaddress import IPv4Address
from pathlib import Path
from threading import Barrier
from unittest.mock import MagicMock, Mock, call, patch

from agiw import machine_links as links

EXAMPLE = Path(__file__).resolve().parents[1] / "agiw" / "machine_links.example.json"


class MachineLinksTests(unittest.TestCase):
    def setUp(self):
        self.table = links.load_machine_links(EXAMPLE)
        self.pair = self.operational_pair(self.table["laptop", "mini"])
        self.gpu = self.operational_pair(self.table["mini", "gk"])
        self.doc = json.loads(EXAMPLE.read_text(encoding="utf-8"))
        self.records = self.doc["pairs"][0]["links"]
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.path = Path(folder.name) / "machine-links.json"

    def load_fixture(self):
        self.path.write_text(json.dumps(self.doc), encoding="utf-8")
        return self.operational_pair(links.load_machine_links(self.path)["laptop", "mini"])

    @staticmethod
    def operational_pair(pair):
        return replace(
            pair,
            links=tuple(
                replace(link, source_ip="192.168.1.1", target_ip=f"192.168.1.{index + 2}")
                if link.source_ip
                in {"192.0.2.1", "192.0.2.3", "198.51.100.1", "198.51.100.3", "203.0.113.1", "203.0.113.3"}
                else link
                for index, link in enumerate(pair.links)
            ),
        )

    def test_parallel_weights_and_source_bound_probes(self):
        operational = replace(
            self.pair,
            links=tuple(
                replace(link, source_ip="192.168.1.1", target_ip=f"192.168.1.{index + 2}")
                for index, link in enumerate(self.pair.links)
            ),
        )
        with patch.object(links.socket, "create_connection") as connect:
            health = links.check_health(operational, timeout=3)
        self.assertEqual(health, dict.fromkeys(links.LINK_KINDS, "up") | {"blocked": "blocked"})
        self.assertEqual(connect.call_count, 3)
        for link in operational.links:
            self.assertIn(
                call((link.target_ip, link.port), 3, source_address=(link.source_ip, 0)),
                connect.call_args_list,
            )

        streams = links.pick_streams(self.pair, health)
        self.assertEqual([stream.link.kind for stream in streams], list(links.LINK_KINDS))
        self.assertEqual([stream.weight for stream in streams], [Fraction(rate, 39266) for rate in (37687, 209, 1370)])

    def test_gpu_bulk_uses_ethernet_with_thunderbolt_on_standby(self):
        with patch.object(links, "open_stream") as connect:
            health = links.check_health(self.gpu)
        self.assertEqual(connect.call_count, 2)
        self.assertEqual(health, {"thunderbolt": "up", "ethernet": "up", "wifi": "missing"})
        self.assertEqual(self.gpu.target.role, "gpu-heavy")
        thunderbolt, ethernet = self.gpu.links
        self.assertTrue(thunderbolt.capped)
        self.assertEqual(thunderbolt.physical_mbps, 40000)
        self.assertEqual(links.pick_streams(self.gpu, health), (links.Stream(ethernet, Fraction(1)),))
        self.assertEqual(links.pick_streams(self.gpu, health, bulk=False)[0].weight, Fraction(37, 415))
        del self.doc["machines"][-1]["bulk_preference"]
        self.load_fixture()
        self.assertEqual(links.load_machine_links(self.path)["mini", "gk"].target.bulk_preference, "ethernet")

    def test_gpu_ethernet_send_failure_falls_back_to_thunderbolt(self):
        attempts = []

        def send(link, offset, data):
            attempts.append((link.kind, offset, bytes(data)))
            if link.kind == "ethernet":
                raise ConnectionResetError

        with patch.object(links, "open_stream"):
            report = links.transfer(self.gpu, b"job", send)

        self.assertEqual(attempts, [("ethernet", 0, b"job"), ("thunderbolt", 0, b"job")])
        self.assertEqual(report.health, {"thunderbolt": "up", "ethernet": "down", "wifi": "missing"})
        self.assertEqual(report.bytes_sent, 3)
        self.assertTrue(report.complete)

    def test_blocked_endpoints_and_labels_are_not_retained_or_probed(self):
        for field in ("source_ip", "target_ip"):
            for address in links.BLOCKED_ADDRESSES:
                with self.subTest(field=field, address=address):
                    self.records[1][field] = address
                    pair = self.load_fixture()
                    self.assertNotIn("ethernet", [link.kind for link in pair.links])
                    self.records[1][field] = getattr(self.pair.links[1], field)

        for label in ("Mini-KVM", "100baseTX", "100BASE-TX", "100 Mbps USB", "USB Ethernet (100 Mbps)"):
            with self.subTest(label=label):
                self.records[1]["labels"] = [label]
                self.records[2]["port"] = 49170
                self.records[2]["labels"] = ["KVM"]
                pair = self.load_fixture()
                with patch.object(links, "open_stream") as connect:
                    health = links.check_health(pair)
                connect.assert_called_once_with(pair.links[0], timeout=2.0)
                self.assertEqual(
                    health, {"thunderbolt": "up", "ethernet": "blocked", "wifi": "blocked", "blocked": "blocked"}
                )
                claimed_up = dict.fromkeys((*links.LINK_KINDS, "blocked"), "up")
                self.assertEqual([stream.link.kind for stream in links.pick_streams(pair, claimed_up)], ["thunderbolt"])

    def test_loader_accepts_both_thunderbolt_address_ranges(self):
        for prefix in (bytes([192, 168, 234]), bytes([169, 254, 76])):
            source, target = (str(IPv4Address(prefix + bytes([host]))) for host in (10, 11))
            with self.subTest(source=source):
                self.records[0].update(source_ip=source, target_ip=target)
                self.assertEqual(self.load_fixture().links[0].target_ip, target)

    def test_example_documentation_ranges_load(self):
        self.assertEqual(len(self.table), 2)
        sample = self.table["laptop", "mini"]
        self.assertEqual(sample.links[0].target_ip, "192.0.2.3")
        claimed_up = dict.fromkeys(links.LINK_KINDS, "up")
        self.assertEqual(links.pick_streams(sample, claimed_up), ())
        with patch.object(links.socket, "create_connection") as connect:
            self.assertEqual(
                links.check_health(sample),
                {"thunderbolt": "down", "ethernet": "down", "wifi": "down", "blocked": "blocked"},
            )
            with self.assertRaisesRegex(ValueError, "Documentation-only"):
                links.open_stream(sample.links[0])
        connect.assert_not_called()
        sender = Mock()
        report = links.transfer(sample, b"payload", sender)
        self.assertEqual(report.pending, (links.ByteRange(0, 7),))
        sender.assert_not_called()

    def test_user_table_documentation_range_loads_but_is_not_operational(self):
        custom = json.loads(json.dumps(self.doc))
        custom["pairs"][0]["links"][0]["source_ip"] = "192.0.2.10"
        self.path.write_text(json.dumps(custom), encoding="utf-8")
        pair = links.load_machine_links(self.path)["laptop", "mini"]
        with patch.object(links.socket, "create_connection") as connect:
            self.assertEqual(links.check_health(pair)["thunderbolt"], "down")
            self.assertEqual(links.pick_streams(pair, dict.fromkeys(links.LINK_KINDS, "up")), ())
        connect.assert_not_called()

    def test_documentation_addresses_are_rejected_on_either_endpoint(self):
        base = replace(self.pair.links[0], source_ip="192.168.1.1", target_ip="192.168.1.2")
        for field, address in (
            ("source_ip", "192.0.2.10"),
            ("target_ip", "198.51.100.10"),
            ("source_ip", "203.0.113.10"),
        ):
            link = replace(base, **{field: address})
            with self.subTest(field=field, address=address), patch.object(links.socket, "create_connection") as connect:
                with self.assertRaisesRegex(ValueError, "Documentation-only"):
                    links.open_stream(link)
                self.assertEqual(links.check_health(replace(self.pair, links=(link,)))[link.kind], "down")
                connect.assert_not_called()

    def test_health_rejects_malformed_direct_link_values(self):
        malformed = replace(self.pair.links[0], target_ip="not-an-ip")
        pair = replace(self.pair, links=(malformed,))
        with patch.object(links.socket, "create_connection") as connect:
            self.assertEqual(links.check_health(pair)["thunderbolt"], "down")
            self.assertEqual(links.pick_streams(pair, {"thunderbolt": "up"}), ())
        connect.assert_not_called()
        malformed_example = replace(self.table["laptop", "mini"].links[0], target_ip="not-an-ip")
        pair = replace(self.table["laptop", "mini"], links=(malformed_example,))
        with patch.object(links.socket, "create_connection") as connect:
            self.assertEqual(links.check_health(pair)["thunderbolt"], "down")
        connect.assert_not_called()

    def test_transfer_redistributes_after_non_oserror_callback_failure(self):
        attempts = []
        readonly = []

        def send(link, offset, data):
            attempts.append((link.kind, offset, bytes(data)))
            readonly.append(data.readonly)
            if link.kind == "ethernet":
                raise RuntimeError("callback failed")

        with patch.object(links, "open_stream"):
            report = links.transfer(self.gpu, b"job", send, send_timeout=0.1)
        self.assertTrue(report.complete)
        self.assertEqual(report.bytes_sent, 3)
        self.assertEqual(attempts, [("ethernet", 0, b"job"), ("thunderbolt", 0, b"job")])
        self.assertEqual(readonly, [True, True])

    def test_transfer_bounds_hung_callback_and_redistributes(self):
        from threading import Event

        hung = Event()
        finished = Event()
        attempts = []

        def send(link, offset, data):
            attempts.append(link.kind)
            if link.kind == "ethernet":
                try:
                    hung.wait()
                finally:
                    finished.set()

        with patch.object(links, "open_stream"):
            report = links.transfer(self.gpu, b"job", send, send_timeout=0.02)
        self.assertTrue(report.complete)
        self.assertEqual(report.bytes_sent, 3)
        self.assertEqual(attempts, ["ethernet", "thunderbolt"])
        hung.set()
        self.assertTrue(finished.wait(1))

    def test_callback_return_after_deadline_does_not_acknowledge_range(self):
        from threading import Event

        release = Event()
        finished = Event()
        single_link = replace(self.gpu, links=(self.gpu.links[1],))

        def send(link, offset, data):
            try:
                release.wait()
            finally:
                finished.set()

        with patch.object(links, "open_stream"):
            try:
                report = links.transfer(single_link, b"job", send, send_timeout=0.02)
                self.assertFalse(report.complete)
                self.assertEqual(report.pending, (links.ByteRange(0, 3),))
                release.set()
                self.assertTrue(finished.wait(1))
                self.assertFalse(report.complete)
                self.assertEqual(report.pending, (links.ByteRange(0, 3),))
            finally:
                release.set()
                finished.wait(1)

    def test_timed_out_callback_can_complete_late_with_idempotent_offset(self):
        from threading import Event

        release = Event()
        finished = Event()
        receiver = {}
        attempts = []

        def send(link, offset, data):
            if link.kind == "ethernet":
                release.wait()
                try:
                    receiver[offset] = bytes(data)
                    attempts.append((link.kind, offset))
                finally:
                    finished.set()
            else:
                receiver[offset] = bytes(data)
                attempts.append((link.kind, offset))

        with patch.object(links, "open_stream"):
            try:
                report = links.transfer(self.gpu, b"job", send, send_timeout=0.02)
                self.assertTrue(report.complete)
                self.assertEqual(receiver, {0: b"job"})
                release.set()
                self.assertTrue(finished.wait(1))
                self.assertCountEqual(attempts, [("ethernet", 0), ("thunderbolt", 0)])
                self.assertEqual(receiver, {0: b"job"})
            finally:
                release.set()
                finished.wait(1)

    def test_late_partial_failure_cannot_corrupt_acknowledged_retry(self):
        from threading import Event

        release = Event()
        finished = Event()
        receiver = bytearray()

        def send(link, offset, data):
            if link.kind == "ethernet":
                release.wait()
                try:
                    receiver[offset : offset + 1] = bytes(data[:1])
                    raise RuntimeError("late partial failure")
                finally:
                    finished.set()
            receiver[offset : offset + len(data)] = bytes(data)

        with patch.object(links, "open_stream"):
            try:
                report = links.transfer(self.gpu, b"job", send, send_timeout=0.02)
                self.assertTrue(report.complete)
                self.assertEqual(bytes(receiver), b"job")
                release.set()
                self.assertTrue(finished.wait(1))
                self.assertEqual(bytes(receiver), b"job")
            finally:
                release.set()
                finished.wait(1)

    def test_transfer_limits_detached_callbacks_to_one_per_link_kind(self):
        from threading import Event, Lock

        release = Event()
        finished = Event()
        guard = Lock()
        attempts = []
        remaining = len(self.pair.links)

        def send(link, offset, data):
            nonlocal remaining
            with guard:
                attempts.append(link.kind)
            try:
                release.wait()
            finally:
                with guard:
                    remaining -= 1
                    if not remaining:
                        finished.set()

        with patch.object(links, "open_stream"):
            report = links.transfer(self.pair, b"payload", send, send_timeout=0.02)
        self.assertFalse(report.complete)
        self.assertEqual(sum(item.size for item in report.pending), 7)
        self.assertCountEqual(attempts, ["thunderbolt", "ethernet", "wifi"])
        release.set()
        self.assertTrue(finished.wait(1))

    def test_transfer_caps_callback_workers_across_concurrent_calls(self):
        from threading import Event, Lock

        release = Event()
        finished = Event()
        guard = Lock()
        attempts = []
        remaining = links.MAX_CALLBACK_THREADS

        def send(link, offset, data):
            nonlocal remaining
            with guard:
                attempts.append(link.kind)
            try:
                release.wait()
            finally:
                with guard:
                    remaining -= 1
                    if not remaining:
                        finished.set()

        with patch.object(links, "open_stream"):
            for _ in range(links.MAX_CALLBACK_THREADS // len(links.LINK_KINDS)):
                report = links.transfer(self.pair, b"payload", send, send_timeout=0.02)
                self.assertFalse(report.complete)
            self.assertEqual(len(attempts), links.MAX_CALLBACK_THREADS)
            report = links.transfer(self.pair, b"payload", send, send_timeout=0.02)
            self.assertFalse(report.complete)
            self.assertEqual(len(attempts), links.MAX_CALLBACK_THREADS)
        release.set()
        self.assertTrue(finished.wait(1))

    def test_transfer_does_not_retry_ranges_already_acknowledged_by_a_link(self):
        ethernet_retries = 0
        attempts = []

        def send(link, offset, data):
            nonlocal ethernet_retries
            attempts.append((link.kind, offset, len(data)))
            if link.kind != "ethernet":
                raise OSError("link failed")
            ethernet_retries += 1
            if ethernet_retries == 3:
                raise RuntimeError("later range failed")

        with patch.object(links, "open_stream"):
            report = links.transfer(self.pair, b"x" * 120, send, send_timeout=0.1)
        self.assertEqual(ethernet_retries, 3)
        ethernet_attempts = [item for item in attempts if item[0] == "ethernet"]
        self.assertEqual(report.bytes_sent, sum(size for _, _, size in ethernet_attempts[:-1]))
        self.assertEqual(report.pending, (links.ByteRange(ethernet_attempts[-1][1], ethernet_attempts[-1][2]),))

    def test_transfer_rejects_invalid_send_timeout(self):
        for timeout in (0, -1, float("inf"), float("nan"), None, "1", True, object(), 10**1000):
            with self.subTest(timeout=timeout), patch.object(links, "check_health") as check:
                with self.assertRaisesRegex(ValueError, "positive and finite"):
                    links.transfer(self.gpu, b"job", Mock(), send_timeout=timeout)
                check.assert_not_called()
        with patch.object(links, "check_health") as check:
            with self.assertRaisesRegex(TypeError, "immutable bytes"):
                links.transfer(self.gpu, bytearray(b"job"), Mock())
            check.assert_not_called()
        with patch.object(links, "open_stream"):
            report = links.transfer(self.gpu, b"job", Mock(), send_timeout=links.threading.TIMEOUT_MAX)
        self.assertTrue(report.complete)

    def test_transfer_propagates_process_control_exceptions(self):
        with patch.object(links, "open_stream"):
            with self.assertRaises(KeyboardInterrupt):
                links.transfer(self.gpu, b"job", Mock(side_effect=KeyboardInterrupt), send_timeout=0.1)

    def test_transfer_reports_process_control_exception_from_late_callback(self):
        from threading import Event

        release = Event()
        reported = Event()
        finished = Event()
        hook = Mock(side_effect=lambda _args: reported.set())
        attempts = []

        def send(link, offset, data):
            if link.kind == "ethernet":
                release.wait()
                try:
                    raise KeyboardInterrupt
                finally:
                    finished.set()
            attempts.append(link.kind)

        with (
            patch.object(links, "open_stream"),
            patch.object(links.threading, "excepthook", side_effect=hook),
        ):
            try:
                report = links.transfer(self.gpu, b"job", send, send_timeout=0.02)
                self.assertTrue(report.complete)
                release.set()
                self.assertTrue(reported.wait(1))
                self.assertTrue(finished.wait(1))
                hook.assert_called_once()
                args = hook.call_args.args[0]
                self.assertIsInstance(args, links.threading.ExceptHookArgs)
                self.assertIs(args.exc_type, KeyboardInterrupt)
                self.assertEqual(args.thread.name, "agiw-link-send")
            finally:
                release.set()
                finished.wait(1)

    def test_loader_rejects_invalid_unblocked_links(self):
        for field, value in (
            ("target_ip", "machine.example"),
            ("target_ip", "192.0.2.1:49170"),
            ("target_ip", "0.0.0.0"),
            ("source_ip", "224.0.0.3"),
            ("port", True),
            ("port", 0),
            ("port", 65536),
            ("measured_mbps", float("inf")),
            ("measured_mbps", float("nan")),
            ("measured_mbps", True),
            ("measured_mbps", 0),
            ("measured_mbps", -1),
            ("private_note", "never part of the schema"),
        ):
            with self.subTest(field=field, value=value):
                original = self.records[0].copy()
                self.records[0][field] = value
                with self.assertRaises(ValueError) as error:
                    self.load_fixture()
                self.assertNotIn("machine.example", str(error.exception))
                self.records[0] = original

    def test_blocked_records_still_validate_supplied_fields(self):
        for field, value in (("port", True), ("capped", "yes"), ("physical_mbps", float("nan"))):
            with self.subTest(field=field):
                original = self.records[0].copy()
                self.records[0]["labels"] = ["Mini-KVM"]
                self.records[0][field] = value
                with self.assertRaises(ValueError):
                    self.load_fixture()
                self.records[0] = original

    def test_open_stream_rejects_direct_known_blocked_addresses(self):
        for field in ("source_ip", "target_ip"):
            for address in links.BLOCKED_ADDRESSES:
                with (
                    self.subTest(field=field, address=address),
                    patch.object(links.socket, "create_connection") as connect,
                ):
                    link = replace(self.pair.links[0], **{field: address})
                    with self.assertRaisesRegex(ValueError, "Blocked machine link"):
                        links.open_stream(link)
                    connect.assert_not_called()

    def test_every_reserved_port_is_refused_before_socket_creation(self):
        for port in (1234, 8080, 8081, 11434, 11435, 4173, 8765, 1235, 1236, 1237, 8767, 18080, 18888):
            with self.subTest(port=port), patch.object(links.socket, "create_connection") as connect:
                self.records[0]["port"] = port
                operational_link = replace(self.pair.links[0], source_ip="192.168.1.1", target_ip="192.168.1.2")
                with self.assertRaisesRegex(ValueError, "reserved"):
                    self.load_fixture()
                with self.assertRaisesRegex(ValueError, "reserved"):
                    links.open_stream(replace(operational_link, port=port))
                connect.assert_not_called()

    def test_loader_rejects_duplicate_pair_and_json_key(self):
        self.doc["pairs"].append(self.doc["pairs"][0])
        with self.assertRaisesRegex(ValueError, "Duplicate machine pair"):
            self.load_fixture()
        self.path.write_text('{"version":1,"version":1,"machines":[],"pairs":[]}', encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "Duplicate machine links field"):
            links.load_machine_links(self.path)

    def test_loader_honors_local_environment_override(self):
        with patch.dict(os.environ, {"AGIW_MACHINE_LINKS": str(EXAMPLE)}):
            self.assertEqual(links.load_machine_links(), self.table)

    def test_failed_probe_reports_down_and_missing_link(self):
        def connect(link, *, timeout):
            if link.kind == "thunderbolt":
                raise TimeoutError
            return MagicMock()

        received = []
        with patch.object(links, "open_stream", side_effect=connect):
            report = links.transfer(self.gpu, b"job", lambda link, offset, data: received.append(link.kind))
        self.assertEqual(report.health, {"thunderbolt": "down", "ethernet": "up", "wifi": "missing"})
        self.assertTrue(report.complete)
        self.assertEqual(received, ["ethernet"])

    def test_health_rejects_invalid_probe_timeout_before_probing(self):
        for timeout in (0, -1, float("inf"), float("nan"), None, "1", object(), 10**1000):
            with self.subTest(timeout=timeout), patch.object(links, "open_stream") as open_stream:
                with self.assertRaisesRegex(ValueError, "Link timeout must be positive and finite"):
                    links.check_health(self.pair, timeout=timeout)
                open_stream.assert_not_called()

    def test_parallel_transfer_redistributes_only_the_failed_range(self):
        payload = b"a" * 37687 + b"b" * 209 + b"c" * 1370
        first_round = Barrier(3, timeout=5)
        received = []
        attempts = []

        def send(link, offset, data):
            attempts.append((link.kind, offset, len(data)))
            if (offset, len(data)) in {(0, 37687), (37687, 209), (37896, 1370)}:
                first_round.wait()
            if link.kind == "ethernet":
                raise ConnectionResetError
            received.append((offset, bytes(data)))

        with patch.object(links, "open_stream"):
            report = links.transfer(self.pair, payload, send)

        self.assertTrue(report.complete)
        self.assertEqual(report.bytes_sent, len(payload))
        self.assertEqual(report.health["ethernet"], "down")
        self.assertEqual(b"".join(data for _, data in sorted(received)), payload)
        self.assertEqual(len(attempts), 5)
        self.assertIn(("thunderbolt", 37687, 202), attempts)
        self.assertIn(("wifi", 37889, 7), attempts)

    def test_exhausted_links_return_unacknowledged_ranges(self):
        def send(link, offset, data):
            if link.kind != "wifi":
                raise TimeoutError

        with patch.object(links, "open_stream"):
            report = links.transfer(self.pair, b"x" * 39266, send)
        # Wi-Fi accepts its own range and both retried ranges.
        self.assertEqual(report.bytes_sent, 39266)
        self.assertTrue(report.complete)
        self.assertEqual(report.health, {"thunderbolt": "down", "ethernet": "down", "wifi": "up", "blocked": "blocked"})

        with patch.object(links, "open_stream"):
            report = links.transfer(self.pair, b"x", Mock(side_effect=TimeoutError))
        self.assertEqual(report.health, dict.fromkeys(links.LINK_KINDS, "down") | {"blocked": "blocked"})
        self.assertEqual(report.bytes_sent, 0)
        self.assertEqual(report.pending, (links.ByteRange(0, 1),))
        self.assertFalse(report.complete)

    def test_two_concurrent_loopback_streams(self):
        with socket.socket() as listener:
            try:
                listener.bind(("127.0.0.1", 0))
            except PermissionError:
                self.skipTest("Local permission denied for ephemeral loopback TCP bind")
            listener.listen(4)
            listener.settimeout(5)
            port = listener.getsockname()[1]
            paths = tuple(
                replace(link, source_ip="127.0.0.1", target_ip="127.0.0.1", port=port, measured_mbps=1)
                for link in self.pair.links[:2]
            )
            pair = replace(self.pair, links=paths)
            ready = Barrier(2, timeout=5)

            def receive():
                received = []
                for _ in range(4):
                    conn, _ = listener.accept()
                    with conn, conn.makefile("rb") as stream:
                        conn.settimeout(5)
                        data = stream.read()
                        if data:
                            received.append((data[0], data[1:]))
                            conn.sendall(b"\x01")
                return sorted(received)

            def send(link, offset, data):
                with links.open_stream(link) as stream:
                    ready.wait()
                    stream.sendall(bytes([offset]))
                    stream.sendall(data)
                    stream.shutdown(socket.SHUT_WR)
                    if stream.recv(1) != b"\x01":
                        raise ConnectionError

            with ThreadPoolExecutor(max_workers=1) as pool:
                server = pool.submit(receive)
                report = links.transfer(pair, b"abcdef", send)
                self.assertEqual(server.result(), [(0, b"abc"), (3, b"def")])

        self.assertTrue(report.complete)
        self.assertEqual(report.bytes_sent, 6)
        self.assertEqual(
            report.health, {"thunderbolt": "up", "ethernet": "up", "wifi": "missing", "blocked": "blocked"}
        )
