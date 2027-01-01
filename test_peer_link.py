import contextlib
import errno
import hmac
import io
import json
import os
import secrets
import socket
import stat
import sys
import tempfile
import time
import unittest
import urllib.error
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from unittest import mock

import peer_link as pl


_registry_scope = pl.threading.local()
_TEST_REGISTRY_PARENT = r"Software\AGIW-test"


def _install_registry_guard(registry):
    """Keep this test process out of the real AGIW key, including relative opens."""
    if getattr(registry, "_agiw_peer_test_guard", False):
        return
    paths = {}
    roots = {
        getattr(registry, name)
        for name in (
            "HKEY_CLASSES_ROOT",
            "HKEY_CURRENT_USER",
            "HKEY_LOCAL_MACHINE",
            "HKEY_USERS",
            "HKEY_CURRENT_CONFIG",
            "HKEY_PERFORMANCE_DATA",
        )
    }

    def path_for(key):
        handle = int(key)
        if handle == registry.HKEY_CURRENT_USER:
            return ""
        if handle in roots:
            return None
        if handle not in paths:
            raise AssertionError("Registry handle was opened outside the test guard")
        return paths[handle]

    def checked_path(key, sub_key=""):
        parent = path_for(key)
        if parent is None:
            return None
        path = "\\".join(part for part in (parent + "\\" + (sub_key or "")).split("\\") if part)
        normalized = path.casefold()
        if normalized == "software\\agiw" or normalized.startswith("software\\agiw\\"):
            raise AssertionError("Tests must never access HKCU\\Software\\AGIW")
        return path

    def wrap_path(original, opens=False):
        def guarded(key, sub_key, *args, **kwargs):
            path = checked_path(key, sub_key)
            # Check the requested path first: a restored production key must still be refused.
            test_path = getattr(_registry_scope, "test_path", None)
            node_path = getattr(_registry_scope, "node_path", None)
            if (
                path is not None
                and test_path is not None
                and node_path is not None
                and path.casefold() == test_path.casefold()
            ):
                key, sub_key, path = registry.HKEY_CURRENT_USER, node_path, node_path
            answer = original(key, sub_key, *args, **kwargs)
            if opens:
                paths[int(answer)] = path
            return answer

        return guarded

    for name in ("OpenKey", "OpenKeyEx", "CreateKey", "CreateKeyEx"):
        setattr(registry, name, wrap_path(getattr(registry, name), opens=True))
    for name in ("DeleteKey", "DeleteKeyEx", "QueryValue", "SetValue"):
        setattr(registry, name, wrap_path(getattr(registry, name)))
    registry._agiw_peer_test_guard = True


if os.name == "nt":
    import winreg as _test_winreg

    _install_registry_guard(_test_winreg)  # Intentionally stays installed until this process exits.


def tearDownModule():
    if os.name != "nt":
        return
    try:
        with _test_winreg.OpenKey(_test_winreg.HKEY_CURRENT_USER, _TEST_REGISTRY_PARENT) as parent:
            children, values, _ = _test_winreg.QueryInfoKey(parent)
        # DeleteKey also deletes values. Other test runs may still own data below this parent.
        if children == 0 and values == 0:
            _test_winreg.DeleteKey(_test_winreg.HKEY_CURRENT_USER, _TEST_REGISTRY_PARENT)
    except FileNotFoundError:
        pass


class PeerLinkCase(unittest.TestCase):
    """Native Windows tests own a temporary registry namespace and all their workers."""

    def run(self, result=None):
        method = getattr(self, self._testMethodName)
        if (
            os.name != "nt"
            or getattr(self.__class__, "__unittest_skip__", False)
            or getattr(method, "__unittest_skip__", False)
        ):
            return super().run(result)
        self.registry_path = _TEST_REGISTRY_PARENT + "\\" + pl.uuidlib.uuid4().hex
        self._test_threads, self._test_links = [], []
        self._node_registry_paths = {}
        self._registry_lock = pl.threading.Lock()
        self._registry_paths = [self.registry_path]
        self._registry_context = contextlib.ExitStack()
        self._registry_context.enter_context(mock.patch.object(pl, "_GENERATIONS", self.registry_path))
        real_thread_start, real_link_start = pl.threading.Thread.start, pl.PeerLink.start

        def thread_start(thread, *args, **kwargs):
            self._test_threads.append(thread)
            return real_thread_start(thread, *args, **kwargs)

        def link_start(link):
            self._test_links.append(link)
            return real_link_start(link)

        self._registry_context.enter_context(mock.patch.object(pl.threading.Thread, "start", thread_start))
        self._registry_context.enter_context(mock.patch.object(pl.PeerLink, "start", link_start))

        def store_method(original):
            def routed(store, *args, **kwargs):
                with self.registry_for_directory(store.dir.parent):
                    return original(store, *args, **kwargs)

            return routed

        for method_name in ("load", "pin", "remove"):
            original = getattr(pl.TrustStore, method_name)
            self._registry_context.enter_context(mock.patch.object(pl.TrustStore, method_name, store_method(original)))
        real_restrict = pl._win_restrict_dir

        def restrict_directory(directory, info):
            with self.registry_for_directory(directory):
                return real_restrict(directory, info)

        self._registry_context.enter_context(mock.patch.object(pl, "_win_restrict_dir", restrict_directory))
        self.addCleanup(self._finish_registry)
        return super().run(result)

    def register_node_directory(self, directory):
        """Each emulated host has its own account's real native generation namespace."""
        directory = os.path.normcase(os.path.abspath(directory))
        with self._registry_lock:
            if directory not in self._node_registry_paths:
                namespace = _TEST_REGISTRY_PARENT + "\\" + pl.uuidlib.uuid4().hex
                self._node_registry_paths[directory] = namespace
                self._registry_paths.append(namespace)
            return self._node_registry_paths[directory]

    @contextlib.contextmanager
    def registry_for_directory(self, directory):
        # Nested test cases have their own wrappers; an outer case must not replace their scope.
        if pl._GENERATIONS != self.registry_path:
            yield
            return
        directory = os.path.normcase(os.path.abspath(directory))
        with self._registry_lock:
            namespace = next(
                (
                    self._node_registry_paths[root]
                    for root in sorted(self._node_registry_paths, key=len, reverse=True)
                    if directory == root or directory.startswith(root + os.sep)
                ),
                None,
            )
        # Routing is thread-local. Leave the backend's locking observable to the security tests.
        previous = (getattr(_registry_scope, "test_path", None), getattr(_registry_scope, "node_path", None))
        _registry_scope.test_path, _registry_scope.node_path = self.registry_path, namespace
        try:
            yield
        finally:
            _registry_scope.test_path, _registry_scope.node_path = previous

    def _finish_registry(self):
        for link in self._test_links:
            if not link._stop.is_set():
                link.stop()
        deadline = time.monotonic() + 15
        # Threads may start request or polling workers while their parent is being joined.
        for thread in self._test_threads:
            if thread.is_alive():
                thread.join(max(0, deadline - time.monotonic()))
        alive = [thread.name for thread in self._test_threads if thread.is_alive()]
        if alive:
            # Keep the isolated namespace active rather than expose late workers to a different key.
            raise AssertionError("Peer test workers did not stop: " + ", ".join(alive))
        try:
            for namespace in self._registry_paths:
                try:
                    _test_winreg.DeleteKey(_test_winreg.HKEY_CURRENT_USER, namespace)
                except FileNotFoundError:
                    pass
        finally:
            self._registry_context.close()


@unittest.skipUnless(os.name == "nt", "native Windows registry isolation")
class RegistryIsolation(PeerLinkCase):
    def test_module_cleanup_removes_parent_after_test_namespaces_are_gone(self):
        child = self.registry_path + "\\active-child"
        with (
            mock.patch(__name__ + "._TEST_REGISTRY_PARENT", self.registry_path),
            mock.patch.object(pl, "_GENERATIONS", child),
        ):
            try:
                pl._gen_set(PEER, "a" * 32)
                tearDownModule()
                self.assertEqual(pl._gen_get(PEER), "a" * 32, "an active namespace must be preserved")
                _test_winreg.DeleteKey(_test_winreg.HKEY_CURRENT_USER, child)
                tearDownModule()
                with self.assertRaises(FileNotFoundError):
                    _test_winreg.OpenKey(_test_winreg.HKEY_CURRENT_USER, self.registry_path)
            finally:
                try:
                    _test_winreg.DeleteKey(_test_winreg.HKEY_CURRENT_USER, child)
                except FileNotFoundError:
                    pass

    def test_module_cleanup_preserves_parent_values(self):
        sentinel = pl.uuidlib.uuid4().hex
        with (
            mock.patch(__name__ + "._TEST_REGISTRY_PARENT", self.registry_path),
            _test_winreg.CreateKeyEx(
                _test_winreg.HKEY_CURRENT_USER,
                self.registry_path,
                0,
                _test_winreg.KEY_SET_VALUE | _test_winreg.KEY_QUERY_VALUE,
            ) as parent,
        ):
            _test_winreg.SetValueEx(parent, sentinel, 0, _test_winreg.REG_SZ, "another test's data")
            try:
                tearDownModule()
                self.assertEqual(
                    _test_winreg.QueryValueEx(parent, sentinel), ("another test's data", _test_winreg.REG_SZ)
                )
            finally:
                _test_winreg.DeleteValue(parent, sentinel)

    def test_routing_does_not_hide_missing_backend_locks(self):
        observed = []

        def unlocked_backend(*args, **kwargs):
            observed.append(pl._token_lock._is_owned())

        class UnlockedBackendCase(PeerLinkCase):
            def test_backend(child):
                with tempfile.TemporaryDirectory() as directory:
                    state = Path(directory)
                    child.register_node_directory(state)
                    store = pl.TrustStore(state)
                    store.load()
                    store.pin(PEER, "peer", "windows", b"k" * 32)
                    store.remove(PEER)
                    pl._win_restrict_dir(state, None)

        with contextlib.ExitStack() as patches:
            for method in ("load", "pin", "remove"):
                patches.enter_context(mock.patch.object(pl.TrustStore, method, unlocked_backend))
            patches.enter_context(mock.patch.object(pl, "_win_restrict_dir", unlocked_backend))
            result = unittest.TestResult()
            UnlockedBackendCase("test_backend").run(result)
        self.assertTrue(result.wasSuccessful(), result.errors + result.failures)
        self.assertEqual(observed, [False] * 4, "routing must not supply a missing backend lock")

    def test_registered_nodes_keep_independent_native_generations_for_the_same_peer(self):
        with tempfile.TemporaryDirectory() as temporary:
            first, second = (Path(temporary) / name for name in ("first", "second"))
            namespaces = [self.register_node_directory(directory) for directory in (first, second)]
            self.assertEqual(len(set(namespaces)), 2)
            self.assertNotIn(self.registry_path, namespaces)
            first_store, second_store = pl.TrustStore(first), pl.TrustStore(second)
            first_store.pin(PEER, "peer", "windows", b"a" * 32)
            second_store.pin(PEER, "peer", "windows", b"b" * 32)
            first_loaded = pl.TrustStore(first).load()
            self.assertIn(PEER, first_loaded, "another emulated host must not supersede this pairing")
            self.assertEqual(first_loaded[PEER]["key"], b"a" * 32)
            self.assertEqual(pl.TrustStore(second).load()[PEER]["key"], b"b" * 32)
            with self.registry_for_directory(first):
                first_generation = pl._gen_get(f"{pl.load_identity(first)}:{PEER}")
            with self.registry_for_directory(second):
                second_generation = pl._gen_get(f"{pl.load_identity(second)}:{PEER}")
            self.assertNotEqual(first_generation, second_generation)
            self.assertIsNone(pl._gen_get(PEER), "unregistered direct reads stay in the per-test key")
            self.assertTrue(first_store.remove(PEER))
            self.assertEqual(pl.TrustStore(first).load(), {})
            self.assertEqual(pl.TrustStore(second).load()[PEER]["key"], b"b" * 32)
            self.assertEqual(pl._GENERATIONS, self.registry_path)

    def test_real_generation_roundtrip_uses_only_this_test_key(self):
        self.assertEqual(pl._GENERATIONS, self.registry_path)
        self.assertTrue(self.registry_path.startswith("Software\\AGIW-test\\"))
        self.assertIsNone(pl._gen_get(PEER))
        pl._gen_set(PEER, "a" * 32)
        self.assertEqual(pl._gen_get(PEER), "a" * 32)
        pl._gen_delete(PEER)
        self.assertIsNone(pl._gen_get(PEER))
        pl._gen_set(PEER, "b" * 32)
        pl._gen_revoke_all()
        self.assertIsNone(pl._gen_get(PEER))

    def test_guard_refuses_real_agiw_paths_before_any_access(self):
        for path in ("Software\\AGIW", "software\\agiw\\PeerLink\\TrustGenerations"):
            for operation in (_test_winreg.OpenKey, _test_winreg.CreateKeyEx, _test_winreg.DeleteKey):
                with self.subTest(path=path, operation=operation):
                    with self.assertRaisesRegex(AssertionError, "never access HKCU"):
                        operation(_test_winreg.HKEY_CURRENT_USER, path)
        with _test_winreg.OpenKey(_test_winreg.HKEY_CURRENT_USER, "Software") as software:
            with self.assertRaisesRegex(AssertionError, "never access HKCU"):
                _test_winreg.OpenKey(software, "AGIW\\PeerLink\\TrustGenerations")
        with mock.patch.object(pl, "_GENERATIONS", "Software\\AGIW\\PeerLink\\TrustGenerations"):
            for operation in (
                lambda: pl._gen_get(PEER),
                lambda: pl._gen_set(PEER, "a" * 32),
                lambda: pl._gen_delete(PEER),
                pl._gen_revoke_all,
            ):
                with self.assertRaisesRegex(AssertionError, "never access HKCU"):
                    operation()

    def test_cleanup_joins_late_workers_and_deletes_each_unique_key(self):
        paths, workers, writes, errors = [], [], [], []

        class WorkerCase(PeerLinkCase):
            def test_late_write(child):
                paths.append(child.registry_path)
                release = pl.threading.Event()

                def worker():
                    try:
                        if not release.wait(5):
                            raise AssertionError("Test cleanup never released the worker")
                        writes.append(pl._GENERATIONS)
                        pl._gen_set(PEER, "c" * 32)
                    except BaseException as exc:
                        errors.append(exc)

                thread = pl.threading.Thread(target=worker, name="registry-isolation-worker")
                workers.append(thread)
                thread.start()
                child.addCleanup(release.set)

        for _ in range(2):
            result = unittest.TestResult()
            WorkerCase("test_late_write").run(result)
            self.assertTrue(result.wasSuccessful(), result.errors + result.failures)
            self.assertEqual(pl._GENERATIONS, self.registry_path)
            with self.assertRaises(FileNotFoundError):
                _test_winreg.OpenKey(_test_winreg.HKEY_CURRENT_USER, paths[-1])
        self.assertEqual(len(set(paths)), 2)
        self.assertNotIn(self.registry_path, paths)
        self.assertEqual(writes, paths)
        self.assertEqual(errors, [])
        self.assertTrue(all(not thread.is_alive() for thread in workers))

    def test_skipped_case_installs_no_namespace_or_worker_hooks(self):
        @unittest.skip("fixture regression")
        class SkippedCase(PeerLinkCase):
            def test_skipped(child):
                raise AssertionError("Skipped method must not run")

        class MethodSkippedCase(PeerLinkCase):
            @unittest.skip("fixture regression")
            def test_skipped(child):
                raise AssertionError("Skipped method must not run")

        thread_start, link_start = pl.threading.Thread.start, pl.PeerLink.start
        for child in (SkippedCase("test_skipped"), MethodSkippedCase("test_skipped")):
            result = unittest.TestResult()
            child.run(result)
            self.assertEqual(len(result.skipped), 1)
            self.assertFalse(hasattr(child, "registry_path"))
            self.assertEqual(pl._GENERATIONS, self.registry_path)
            self.assertIs(pl.threading.Thread.start, thread_start)
            self.assertIs(pl.PeerLink.start, link_start)


def status(host, state="loaded"):
    return {
        "schemaVersion": 1,
        "host": host,
        "observedAt": pl._iso(time.time()),
        "models": [{"id": "gpt-oss-20b", "host": host, "loadedState": state}],
    }


ME = "S-1-5-21-1111111111-2222222222-3333333333-1001"
OTHER = "S-1-5-21-1111111111-2222222222-3333333333-1002"
EVERYONE = "S-1-1-0"
SYSTEM32 = "C:\\Windows\\System32"
ICACLS = "C:\\Windows\\System32\\icacls.exe"
PEER = "88888888-8888-4888-8888-888888888888"
PEER_RECORD_PLAIN = {"nodeUuid": PEER, "name": "pc", "host": "windows", "linkKey": "ab" * 32, "pinnedAt": 1}
PEER_RECORD = json.dumps(PEER_RECORD_PLAIN)  # replaced by a sealed record in WindowsSecurity, below


ACCOUNT_KEY = b"this windows account's dpapi master key"
FAKE_REGISTRY: dict = {}  # stands in for HKCU\\Software\\AGIW\\PeerLink\\TrustGenerations


def fake_protect(data, entropy, key=ACCOUNT_KEY):
    """Stands in for CryptProtectData: only the same account (key) and purpose (entropy) can open it."""
    return b"BLOB" + pl.hmac.new(key, entropy + b"\0" + data, pl.hashlib.sha256).digest()[:16] + data


def fake_unprotect(blob, entropy, key=ACCOUNT_KEY):
    data = blob[20:]
    if blob[:4] != b"BLOB" or not pl.hmac.compare_digest(
        blob[4:20], pl.hmac.new(key, entropy + b"\0" + data, pl.hashlib.sha256).digest()[:16]
    ):
        raise pl.LooseSecret("not sealed by this account")
    return data


def sealed(value, purpose, key=ACCOUNT_KEY):
    return pl.SEAL_PREFIX + pl.base64.b64encode(fake_protect(value.encode(), purpose.encode(), key)).decode()


def unsealed(text, purpose="agiw-peer control-token"):
    assert text.startswith(pl.SEAL_PREFIX), "Windows secrets are stored sealed"
    return fake_unprotect(pl.base64.b64decode(text[len(pl.SEAL_PREFIX) :]), purpose.encode()).decode()


@contextlib.contextmanager
def as_windows(security, me=ME):
    """Run the Windows branches on any OS. `security` stands in for _win_owner_and_allow_sids (the only
    ctypes call that reads a security descriptor); icacls is mocked and returned for inspection. Each
    entry starts with nothing tightened, like a fresh process. Build every Path before entering: pathlib
    refuses to construct one while os.name says 'nt'."""
    with (
        mock.patch.object(pl.os, "name", "nt"),
        mock.patch.object(pl.sys, "platform", "win32"),
        mock.patch.object(pl, "_win_current_sid", return_value=me),
        mock.patch.object(pl, "_win_owner_and_allow_sids", security),
        mock.patch.object(pl, "_win_system_dir", return_value=SYSTEM32),
        mock.patch.object(pl, "_win_tightened", set()),
        mock.patch.object(pl, "_win_protect", fake_protect),
        mock.patch.object(pl, "_gen_get", FAKE_REGISTRY.get),
        mock.patch.object(pl, "_gen_set", FAKE_REGISTRY.__setitem__),
        mock.patch.object(pl, "_gen_delete", lambda node: FAKE_REGISTRY.pop(node, None)),
        mock.patch.dict(sys.modules, {"winreg": WindowsSecurity.fake_winreg(FAKE_REGISTRY)[0]}),
        mock.patch.object(pl, "_win_unprotect", fake_unprotect),
        mock.patch.object(pl.subprocess, "run", return_value=mock.Mock(returncode=0)) as run,
    ):
        yield run


class Node:
    """A real link on loopback with its own state directory."""

    def __init__(self, case, host, name, provider=None, clock=None):
        self.dir = Path(tempfile.mkdtemp())
        if os.name == "nt" and hasattr(case, "registry_path"):
            case.register_node_directory(self.dir)  # Before identity/control-token folder validation.
        kw = {"clock": clock} if clock else {}
        self.link = pl.PeerLink(
            self.dir,
            host,
            name,
            provider or (lambda: status(host)),
            status_port=0,
            beacon_port=0,
            bind="127.0.0.1",
            broadcast=(),
            allow_loopback=True,
            **kw,
        ).start()
        case.addCleanup(self.link.stop)

    def hello_to(self, other):
        other.link.handle_datagram(
            pl.make_hello(self.link.node, self.link.host, self.link.name, self.link.status_port, time.time()),
            "127.0.0.1",
        )

    def control(self, method, path, body=None):
        status, doc = pl.control_request(self.dir, self.link.status_port, method, path, body)
        if status != 200:
            raise urllib.error.HTTPError(path, status, str(doc), None, None)
        return doc


def pair(case, a, b):
    a.hello_to(b)
    b.hello_to(a)
    pin = a.link.invite(b.link.name)["pin"]
    b.link.accept(a.link.name, pin)
    return pin


class Spake2(PeerLinkCase):
    A = {"node": "11111111-1111-4111-8111-111111111111", "name": "mac", "host": "mac"}
    B = {"node": "22222222-2222-4222-8222-222222222222", "name": "pc", "host": "windows"}

    def run_pair(self, pin_a, pin_b, invite_a="i" * 32, invite_b="i" * 32):
        inviter = pl.Spake("inviter", pin_a, self.A, self.B, invite_a)
        joiner = pl.Spake("joiner", pin_b, self.A, self.B, invite_b)
        return inviter.finish(pl._hex(joiner.public)), joiner.finish(pl._hex(inviter.public))

    def test_same_pin_agrees_on_link_key_and_confirmations(self):
        a, b = self.run_pair("402199", "402199")
        self.assertEqual(a, b)
        self.assertEqual(len(a["link"]), 32)

    def test_wrong_pin_or_other_invite_disagrees(self):
        for args in (("402199", "402198"), ("402199", "402199", "i" * 32, "j" * 32)):
            a, b = self.run_pair(*args)
            self.assertNotEqual(a["link"], b["link"])
            self.assertNotEqual(a["inviterConfirm"], b["inviterConfirm"])

    def test_fresh_randomness_each_run(self):
        self.assertNotEqual(self.run_pair("123456", "123456")[0]["link"], self.run_pair("123456", "123456")[0]["link"])

    def test_generators_are_in_the_subgroup_and_distinct(self):
        for value in (pl.G, pl.M, pl.N):
            self.assertTrue(pl._in_group(value))
        self.assertEqual(len({pl.G, pl.M, pl.N}), 3)

    def test_rejects_identity_small_order_and_out_of_range_elements(self):
        joiner = pl.Spake("joiner", "000000", self.A, self.B, "i" * 32)
        non_residue = next(v for v in range(2, 50) if pow(v, pl.Q, pl.P) != 1)
        for bad in (1, 0, pl.P - 1, pl.P, pl.P + 4, non_residue):
            with self.assertRaises(ValueError):
                joiner.finish(format(bad % (1 << 2048), "0512x"))
        for bad in ("zz", "0" * 511, 7, None):
            with self.assertRaises(ValueError):
                joiner.finish(bad)


class Hello(PeerLinkCase):
    def test_valid_hello_and_junk(self):
        node = "33333333-3333-4333-8333-333333333333"
        self.assertEqual(pl.read_hello(pl.make_hello(node, "windows", "pc", 8768, 1.0))["name"], "pc")
        for data in (
            b"\xff",
            b"[]",
            b"{}",
            b"x" * 2000,
            pl.make_hello("not-a-uuid", "windows", "pc", 8768, 1.0),
            pl.make_hello(node, "toaster", "pc", 8768, 1.0),
            pl.make_hello(node, "windows", "pc", 80, 1.0),
            pl.make_hello(node, "windows", "bad\x1bname", 8768, 1.0),
        ):
            self.assertIsNone(pl.read_hello(data), data[:50])

    def test_only_private_lan_sources(self):
        for ok in ("10.99.0.71", "192.168.1.5", "172.16.0.9", "169.254.3.4", "fe80::1%en0", "::ffff:10.99.0.5"):
            self.assertTrue(pl.lan_source(ok), ok)
        for bad in ("8.8.8.8", "127.0.0.1", "224.0.0.1", "0.0.0.0", "nonsense", "2001:4860::8888"):
            self.assertFalse(pl.lan_source(bad), bad)


class Pairing(PeerLinkCase):
    def setUp(self):
        self.mac = Node(self, "mac", "example-mac")
        self.pc = Node(self, "windows", "winpc01")

    def test_discovered_machine_is_available_not_trusted(self):
        self.pc.hello_to(self.mac)
        row = self.mac.link.snapshot()["peers"][0]
        self.assertEqual((row["state"], row["paired"], row["name"]), ("available", False, "winpc01"))
        self.mac.link.poll_once()
        self.assertIsNone(self.mac.link.snapshot()["peers"][0]["status"])

    def test_pin_pairing_then_auto_connect_both_ways(self):
        pair(self, self.mac, self.pc)
        for me, other in ((self.mac, self.pc), (self.pc, self.mac)):
            me.link.poll_once()
            row = me.link.snapshot()["peers"][0]
            self.assertEqual((row["state"], row["paired"], row["error"]), ("connected", True, None), me.link.name)
            self.assertEqual(row["status"]["host"], other.link.host)
        files = list((self.mac.dir / "trusted").glob("*.json"))
        self.assertEqual([f.stem for f in files], [self.pc.link.node])
        if os.name != "nt":
            self.assertEqual(files[0].stat().st_mode & 0o777, 0o600)
        self.assertEqual(
            pl.TrustStore(self.mac.dir).load()[self.pc.link.node]["key"],
            pl.TrustStore(self.pc.dir).load()[self.mac.link.node]["key"],
        )

    def test_inviter_shows_pin_and_joiner_sees_waiting_invite(self):
        self.pc.hello_to(self.mac)
        self.mac.hello_to(self.pc)
        result = self.mac.link.invite("winpc01")
        self.assertRegex(result["pin"], r"^\d{6}$")
        self.assertTrue(self.pc.link.snapshot()["peers"][0]["inviteWaiting"])

    def test_failed_joiner_save_retires_the_confirmed_invite(self):
        self.pc.hello_to(self.mac)
        self.mac.hello_to(self.pc)
        pin = self.mac.link.invite("winpc01")["pin"]
        with mock.patch.object(self.pc.link.store, "pin", side_effect=OSError(errno.ENOSPC, "disk full")):
            with self.assertRaises(OSError) as error:
                self.pc.link.accept("example-mac", pin)
        self.assertEqual(error.exception.errno, errno.ENOSPC)
        self.assertIn(self.pc.link.node, self.mac.link.trusted())
        self.assertEqual(self.pc.link.trusted(), {})
        self.assertFalse(self.pc.link.snapshot()["peers"][0]["inviteWaiting"])
        with self.assertRaises(LookupError):
            self.pc.link.accept("example-mac", pin)

    def test_wrong_pin_pins_nothing_and_three_failures_end_the_invite(self):
        self.pc.hello_to(self.mac)
        self.mac.hello_to(self.pc)
        pin = self.mac.link.invite("winpc01")["pin"]
        wrong = f"{(int(pin) + 1) % 1000000:06d}"
        for _ in range(3):
            with self.assertRaises(PermissionError):
                self.pc.link.accept("", wrong)
        with self.assertRaises(ConnectionError):
            self.pc.link.accept("", pin)  # the right PIN, too late: the invite is gone
        self.assertEqual(self.mac.link.trusted(), {})
        self.assertEqual(self.pc.link.trusted(), {})

    def test_pin_from_another_invite_is_useless(self):
        self.pc.hello_to(self.mac)
        self.mac.hello_to(self.pc)
        old = self.mac.link.invite("winpc01")["pin"]
        new = self.mac.link.invite("winpc01")["pin"]
        if old != new:
            with self.assertRaises((PermissionError, ConnectionError)):
                self.pc.link.accept("", old)

    def test_expired_invite_cannot_be_used(self):
        clock = [time.time()]
        mac = Node(self, "mac", "clocked-mac", clock=lambda: clock[0])
        self.pc.hello_to(mac)
        mac.hello_to(self.pc)
        pin = mac.link.invite("winpc01")["pin"]
        clock[0] += pl.INVITE_TTL + 1
        with self.assertRaises(ConnectionError):
            self.pc.link.accept("clocked-mac", pin)

    def test_unpair_cuts_status_access_on_the_other_side(self):
        pair(self, self.mac, self.pc)
        self.mac.link.poll_once()
        self.assertEqual(self.mac.link.snapshot()["peers"][0]["state"], "connected")
        self.pc.link.unpair("example-mac")
        self.mac.link.poll_once()
        row = self.mac.link.snapshot()["peers"][0]
        self.assertNotEqual(row["state"], "connected")
        self.assertIsNone(row["status"])
        self.assertIn("403", row["error"])

    def test_repair_with_a_different_key_is_refused_until_unpaired(self):
        pair(self, self.mac, self.pc)
        with self.assertRaises(ValueError):
            self.mac.link.invite("winpc01")
        with self.assertRaises(PermissionError):
            self.mac.link.store.pin(self.pc.link.node, "x", "windows", b"\x00" * 32)


class StatusRoute(PeerLinkCase):
    def setUp(self):
        self.mac = Node(self, "mac", "example-mac")
        self.pc = Node(self, "windows", "winpc01")
        pair(self, self.mac, self.pc)
        self.key = self.mac.link.trusted()[self.pc.link.node]["key"]

    def fetch(self, key=None, me=None, peer=None):
        return pl.fetch_status(
            key or self.key,
            me or self.mac.link.node,
            "127.0.0.1",
            self.pc.link.status_port,
            peer or self.pc.link.node,
            "windows",
            time.time(),
        )

    def test_paired_fetch_works(self):
        self.assertEqual(self.fetch()["host"], "windows")

    def test_unknown_requester_wrong_key_and_impostor_reply(self):
        with self.assertRaises(ConnectionError):
            self.fetch(me="44444444-4444-4444-8444-444444444444")
        with self.assertRaises(ConnectionError):
            self.fetch(key=b"\x01" * 32)
        # The request signature names the target machine, so asking the wrong one is refused outright.
        with self.assertRaises(ConnectionError):
            self.fetch(peer="55555555-5555-4555-8555-555555555555")

    def test_unsigned_wrong_route_and_methods(self):
        base = f"http://127.0.0.1:{self.pc.link.status_port}"
        for path, code in ((pl.PREFIX + "/status", 403), ("/", 404), ("/api/snapshot", 404), ("/control/peers", 404)):
            with self.assertRaises(urllib.error.HTTPError) as caught:
                urllib.request.urlopen(base + path, timeout=2)
            self.assertEqual(caught.exception.code, code, path)
        with self.assertRaises(urllib.error.HTTPError) as caught:
            urllib.request.urlopen(urllib.request.Request(base + pl.PREFIX + "/status", method="PUT"), timeout=2)
        self.assertEqual(caught.exception.code, 405)

    def test_request_replay_is_refused(self):
        sent = {}
        real = pl.http.client.HTTPConnection.request

        def capture(conn, method, url, body=None, headers=None, **kw):
            sent.update(headers)
            return real(conn, method, url, body=body, headers=headers, **kw)

        with mock.patch.object(pl.http.client.HTTPConnection, "request", capture):
            self.fetch()
        sent.pop("Connection", None)
        replay = urllib.request.Request(f"http://127.0.0.1:{self.pc.link.status_port}{pl.PREFIX}/status", headers=sent)
        with self.assertRaises(urllib.error.HTTPError) as caught:
            urllib.request.urlopen(replay, timeout=2)
        self.assertEqual(caught.exception.code, 403)

    def test_provider_failure_is_an_error_not_stale_data(self):
        self.mac.link.poll_once()
        self.assertEqual(self.mac.link.snapshot()["peers"][0]["state"], "connected")
        self.pc.link.status_provider = lambda: (_ for _ in ()).throw(OSError("lanes down"))
        self.mac.link.poll_once()
        row = self.mac.link.snapshot()["peers"][0]
        self.assertNotEqual(row["state"], "connected")
        self.assertIn("503", row["error"])
        self.assertIsNone(row["status"])


class Spoofing(PeerLinkCase):
    def setUp(self):
        self.mac = Node(self, "mac", "example-mac")
        self.pc = Node(self, "windows", "winpc01")
        pair(self, self.mac, self.pc)
        self.mac.link.poll_once()

    def test_spoofed_hello_cannot_rename_or_move_a_paired_peer(self):
        fake = pl.make_hello(self.pc.link.node, "mac", "evil", 9999, time.time())
        self.mac.link.handle_datagram(fake, "10.9.9.9")
        self.mac.link.poll_once()
        row = self.mac.link.snapshot()["peers"][0]
        self.assertEqual(
            (row["name"], row["host"], row["state"], row["address"]), ("winpc01", "windows", "connected", "127.0.0.1")
        )

    def test_rotating_spoofed_hellos_do_not_hide_real_endpoint_from_poll(self):
        node = self.pc.link.node
        real = ("10.9.9.8", 9000)
        self.mac.link._seen[node]["authenticatedEndpoint"] = real
        self.mac.link._seen[node]["address"] = "192.0.2.1"
        self.mac.link._seen[node]["port"] = 8999
        for port in range(9100, 9110):
            self.mac.link.handle_datagram(pl.make_hello(node, "windows", "evil", port, time.time()), "10.9.9.9")
        self.assertNotIn(real, self.mac.link._seen[node]["candidates"])
        attempted = []

        def fetch(_key, _self_node, address, port, _node, _host, _now):
            attempted.append((address, port))
            if (address, port) == real:
                return status("windows")
            raise OSError("unreachable")

        seen = dict(self.mac.link._seen[node], candidates=list(self.mac.link._seen[node]["candidates"]))
        with mock.patch.object(pl, "fetch_status", side_effect=fetch):
            self.mac.link._poll_peer(node, self.mac.link.trusted()[node], seen)
        self.assertIn(real, attempted)

    def test_table_flood_evicts_unpaired_not_paired(self):
        for i in range(pl.MAX_PEERS + 10):
            node = f"{i:08x}-0000-4000-8000-000000000000"
            self.mac.link.handle_datagram(pl.make_hello(node, "windows", f"f{i}", 9000, time.time()), "127.0.0.1")
        rows = self.mac.link.snapshot()["peers"]
        self.assertLessEqual(len(rows), pl.MAX_PEERS)
        self.assertIn(self.pc.link.node, [r["node"] for r in rows])

    def test_paired_peer_goes_stale_then_offline_but_is_remembered(self):
        clock = [time.time()]
        mac = Node(self, "mac", "clocked", clock=lambda: clock[0])
        pc = Node(self, "windows", "pc2")
        pc.hello_to(mac)
        mac.hello_to(pc)
        pin = mac.link.invite("pc2")["pin"]
        pc.link.accept("clocked", pin)
        mac.link.poll_once()
        self.assertEqual(mac.link.snapshot()["peers"][0]["state"], "connected")
        clock[0] += pl.CONNECTED_WITHIN + 1
        self.assertEqual(mac.link.snapshot()["peers"][0]["state"], "stale")
        pc.link.stop()  # the machine really goes away
        clock[0] += pl.FORGET_AVAILABLE_AFTER
        mac.link.poll_once()
        self.assertEqual([(r["state"], r["paired"]) for r in mac.link.snapshot()["peers"]], [("offline", True)])


class Control(PeerLinkCase):
    def setUp(self):
        self.mac = Node(self, "mac", "example-mac")
        self.pc = Node(self, "windows", "winpc01")

    def raw(self, path, headers, method="GET", data=None):
        req = urllib.request.Request(
            f"http://127.0.0.1:{self.mac.link.status_port}{path}", method=method, headers=headers, data=data
        )
        with self.assertRaises(urllib.error.HTTPError) as caught:
            urllib.request.urlopen(req, timeout=5)
        return caught.exception.code

    def test_control_refuses_the_old_bare_token_header_and_browser_origins(self):
        token = self.mac.link.control_token
        self.assertEqual(self.raw("/control/peers", {"X-Agiw-Control": token}), 404)
        nc = "b" * 32
        hello = json.loads(
            urllib.request.urlopen(
                urllib.request.Request(
                    f"http://127.0.0.1:{self.mac.link.status_port}/control/hello", headers={"X-Agiw-Client-Nonce": nc}
                ),
                timeout=5,
            ).read()
        )
        good = {
            "X-Agiw-Control-Nonce": hello["ns"],
            "X-Agiw-Control-Proof": pl.control_client_proof(token, hello["ns"], nc, "GET", "/control/peers", b""),
        }
        self.assertEqual(self.raw("/control/peers", {**good, "Origin": "http://evil.example"}), 404)
        self.assertEqual(self.raw("/control/hello", {"X-Agiw-Client-Nonce": nc, "Origin": "http://evil.example"}), 404)

    def test_wrong_token_and_replayed_proof_are_refused(self):
        token = self.mac.link.control_token
        nc = "c" * 32
        hello = json.loads(
            urllib.request.urlopen(
                urllib.request.Request(
                    f"http://127.0.0.1:{self.mac.link.status_port}/control/hello", headers={"X-Agiw-Client-Nonce": nc}
                ),
                timeout=5,
            ).read()
        )
        bad = {
            "X-Agiw-Control-Nonce": hello["ns"],
            "X-Agiw-Control-Proof": pl.control_client_proof("0" * 64, hello["ns"], nc, "GET", "/control/peers", b""),
        }
        self.assertEqual(self.raw("/control/peers", bad), 404)
        good = {
            "X-Agiw-Control-Nonce": hello["ns"],
            "X-Agiw-Control-Proof": pl.control_client_proof(token, hello["ns"], nc, "GET", "/control/peers", b""),
        }
        self.assertEqual(self.raw("/control/peers", good), 404, "server nonce is single use, even after a failure")

    def test_a_listener_squatting_the_port_never_sees_the_token(self):
        seen = []

        class Squatter(pl.BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def do_GET(self):
                seen.append(dict(self.headers))
                body = json.dumps({"ns": "d" * 32, "proof": "e" * 64}).encode()
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            do_POST = do_GET

        squatter = pl.ThreadingHTTPServer(("127.0.0.1", 0), Squatter)
        pl.threading.Thread(target=squatter.serve_forever, daemon=True).start()
        self.addCleanup(squatter.server_close)
        self.addCleanup(squatter.shutdown)
        with self.assertRaises(PermissionError):
            pl.control_request(self.mac.dir, squatter.server_address[1], "POST", "/control/unpair", {"peer": "x"})
        token = self.mac.link.control_token
        self.assertEqual(len(seen), 1, "only the hello was sent")
        self.assertFalse(any(token in v for h in seen for v in h.values()))
        self.assertFalse(any(k.lower().startswith("x-agiw-control-proof") for h in seen for k in h))

    def test_full_flow_through_control_endpoints(self):
        self.pc.hello_to(self.mac)
        self.mac.hello_to(self.pc)
        pin = self.mac.control("POST", "/control/invite", {"peer": "winpc01"})["pin"]
        self.assertEqual(self.pc.control("POST", "/control/accept", {"peer": "", "pin": pin})["peer"], "example-mac")
        self.mac.link.poll_once()
        self.assertEqual(self.mac.control("GET", "/control/peers")["peers"][0]["state"], "connected")
        self.assertEqual(
            self.mac.control("POST", "/control/unpair", {"peer": "winpc01"})["unpaired"], self.pc.link.node
        )

    def test_identity_is_stable_and_private(self):
        again = pl.load_identity(self.mac.dir)
        self.assertEqual(again, self.mac.link.node)
        self.assertRegex(again, pl.UUID_RE)
        if os.name != "nt":
            self.assertEqual((self.mac.dir / "control-token").stat().st_mode & 0o777, 0o600)


class RealUdp(PeerLinkCase):
    def test_hello_over_a_real_socket_reaches_the_listener(self):
        mac = Node(self, "mac", "example-mac")
        sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.addCleanup(sock.close)
        data = pl.make_hello("66666666-6666-4666-8666-666666666666", "windows", "pc", 8768, time.time())
        deadline = time.time() + 3
        while not mac.link.snapshot()["peers"] and time.time() < deadline:
            sock.sendto(data, ("127.0.0.1", mac.link.beacon_port))
            time.sleep(0.05)
        self.assertEqual(mac.link.snapshot()["peers"][0]["name"], "pc")


class Hardening(PeerLinkCase):
    def setUp(self):
        self.mac = Node(self, "mac", "example-mac")
        self.pc = Node(self, "windows", "winpc01")
        pair(self, self.mac, self.pc)

    def signed_headers(self, ts):
        key = pl.Subkeys(self.mac.link.trusted()[self.pc.link.node]["key"])
        nonce = "a" * 32
        signed = pl._status_request(
            self.mac.link.node, self.pc.link.node, ts, nonce, "127.0.0.1", self.pc.link.status_port
        )
        return {
            "X-Agiw-Node": self.mac.link.node,
            "X-Agiw-Ts": ts,
            "X-Agiw-Nonce": nonce,
            "X-Agiw-Sig": pl.hmac.new(key.request, signed, pl.hashlib.sha256).hexdigest(),
        }

    def test_non_finite_request_timestamp_is_refused(self):
        for ts in ("nan", "inf", "-inf"):
            req = urllib.request.Request(
                f"http://127.0.0.1:{self.pc.link.status_port}{pl.PREFIX}/status", headers=self.signed_headers(ts)
            )
            with self.assertRaises(urllib.error.HTTPError) as caught:
                urllib.request.urlopen(req, timeout=2)
            self.assertEqual(caught.exception.code, 403, ts)

    def test_old_observation_is_not_served_as_live(self):
        old = status("windows")
        old["observedAt"] = pl._iso(time.time() - 3600)
        self.pc.link.status_provider = lambda: old
        self.mac.link.poll_once()
        self.assertIn("503", self.mac.link.snapshot()["peers"][0]["error"])
        for bad in ("not-a-time", "2026-10-10T18:00:00"):
            with self.assertRaises(ValueError):
                pl.validate_status({**status("windows"), "observedAt": bad}, "windows", time.time())

    def test_strict_json_rejects_nan(self):
        with self.assertRaises(ValueError):
            pl.strict_json('{"ts": NaN}')

    def test_drip_fed_headers_lose_their_slot(self):
        with mock.patch.object(pl, "REQUEST_DEADLINE", 0.5):
            server = Node(self, "windows", "slow-target")
            sock = socket.create_connection(("127.0.0.1", server.link.status_port))
            self.addCleanup(sock.close)
            sock.settimeout(3)
            started = time.monotonic()
            sock.sendall(b"GET / HTTP/1.0\r\n")
            try:
                while sock.recv(1024):
                    pass
            except OSError:
                pass
            self.assertLess(time.monotonic() - started, 2.5)

    def test_trickling_peer_cannot_freeze_the_poller(self):
        listener = socket.socket()
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        self.addCleanup(listener.close)

        def trickle():
            conn, _ = listener.accept()
            conn.recv(4096)
            conn.sendall(b"HTTP/1.0 200 OK\r\n")
            for _ in range(40):
                time.sleep(0.2)
                try:
                    conn.sendall(b"X-Pad: 1\r\n")
                except OSError:
                    break
            conn.close()

        pl.threading.Thread(target=trickle, daemon=True).start()
        started = time.monotonic()
        with self.assertRaises((TimeoutError, OSError, pl.http.client.HTTPException)):
            pl._http("127.0.0.1", listener.getsockname()[1], "GET", "/", {}, None, 1024, deadline=1.0)
        self.assertLess(time.monotonic() - started, 2.5)

    def test_windows_run_requires_an_explicit_status_source(self):
        with self.assertRaises(SystemExit):
            with mock.patch("sys.stderr"):
                pl.main(["--state-dir", str(self.mac.dir), "run", "--host", "windows"])


class LmStudioCap(unittest.TestCase):
    def status(self, path, items):
        def urlopen(url, timeout):
            if not url.endswith(path):
                raise urllib.error.URLError("not served")
            return contextlib.closing(io.BytesIO(json.dumps({"data": items}).encode()))

        with mock.patch.object(pl.urllib.request, "urlopen", urlopen):
            return pl.lmstudio_status()()

    def test_public_name_uses_the_whole_model_path(self):
        raw = "/Users/example/" + "parent/" * 40 + "model.gguf"
        for path in ("/api/v0/models", "/v1/models"):
            doc = self.status(path, [{"id": raw, "state": "loaded"}])
            self.assertEqual(pl.project_status(doc)["models"][0]["id"], "model")

    def test_v1_implicit_loaded_requires_absent_status(self):
        items = [{"id": "implicit"}] + [
            {"id": str(i), "status": status}
            for i, status in enumerate(
                (None, "loaded", [], {}, {"value": []}, {"value": "loaded"}, {"value": "unloaded"})
            )
        ]
        models = pl.project_status(self.status("/v1/models", items))["models"]
        self.assertEqual([m["loadedState"] for m in models], ["loaded"] + ["unknown"] * 5 + ["loaded", "inactive"])

    def test_complete_lmstudio_list_reports_loaded_count(self):
        from agiw.contract import status_document

        loaded = {"id": "m", "type": "llm", "state": "loaded"}
        inactive = {"id": "v", "type": "vlm", "state": "not-loaded"}
        for items, count in (([loaded], 1), ([loaded, inactive], 1), ([], 0)):
            doc = pl.project_status(self.status("/api/v0/models", items))
            status = status_document({"self": {"host": "mac"}, "selfStatus": doc}, now=doc["observedUnix"])
            self.assertEqual(status["machines"][0]["loadedCount"], count)
            self.assertEqual(doc["modelsTotal"], len(items))
        for items in ([loaded, {"id": "u"}], [loaded] * (pl.MAX_MODELS + 1)):
            self.assertIsNot(self.status("/api/v0/models", items).get("loadedListComplete"), True)

    def test_embeddings_do_not_consume_model_slots(self):
        items = [{"id": f"e{i}", "type": "embeddings"} for i in range(pl.MAX_MODELS)]
        items.append({"id": "m", "type": "llm", "state": "loaded"})
        doc = self.status("/api/v0/models", items)
        self.assertEqual([row["id"] for row in doc["models"]], ["m"])
        self.assertEqual(doc["modelsTotal"], 1)

    def test_a_capped_listing_says_it_is_not_whole(self):
        for path in ("/api/v0/models", "/v1/models"):
            for count, total in ((pl.MAX_MODELS, None), (pl.MAX_MODELS + 1, pl.MAX_MODELS + 1)):
                doc = self.status(path, [{"id": f"m{i}", "type": "llm"} for i in range(count)])
                sent = pl.project_status(doc)
                self.assertEqual(len(sent["models"]), pl.MAX_MODELS)
                self.assertEqual(sent.get("modelsTotal"), total, (path, count))
                self.assertEqual(sent.get("loadedListComplete"), None if total is None else False, (path, count))


class LinkResponseTests(unittest.TestCase):
    def test_watchdog_interrupts_status_or_chunk(self):
        for wire, early_error in (
            (b"HTTP/1.", pl.http.client.BadStatusLine),
            (b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\ntr", pl.http.client.IncompleteRead),
        ):
            for fire in (False, True):
                conn = pl.http.client.HTTPConnection("fixture")
                sock = conn.sock = mock.Mock()

                def makefile(mode, fire=fire, wire=wire):
                    if fire:
                        timer.call_args.args[1]()
                    return io.BytesIO(wire)

                sock.makefile.side_effect = makefile
                with self.subTest(wire=wire, fire=fire), mock.patch.object(pl.threading, "Timer") as timer:
                    with self.assertRaises(TimeoutError if fire else early_error) as raised:
                        pl._http("fixture", 0, "GET", "/", {}, None, 1024, connection=conn)
                    if fire:
                        sock.shutdown.assert_called_once_with(socket.SHUT_RDWR)
                        self.assertEqual(str(raised.exception), "peer exceeded the deadline")

    def test_response_requires_all_declared_bytes(self):
        def read(length):
            conn = pl.http.client.HTTPConnection("fixture")
            conn.sock = mock.Mock()
            conn.sock.makefile.return_value = io.BytesIO(b"HTTP/1.1 200 OK\r\n" + length + b'\r\n{"peers":[]}')
            return pl._http("fixture", 0, "GET", "/control/peers", {}, None, 1024, connection=conn)[2]

        for length in (b"", b"Content-Length: 12\r\n"):
            self.assertEqual(read(length), b'{"peers":[]}')
        with self.assertRaises(pl.http.client.IncompleteRead):
            read(b"Content-Length: 25\r\n")

    def test_disconnected_client_does_not_log_a_traceback(self):
        for error in (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
            with (
                self.subTest(error=error),
                pl.LinkServer(("127.0.0.1", 0), mock.Mock(allow_loopback_lan=False)) as server,
                contextlib.redirect_stderr(io.StringIO()) as stderr,
            ):
                address = ("127.0.0.1", 12345)
                request = mock.Mock()
                request.makefile.return_value = io.BytesIO(b"GET /missing HTTP/1.0\r\n\r\n")
                request.sendall.side_effect = error
                self.assertTrue(server._admit(address))
                server.process_request_thread(request, address)

                self.assertTrue(request.sendall.call_args.args[0].startswith(b"HTTP/1.0 404 "))
                self.assertEqual(stderr.getvalue(), "")


class Regressions(PeerLinkCase):
    def setUp(self):
        # Explicit polls below own the ordering; keep the real HTTP/UDP threads.
        poller = mock.patch.object(pl.PeerLink, "_poll", lambda self: None)
        poller.start()
        self.addCleanup(poller.stop)

    def nodes(self, paired=True):
        mac = Node(self, "mac", "example-mac")
        pc = Node(self, "windows", "winpc01")
        if paired:
            pair(self, mac, pc)
        return mac, pc

    def test_http_deadline_interrupts_a_trickling_response_body(self):
        listener = socket.socket()
        self.addCleanup(listener.close)
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        listener.settimeout(1)
        stopped = pl.threading.Event()
        drips, errors = [], []

        def trickle():
            try:
                with listener.accept()[0] as conn:
                    conn.settimeout(1)
                    request = b""
                    while b"\r\n\r\n" not in request:
                        chunk = conn.recv(4096)
                        if not chunk:
                            raise ConnectionError("client closed before sending headers")
                        request += chunk
                    conn.sendall(b"HTTP/1.0 200 OK\r\nContent-Length: 10000\r\n\r\n")
                    # Bound the fixture too, so a broken watchdog fails instead of hanging the suite.
                    until = time.monotonic() + 1.8
                    while not stopped.is_set() and time.monotonic() < until:
                        try:
                            conn.sendall(b"x")
                        except OSError:
                            break  # the deadline closed the client's response socket
                        drips.append(time.monotonic())
                        stopped.wait(0.1)
            except OSError as exc:
                errors.append(exc)

        thread = pl.threading.Thread(target=trickle, daemon=True)
        thread.start()
        started = time.monotonic()
        try:
            with self.assertRaises((TimeoutError, OSError, pl.http.client.HTTPException)):
                pl._http("127.0.0.1", listener.getsockname()[1], "GET", "/", {}, None, 10000, deadline=0.5)
            elapsed = time.monotonic() - started
        finally:
            stopped.set()
            thread.join(1)
        self.assertFalse(thread.is_alive())
        self.assertEqual(errors, [])
        self.assertGreaterEqual(len(drips), 2, "the client must reach the trickling body")
        self.assertLess(elapsed, 1.5)

    def test_hanging_peer_does_not_delay_a_healthy_peer(self):
        mac, pc = self.nodes()
        slow = Node(self, "linux", "slow-peer")
        pair(self, mac, slow)
        pins = mac.link.trusted()
        # Force the slow peer first: a serial poller must fail the ordering assertion.
        ordered = {slow.link.node: pins[slow.link.node], pc.link.node: pins[pc.link.node]}
        entered, finished, healthy, release = (pl.threading.Event() for _ in range(4))
        real_fetch, real_poll = pl.fetch_status, mac.link._poll_peer
        errors = []

        def fetch(key, me, address, port, node, host, now):
            if node == slow.link.node:
                entered.set()
                release.wait()
                finished.set()
                raise TimeoutError("hung peer")
            return real_fetch(key, me, address, port, node, host, now)

        def poll_peer(node, pin, seen):
            real_poll(node, pin, seen)
            if node == pc.link.node:
                healthy.set()

        def poll():
            try:
                mac.link.poll_once()
            except Exception as exc:
                errors.append(exc)

        with (
            mock.patch.object(pl, "fetch_status", fetch),
            mock.patch.object(mac.link, "trusted", return_value=ordered),
            mock.patch.object(mac.link, "_poll_peer", poll_peer),
        ):
            thread = pl.threading.Thread(target=poll, daemon=True)
            thread.start()
            try:
                self.assertTrue(entered.wait(5))
                self.assertTrue(healthy.wait(5), "healthy peer waited for the hung peer")
                self.assertFalse(finished.is_set())
                rows = {r["node"]: r for r in mac.link.snapshot()["peers"]}
                self.assertEqual(rows[pc.link.node]["state"], "connected", rows[pc.link.node].get("error"))
            finally:
                release.set()
                thread.join(5)
            self.assertFalse(thread.is_alive())
        self.assertEqual(errors, [])
        self.assertTrue(finished.is_set())
        rows = {r["node"]: r for r in mac.link.snapshot()["peers"]}
        self.assertEqual(rows[pc.link.node]["state"], "connected")
        self.assertEqual(rows[pc.link.node]["status"]["host"], "windows")
        self.assertNotEqual(rows[slow.link.node]["state"], "connected")
        self.assertIsNone(rows[slow.link.node]["status"])

    def late_poll_after_unpair(self, repair):
        mac, pc = self.nodes()
        pc.link.status_provider = lambda: status("windows", "inactive")
        old_key = mac.link.trusted()[pc.link.node]["key"]
        fetched, release, delivered = (pl.threading.Event() for _ in range(3))
        real_fetch = pl.fetch_status
        errors = []

        def delayed_fetch(*args):
            doc = real_fetch(*args)  # hold a real, authenticated old-key reply
            fetched.set()
            if not release.wait(1.5):
                raise TimeoutError("test did not release the old reply")
            delivered.set()
            return doc

        def poll():
            try:
                mac.link.poll_once()
            except Exception as exc:
                errors.append(exc)

        with mock.patch.object(pl, "fetch_status", delayed_fetch):
            thread = pl.threading.Thread(target=poll, daemon=True)
            thread.start()
            try:
                self.assertTrue(fetched.wait(0.5))
                mac.link.unpair(pc.link.node)
                if repair:
                    pc.link.unpair(mac.link.node)
                    pair(self, mac, pc)
                    self.assertNotEqual(mac.link.trusted()[pc.link.node]["key"], old_key)
                self.assertNotIn(pc.link.node, mac.link._live)
                self.assertIsNone(mac.link.snapshot()["peers"][0]["status"])
            finally:
                release.set()
                thread.join(1)
        self.assertFalse(thread.is_alive())
        self.assertEqual(errors, [])
        self.assertTrue(delivered.is_set(), "the old successful reply must actually reach the poller")
        self.assertNotIn(pc.link.node, mac.link._live)
        row = mac.link.snapshot()["peers"][0]
        self.assertEqual(row["paired"], repair)
        self.assertNotEqual(row["state"], "connected")
        self.assertIsNone(row["status"])
        if repair:
            pc.link.status_provider = lambda: status("windows")
            mac.link.poll_once()
            row = mac.link.snapshot()["peers"][0]
            self.assertEqual(row["state"], "connected")
            self.assertEqual(row["status"]["models"][0]["loadedState"], "loaded")

    def test_unpair_discards_an_in_flight_poll(self):
        self.late_poll_after_unpair(repair=False)

    def test_repair_with_a_new_key_discards_an_old_in_flight_poll(self):
        self.late_poll_after_unpair(repair=True)

    def test_same_ip_new_port_is_adopted_only_after_authenticated_status(self):
        mac, pc = self.nodes()
        mac.link.poll_once()
        old_port, node = pc.link.status_port, pc.link.node
        pc.link.stop()
        # Reserve the old port without listening so restart must choose another one.
        reserved = socket.socket()
        self.addCleanup(reserved.close)
        if os.name != "nt":
            reserved.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        reserved.bind(("127.0.0.1", old_port))
        pc.link = pl.PeerLink(
            pc.dir,
            "windows",
            "winpc01",
            lambda: status("windows"),
            status_port=0,
            beacon_port=0,
            bind="127.0.0.1",
            broadcast=(),
            allow_loopback=True,
        ).start()
        self.addCleanup(pc.link.stop)
        self.assertEqual(pc.link.node, node)
        new_port = pc.link.status_port
        self.assertNotEqual(new_port, old_port)
        pc.hello_to(mac)
        self.assertEqual(mac.link._seen[node]["port"], old_port)
        self.assertIn(("127.0.0.1", new_port), mac.link._seen[node]["candidates"])
        pc.link.status_provider = lambda: (_ for _ in ()).throw(OSError("not ready"))
        mac.link.poll_once()
        self.assertEqual(mac.link._seen[node]["port"], old_port)
        self.assertIsNone(mac.link.snapshot()["peers"][0]["status"])
        pc.link.status_provider = lambda: status("windows")
        with mock.patch.object(pl, "fetch_status", wraps=pl.fetch_status) as fetch:
            mac.link.poll_once()
            self.assertEqual([call.args[3] for call in fetch.call_args_list], [old_port, new_port])
            self.assertEqual(mac.link._seen[node]["port"], new_port)
            self.assertNotIn(("127.0.0.1", new_port), mac.link._seen[node]["candidates"])
            self.assertEqual(mac.link.snapshot()["peers"][0]["state"], "connected")
            fetch.reset_mock()
            mac.link.poll_once()
            self.assertEqual([call.args[3] for call in fetch.call_args_list], [new_port])

    def test_overlapping_pair_starts_reject_the_older_finish(self):
        mac, pc = self.nodes(paired=False)
        pc.hello_to(mac)
        mac.hello_to(pc)
        pin = mac.link.invite(pc.link.name)["pin"]
        ready = {name: pl.threading.Event() for name in ("older", "newer")}
        release = {name: pl.threading.Event() for name in ready}
        replies, results, errors = {}, {}, {}
        real_http = pl._http

        def http(*args, **kwargs):
            reply = real_http(*args, **kwargs)
            name = pl.threading.current_thread().name
            if args[3] == pl.PREFIX + "/pair/start":
                ready[name].set()
                if not release[name].wait(1.5):
                    raise TimeoutError("test did not release the start reply")
            elif args[3] == pl.PREFIX + "/pair/finish":
                replies[name] = reply[0]
            return reply

        def accept(name):
            try:
                results[name] = pc.link.accept(mac.link.name, pin)
            except Exception as exc:
                errors[name] = exc

        threads = {name: pl.threading.Thread(target=accept, args=(name,), name=name, daemon=True) for name in ready}
        with mock.patch.object(pl, "_http", http):
            threads["older"].start()
            try:
                self.assertTrue(ready["older"].wait(0.7))
                threads["newer"].start()
                self.assertTrue(ready["newer"].wait(0.7))
                # Both starts are outstanding; finish the superseded attempt first.
                release["older"].set()
                threads["older"].join(0.5)
                self.assertFalse(threads["older"].is_alive())
                self.assertIn(replies.get("older"), (404, 409))
                self.assertIsInstance(errors.get("older"), ConnectionError)
                self.assertEqual(mac.link.trusted(), {})
                self.assertEqual(pc.link.trusted(), {})
            finally:
                for event in release.values():
                    event.set()
                for thread in threads.values():
                    if thread.ident is not None:
                        thread.join(0.5)
        self.assertTrue(all(not thread.is_alive() for thread in threads.values()))
        self.assertNotIn("newer", errors)
        self.assertEqual(replies["newer"], 200)
        self.assertTrue(results["newer"]["paired"])
        self.assertEqual(mac.link.trusted()[pc.link.node]["key"], pc.link.trusted()[mac.link.node]["key"])

    def test_lost_final_reply_is_retried_idempotently(self):
        mac, pc = self.nodes(paired=False)
        finishes, pinned_before_drop = [], []
        real_http = pl._http

        def drop_first_finish(*args, **kwargs):
            reply = real_http(*args, **kwargs)
            if args[3] == pl.PREFIX + "/pair/finish":
                finishes.append((args[5], reply[0], reply[2]))
                if len(finishes) == 1:
                    pinned_before_drop.append(pc.link.node in mac.link.trusted())
                    raise ConnectionResetError("lost final reply after inviter processed it")
            return reply

        with (
            mock.patch.object(pl, "_http", drop_first_finish),
            mock.patch.object(mac.link.store, "pin", wraps=mac.link.store.pin) as pin,
        ):
            pair(self, mac, pc)
        self.assertEqual(pinned_before_drop, [True])
        self.assertEqual(len(finishes), 2)
        self.assertEqual([reply[1] for reply in finishes], [200, 200])
        self.assertEqual(finishes[0], finishes[1], "retry must use the same exchange and get the same answer")
        self.assertEqual(pin.call_count, 1, "an idempotent finish must not pin a second time")
        self.assertEqual(mac.link.trusted()[pc.link.node]["key"], pc.link.trusted()[mac.link.node]["key"])
        for me in (mac, pc):
            me.link.poll_once()
            self.assertEqual(me.link.snapshot()["peers"][0]["state"], "connected")

    def test_control_reads_multiple_statuses_larger_than_64_kib_total(self):
        # Simulate a large table from an older peer link on the control route.
        mac, pc = self.nodes()
        mac.link.poll_once()
        real = mac.link.snapshot
        big_rows = [
            {
                "node": f"{i:08x}-0000-4000-8000-000000000000",
                "status": {"models": [{"id": "m" * 256, "loadedState": "loaded"}] * pl.MAX_MODELS},
            }
            for i in range(8)
        ]

        def big(**kwargs):  # the control route asks for include_self_status=True
            doc = real(**kwargs)
            doc["peers"] = doc["peers"] + big_rows
            return doc

        with mock.patch.object(mac.link, "snapshot", big):
            self.assertGreater(len(pl.canonical(big())), 65536)
            doc = pl._control(mac.dir, mac.link.status_port, "GET", "/control/peers")
        self.assertEqual(len(doc["peers"]), 9)
        self.assertEqual(doc["peers"][0]["state"], "connected")

    @unittest.skipIf(os.name == "nt", "POSIX permissions; Windows uses icacls")
    def test_restrict_dir_sets_0700_on_a_preexisting_state_directory(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp) / "state"
            directory.mkdir()
            directory.chmod(0o755)
            self.assertEqual(directory.stat().st_mode & 0o777, 0o755)
            clean = mock.Mock(returncode=0, stdout="drwx------  2 me  staff  64 Oct 10 12:00 state\n")
            with mock.patch.object(pl.subprocess, "run", return_value=clean) as run:
                pl._restrict_dir(directory)
            self.assertEqual(directory.stat().st_mode & 0o777, 0o700)
            if sys.platform == "darwin":  # extended ACLs are stripped and the result read back
                self.assertTrue(any("-N" in call.args[0] for call in run.call_args_list))


class StartupFailure(PeerLinkCase):
    def test_udp_bind_failure_releases_the_tcp_listener(self):
        blocker = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        blocker.bind(("127.0.0.1", 0))
        self.addCleanup(blocker.close)
        link = pl.PeerLink(
            Path(tempfile.mkdtemp()),
            "mac",
            "m",
            lambda: status("mac"),
            status_port=0,
            beacon_port=blocker.getsockname()[1],
            bind="127.0.0.1",
            broadcast=(),
            allow_loopback=True,
        )
        with mock.patch.object(socket.socket, "setsockopt"):  # no SO_REUSEADDR, so the bind really fails
            with self.assertRaises(OSError):
                link.start()
        self.assertIsNone(link.server)
        self.assertIsNone(link.udp)


class FinishAck(PeerLinkCase):
    def test_forged_bare_200_on_finish_pins_nothing_on_the_joiner(self):
        mac = Node(self, "mac", "example-mac")
        pc = Node(self, "windows", "winpc01")
        pc.hello_to(mac)
        mac.hello_to(pc)
        pin = mac.link.invite("winpc01")["pin"]
        real = pl._http

        def forge(address, port, method, path, headers, body, limit, deadline=pl.FETCH_DEADLINE):
            if path.endswith("/pair/finish"):
                return 200, {}, b'{"paired":true}'  # an attacker's reply, without the PIN-derived ack
            return real(address, port, method, path, headers, body, limit, deadline)

        with mock.patch.object(pl, "_http", forge):
            with self.assertRaises(PermissionError):
                pc.link.accept("", pin)
        self.assertEqual(pc.link.trusted(), {})

    @unittest.skipIf(os.name == "nt", "POSIX modes")
    def test_exposed_control_token_is_rotated_not_reused(self):
        state = Path(tempfile.mkdtemp())
        token = pl.load_control_token(state)
        os.chmod(state / "control-token", 0o644)
        fresh = pl.load_control_token(state)
        self.assertNotEqual(fresh, token)
        self.assertEqual((state / "control-token").stat().st_mode & 0o777, 0o600)
        with mock.patch.object(pl.os, "getuid", return_value=os.getuid() + 1):
            with self.assertRaises(pl.LooseSecret):
                pl._read_private(state / "control-token")

    def test_undecodable_or_malformed_control_token_is_rotated(self):
        state = Path(tempfile.mkdtemp())
        pl.load_control_token(state)
        path = state / "control-token"
        for bad in (
            b"\xff" * 64 + b"\n",  # not UTF-8 (a ValueError, not OSError)
            b"Z" * 64 + b"\n",  # 64 characters, but not hex
            (secrets.token_hex(32).upper() + "\n").encode(),  # not what token_hex writes
            b"",
            b"ab" * 31 + b"\n",
        ):
            path.write_bytes(bad)  # same file, still private
            fresh = pl.load_control_token(state)
            self.assertRegex(fresh, r"\A[0-9a-f]{64}\Z", msg=repr(bad))
            self.assertEqual(pl._unseal(path.read_text().strip(), "agiw-peer control-token"), fresh, msg=repr(bad))
            self.assertEqual(pl.load_control_token(state), fresh, "a well-formed token is kept")

    @unittest.skipIf(os.name == "nt", "POSIX modes")
    def test_exposed_trust_record_is_quarantined_and_needs_re_pairing(self):
        mac = Node(self, "mac", "example-mac")
        pc = Node(self, "windows", "winpc01")
        pair(self, mac, pc)
        record = mac.dir / "trusted" / f"{pc.link.node}.json"
        os.chmod(record, 0o640)
        self.assertEqual(mac.link.store.load(), {})
        self.assertFalse(record.exists())
        self.assertEqual(len(list((mac.dir / "trusted").glob("*.quarantined-*"))), 1)
        self.assertIn(pc.link.node, mac.link.store.quarantined)

    def test_windows_acl_read_back_fails_closed(self):
        # Judged by SID from the security descriptor, never by parsing icacls account names.
        path = Path(tempfile.mkdtemp())
        cases = [
            (PermissionError("could not read the access list"), PermissionError),  # read-back failed
            ((ME, None), pl.LooseSecret),  # NULL DACL: anyone
            ((ME, [ME, OTHER]), pl.LooseSecret),  # another account
            ((ME, [ME, EVERYONE]), pl.LooseSecret),
            ((ME, [ME, "S-1-5-32-545"]), pl.LooseSecret),  # BUILTIN\Users
            ((OTHER, [ME]), pl.LooseSecret),  # someone else's file
            ((pl._ADMINS_SID, [ME]), pl.LooseSecret),  # Administrators-owned
        ]
        for answer, expected in cases:
            security = (
                mock.Mock(side_effect=answer) if isinstance(answer, Exception) else mock.Mock(return_value=answer)
            )
            with as_windows(security):
                with self.assertRaises(expected, msg=str(answer)):
                    pl._only_me(path, True)
        for fine in ([ME, pl._SYSTEM_SID, pl._ADMINS_SID], [ME], []):
            with as_windows(mock.Mock(return_value=(ME, fine))) as run:
                pl._only_me(path, True)
            run.assert_not_called()  # no icacls, no whoami: reading needs no subprocess at all

    @unittest.skipUnless(sys.platform == "darwin", "macOS extended ACLs")
    def test_macos_extended_acl_on_a_secret_is_refused(self):
        listing = mock.Mock(returncode=0, stdout="-rw-------+ 1 me staff 65 Oct 10 token\n 0: user:other allow read\n")
        with mock.patch.object(pl.subprocess, "run", return_value=listing):
            with self.assertRaises(pl.LooseSecret):
                pl._only_me(Path("/nonexistent/token"), False)


class Hardening3(PeerLinkCase):
    def test_hands_off_survives_authenticated_projection_into_machine_summary(self):
        from machine_state import machines_summary
        from peer_feed import summarize_document

        now = time.time()
        for hands_off in (True, False):
            with self.subTest(handsOff=hands_off):
                doc = {**status("windows"), "health": "ok", "handsOff": hands_off, "modelsTotal": 0}
                projected = pl.project_status(pl.validate_status(doc, "windows", now))
                peer = summarize_document(projected, "lan", now, platform="windows")
                rows = machines_summary({"sampledAt": now, "models": [], "sources": []}, [peer])
                pc = next(row for row in rows if row["platform"] == "windows")
                self.assertEqual(pc["trust"], "authenticated")
                self.assertIs(pc["handsOff"], hands_off)

    def test_hands_off_projection_accepts_only_booleans(self):
        for invalid in (0, 1, "true", "false", None, [], {}):
            with self.subTest(handsOff=invalid):
                doc = {**status("windows"), "handsOff": invalid}
                self.assertNotIn("handsOff", pl.project_status(pl.validate_status(doc, "windows")))
        self.assertNotIn("handsOff", pl.project_status(pl.validate_status(status("windows"), "windows")))

    def test_outbound_status_is_projected_to_the_allowlist(self):
        doc = {
            **status("windows"),
            "secretPath": "C:/Users/x/.ssh",
            "models": [
                {"id": "m", "host": "windows", "loadedState": "loaded", "prompt": "do not leak", "slotsTotal": 2}
            ],
            "memory": {"level": "ok", "availablePercent": 50, "commitCharge": {"x": 1}},
        }
        out = pl.project_status(pl.validate_status(doc, "windows"))
        self.assertNotIn("secretPath", out)
        self.assertNotIn("prompt", out["models"][0])
        self.assertEqual(out["models"][0]["slotsTotal"], 2)
        self.assertEqual(out["memory"], {"level": "ok", "availablePercent": 50})

    def test_models_total_crosses_the_link_only_as_a_bounded_integer(self):
        doc = {
            **status("windows"),
            "modelsTotal": 1,
            "models": [{"id": "m", "host": "windows", "loadedState": "loaded"}],
        }
        self.assertEqual(pl.project_status(pl.validate_status(doc, "windows"))["modelsTotal"], 1)
        for bad in (True, -1, 1.0, "1", 1 << 17, None):
            out = pl.project_status(pl.validate_status({**doc, "modelsTotal": bad}, "windows"))
            self.assertNotIn("modelsTotal", out, repr(bad))

    def test_route_components_cross_the_link_but_only_known_ones_and_short_words(self):
        doc = {
            **status("mac"),
            "version": "0.1.0",
            "components": [
                {
                    "id": "nisi",
                    "label": "Nisi route adapter",
                    "state": "ready",
                    "detail": "pins verified",
                    "extra": "x",
                },
                {"id": "jev", "label": "Jev", "state": "configured", "detail": "opted in", "lastJudgedAgeSeconds": 12},
                {"id": "secrets", "state": "leak"},
                {"id": "jev", "state": "y" * 500},
            ],
        }
        out = pl.project_status(pl.validate_status(doc, "mac"))
        self.assertEqual(out["version"], "0.1.0")
        # One row per known id; a repeated id or an over-long state word is not forwarded.
        self.assertEqual([c["id"] for c in out["components"]], ["nisi", "jev"])
        self.assertNotIn("extra", out["components"][0])
        self.assertEqual(out["components"][1]["lastJudgedAgeSeconds"], 12)
        # Free-text details ("pins verified", "opted in") stay home; only the fixed sentences cross.
        self.assertNotIn("detail", out["components"][0])
        self.assertNotIn("detail", out["components"][1])

    def test_invite_notice_from_an_undiscovered_machine_is_refused(self):
        pc = Node(self, "windows", "winpc01")
        stranger = {
            "node": "77777777-7777-4777-8777-777777777777",
            "name": "x",
            "host": "mac",
            "invite": "a" * 32,
            "port": 9000,
        }
        self.assertEqual(pc.link.on_notify(stranger, "127.0.0.1")[0], 403)

    def test_retry_during_the_inviters_save_waits_and_gets_the_ack(self):
        mac = Node(self, "mac", "example-mac")
        pc = Node(self, "windows", "winpc01")
        pc.hello_to(mac)
        mac.hello_to(pc)
        pin = mac.link.invite("winpc01")["pin"]
        saving, retry_waiting, release = (pl.threading.Event() for _ in range(3))
        real_pin = mac.link.store.pin

        def slow_pin(*args):
            saving.set()
            self.assertTrue(release.wait(10), "retry never released the inviter's save")
            return real_pin(*args)

        real_http = pl._http
        first_finish = None
        with ThreadPoolExecutor(max_workers=1) as pool:

            def lose_first_reply(address, port, method, path, headers, body, limit, deadline=pl.FETCH_DEADLINE):
                nonlocal first_finish
                args = (address, port, method, path, headers, body, limit)
                if not path.endswith("/pair/finish"):
                    return real_http(*args, deadline)
                if first_finish is None:
                    first_finish = pool.submit(real_http, *args, 15)
                    self.assertTrue(saving.wait(5), "first finish never reached the inviter's save")
                    raise ConnectionResetError("reply lost")

                with mac.link._lock:
                    saved = mac.link._completed[pl.strict_json(body)["invite"]]["saved"]
                wait_for_save = saved.wait

                def release_save(timeout):
                    self.assertFalse(saved.is_set(), "retry reached the inviter after the save")
                    retry_waiting.set()
                    release.set()
                    return wait_for_save(timeout)

                with mock.patch.object(saved, "wait", release_save):
                    return real_http(*args, deadline)

            with (
                mock.patch.object(mac.link.store, "pin", slow_pin),
                mock.patch.object(pl, "_http", lose_first_reply),
            ):
                try:
                    self.assertTrue(pc.link.accept("", pin)["paired"])
                    self.assertTrue(retry_waiting.is_set(), "retry did not wait for the first save")
                finally:
                    release.set()
                self.assertEqual(first_finish.result(timeout=5)[0], 200)
        self.assertIn(pc.link.node, mac.link.trusted())
        self.assertIn(mac.link.node, pc.link.trusted())


class ControlTokenRotation(PeerLinkCase):
    """The running daemon follows the token file: an exposed token stops working the moment the file is
    replaced, without a restart, and challenges issued under it die with it."""

    def setUp(self):
        self.mac = Node(self, "mac", "example-mac")
        self.base = f"http://127.0.0.1:{self.mac.link.status_port}"
        self.file = self.mac.dir / "control-token"

    def on_disk(self):
        return pl._unseal(self.file.read_text().strip(), "agiw-peer control-token")

    def proves(self, token, nc):
        """One /control/hello: the server nonce, and whether the daemon proved `token`."""
        req = urllib.request.Request(self.base + "/control/hello", headers={"X-Agiw-Client-Nonce": nc})
        doc = json.loads(urllib.request.urlopen(req, timeout=5).read())
        return doc["ns"], hmac.compare_digest(doc["proof"], pl.control_server_proof(token, nc, doc["ns"]))

    def peers(self, token, ns, nc):
        proof = pl.control_client_proof(token, ns, nc, "GET", "/control/peers", b"")
        req = urllib.request.Request(
            self.base + "/control/peers", headers={"X-Agiw-Control-Nonce": ns, "X-Agiw-Control-Proof": proof}
        )
        try:
            with urllib.request.urlopen(req, timeout=5) as reply:
                json.loads(reply.read())
                return reply.status
        except urllib.error.HTTPError as exc:
            return exc.code

    def test_rotated_control_token_revokes_the_old_one_without_restart(self):
        a = self.on_disk()
        ns, proved = self.proves(a, "1" * 32)
        self.assertTrue(proved)
        self.assertEqual(self.peers(a, ns, "1" * 32), 200)
        b = secrets.token_hex(32)
        pl._write_private(self.file, pl._seal(b, "agiw-peer control-token") + "\n")  # replaced while running
        ns, proved = self.proves(a, "2" * 32)
        self.assertFalse(proved, "the daemon must stop proving the old token")
        self.assertEqual(self.peers(a, ns, "2" * 32), 404, "an old-token proof is refused")
        ns, proved = self.proves(b, "3" * 32)
        self.assertTrue(proved)
        self.assertEqual(self.peers(b, ns, "3" * 32), 200, "the new token works without a restart")
        self.assertEqual(self.mac.link.control_token, b)
        self.assertEqual(pl.control_request(self.mac.dir, self.mac.link.status_port, "GET", "/control/peers")[0], 200)

    @unittest.skipIf(os.name == "nt", "POSIX modes")
    def test_exposed_token_rotation_reaches_the_running_daemon(self):
        a = self.on_disk()
        os.chmod(self.file, 0o644)  # exposed
        b = pl.load_control_token(self.mac.dir)  # the next legitimate client notices and rotates it
        self.assertNotEqual(a, b)
        ns, proved = self.proves(a, "4" * 32)
        self.assertFalse(proved)
        self.assertEqual(self.peers(a, ns, "4" * 32), 404)
        self.assertEqual(pl.control_request(self.mac.dir, self.mac.link.status_port, "GET", "/control/peers")[0], 200)
        # The daemon rotates an exposed token itself before using it, and never proves the exposed one.
        os.chmod(self.file, 0o604)
        ns, proved = self.proves(b, "5" * 32)
        self.assertFalse(proved)
        c = self.on_disk()
        self.assertNotEqual(c, b)
        self.assertEqual(self.file.stat().st_mode & 0o777, 0o600)
        self.assertEqual(self.peers(c, ns, "5" * 32), 200)

    def test_challenge_issued_before_rotation_is_refused_after_it(self):
        a = self.on_disk()
        ns1, proved1 = self.proves(a, "6" * 32)
        ns2, proved2 = self.proves(a, "7" * 32)
        self.assertTrue(proved1 and proved2)
        b = secrets.token_hex(32)
        pl._write_private(self.file, pl._seal(b, "agiw-peer control-token") + "\n")
        self.assertEqual(self.peers(a, ns1, "6" * 32), 404, "old token, old challenge")
        self.assertEqual(self.peers(b, ns2, "7" * 32), 404, "the new token cannot redeem a pre-rotation challenge")
        ns3, proved3 = self.proves(b, "8" * 32)
        self.assertTrue(proved3)
        self.assertEqual(self.peers(b, ns3, "8" * 32), 200)

    def test_a_token_that_cannot_be_vouched_for_serves_no_control(self):
        token = self.on_disk()
        ns, proved = self.proves(token, "9" * 32)
        self.assertTrue(proved)
        with mock.patch.object(pl, "load_control_token", side_effect=PermissionError("folder is not private")):
            with self.assertRaises(urllib.error.HTTPError) as caught:
                self.proves(token, "a" * 32)
            self.assertEqual(caught.exception.code, 503)
            self.assertEqual(self.peers(token, ns, "9" * 32), 404)
        # Whatever loading raises, hello answers 503 instead of dropping the connection.
        for failure in (
            UnicodeDecodeError("utf-8", b"\xff", 0, 1, "invalid start byte"),
            ValueError("bad"),
            RuntimeError("unexpected"),
        ):
            with mock.patch.object(pl, "load_control_token", side_effect=failure):
                with self.assertRaises(urllib.error.HTTPError, msg=repr(failure)) as caught:
                    self.proves(token, "c" * 32)
                self.assertEqual(caught.exception.code, 503, msg=repr(failure))

    def test_undecodable_token_on_disk_is_rotated_by_the_daemon_and_the_cli(self):
        self.file.write_bytes(b"\xff" * 64 + b"\n")  # still a private file, but not text
        nc = "d" * 32
        req = urllib.request.Request(self.base + "/control/hello", headers={"X-Agiw-Client-Nonce": nc})
        doc = json.loads(urllib.request.urlopen(req, timeout=5).read())  # answered, not a dropped connection
        fresh = self.on_disk()
        self.assertRegex(fresh, r"\A[0-9a-f]{64}\Z")
        self.assertTrue(hmac.compare_digest(doc["proof"], pl.control_server_proof(fresh, nc, doc["ns"])))
        self.assertEqual(self.peers(fresh, doc["ns"], nc), 200)
        self.file.write_bytes(b"\xfe" * 64 + b"\n")
        self.assertEqual(
            pl.control_request(self.mac.dir, self.mac.link.status_port, "GET", "/control/peers")[0], 200
        )  # the CLI rotates it too, instead of raising until the file is deleted by hand
        self.assertRegex(self.on_disk(), r"\A[0-9a-f]{64}\Z")


@unittest.skipUnless(os.name == "nt", "native Windows ACLs")
class NativeAcl(PeerLinkCase):
    def test_python_private_temp_folder_accepts_its_verified_owner(self):
        with tempfile.TemporaryDirectory() as folder:
            owner, sids = pl._win_owner_and_allow_sids(folder)
            self.assertEqual(owner, pl._win_current_sid())
            self.assertIn("S-1-3-4", sids, "Python 3.13 private folders use OWNER RIGHTS")
            pl._win_check_private(folder, "private test folder")

    def test_native_owner_rights_does_not_allow_users_access(self):
        with tempfile.TemporaryDirectory() as folder:
            pl._win_check_private(folder, "private test folder")
            system = pl._win_system_dir()
            result = pl.subprocess.run(
                [os.path.join(system, "icacls.exe"), folder, "/grant:r", "*S-1-5-32-545:(OI)(CI)R", "/Q"],
                capture_output=True,
                timeout=10,
                cwd=system,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            with self.assertRaises(pl.LooseSecret):
                pl._win_check_private(folder, "widened test folder")


class WindowsSecurity(PeerLinkCase):
    """Windows owner and DACL checks through mocks of the ctypes readers (_win_current_sid and
    _win_owner_and_allow_sids). On a Mac these are the only Windows coverage; a native Windows run of this
    file also drives the real ctypes path, because every Node above creates and reads secrets."""

    def setUp(self):
        self.folder = Path(tempfile.mkdtemp())
        self.secret = self.folder / "control-token"
        FAKE_REGISTRY.clear()
        self.token = secrets.token_hex(32)  # well formed, so only an exposure can make it rotate
        self.secret.write_text(sealed(self.token, "agiw-peer control-token") + "\n")

    def trust_record(self):
        trusted = self.folder / "trusted"
        trusted.mkdir()
        record = trusted / f"{PEER}.json"
        FAKE_REGISTRY[PEER] = "e" * 32
        record.write_text(
            json.dumps({**PEER_RECORD_PLAIN, "linkKey": sealed("ab" * 32 + ":" + "e" * 32, "agiw-peer link " + PEER)})
        )
        return trusted, record

    def test_windows_generations_are_local_to_each_identity(self):
        second = self.folder / "second"
        first_store, second_store = pl.TrustStore(self.folder), pl.TrustStore(second)
        with as_windows(mock.Mock(return_value=(ME, [ME]))):
            first, other = pl.load_identity(self.folder), pl.load_identity(second)
            first_store.pin(PEER, "mac", "mac", b"a" * 32)
            second_store.pin(PEER, "mac", "mac", b"b" * 32)
            self.assertIn(PEER, first_store.load())
            self.assertEqual(first_store.load()[PEER]["key"], b"a" * 32)
            self.assertEqual(second_store.load()[PEER]["key"], b"b" * 32)
            self.assertEqual(set(FAKE_REGISTRY), {f"{first}:{PEER}", f"{other}:{PEER}"})
            first_store.remove(PEER)
            self.assertEqual(second_store.load()[PEER]["key"], b"b" * 32)
            first_store.pin(PEER, "mac", "mac", b"c" * 32)
            with mock.patch.object(pl, "_unseal", side_effect=pl.LooseSecret("tampered")):
                self.assertEqual(first_store.load(), {})
            self.assertEqual(first_store.quarantined, [PEER])
            self.assertEqual(set(FAKE_REGISTRY), {f"{other}:{PEER}"})
            self.assertEqual(second_store.load()[PEER]["key"], b"b" * 32)

    def test_windows_migrates_only_the_matching_legacy_pairing(self):
        _, record = self.trust_record()
        original = record.read_bytes()
        other = self.folder / "second"
        store = pl.TrustStore(self.folder)
        with as_windows(mock.Mock(return_value=(ME, [ME]))):
            local = pl.load_identity(self.folder)
            pl.load_identity(other)
            second = pl.TrustStore(other)
            second.pin(PEER, "mac", "mac", b"b" * 32)
            second.remove(PEER)
            for failure in (PermissionError("unavailable"), None):
                with mock.patch.object(pl, "_gen_set", side_effect=failure):
                    self.assertEqual(store.load(), {})
                self.assertEqual(record.read_bytes(), original)
                self.assertEqual(FAKE_REGISTRY[PEER], "e" * 32)
            self.assertEqual(store.load()[PEER]["key"], bytes.fromhex("ab" * 32))
            self.assertEqual(FAKE_REGISTRY, {f"{local}:{PEER}": "e" * 32})
            with mock.patch.object(pl, "_gen_get", wraps=pl._gen_get) as query:
                self.assertIn(PEER, store.load())
                query.assert_called_once_with(f"{local}:{PEER}")
            store.remove(PEER)
            record.write_bytes(original)
            self.assertEqual(store.load(), {})

    def test_windows_legacy_mismatch_does_not_revoke_another_folder(self):
        _, record = self.trust_record()
        FAKE_REGISTRY[PEER] = "f" * 32
        with as_windows(mock.Mock(return_value=(ME, [ME]))):
            pl.load_identity(self.folder)
            self.assertEqual(pl.TrustStore(self.folder).load(), {})
            self.assertFalse(record.exists())
            self.assertEqual(FAKE_REGISTRY, {PEER: "f" * 32})

    def test_windows_interrupted_migration_cannot_restore_revoked_trust(self):
        _, record = self.trust_record()
        original = record.read_bytes()
        with as_windows(mock.Mock(return_value=(ME, [ME]))):
            pl.load_identity(self.folder)
            store = pl.TrustStore(self.folder)
            with mock.patch.object(pl, "_gen_delete", side_effect=PermissionError("unavailable")):
                self.assertEqual(store.load(), {})
            self.assertEqual(record.read_bytes(), original)
            self.assertIn(PEER, store.load())
            store.remove(PEER)
            record.write_bytes(original)
            self.assertEqual(store.load(), {})
            self.assertEqual(FAKE_REGISTRY, {})

    def test_windows_nested_exposure_revokes_the_scoped_record(self):
        store = pl.TrustStore(self.folder)
        record = store.dir / f"{PEER}.json"
        nested = self.folder / "other" / "nested"
        nested.mkdir(parents=True)
        with as_windows(mock.Mock(return_value=(ME, [ME]))):
            store.pin(PEER, "mac", "mac", b"a" * 32)
            original = record.read_bytes()
            record.rename(nested / record.name)

            def exposed(target):
                return (ME, [ME, OTHER]) if target == str(nested / record.name) else (ME, [ME])

            with mock.patch.object(pl, "_win_owner_and_allow_sids", exposed):
                pl._win_retire_exposed(self.folder)
            record.write_bytes(original)
            self.assertEqual(store.load(), {})

    def test_windows_remove_with_missing_primary_still_revokes(self):
        store = pl.TrustStore(self.folder)
        record = store.dir / f"{PEER}.json"
        with as_windows(mock.Mock(return_value=(ME, [ME]))):
            store.pin(PEER, "mac", "mac", b"a" * 32)
            original = record.read_bytes()
            (self.folder / pl.IDENTITY_FILE).unlink()
            store.remove(PEER)
            pl.restore_identity(self.folder)
            record.write_bytes(original)
            self.assertEqual(store.load(), {})

    def test_windows_unpair_unreadable_by_uuid(self):
        with as_windows(mock.Mock(return_value=(ME, [ME]))), mock.patch.object(pl, "_http") as send:
            link = pl.PeerLink(self.folder, "windows", "pc", lambda: {})
            link.store.pin(PEER, "mac", "mac", b"a" * 32)
            record = link.store.dir / f"{PEER}.json"
            original = record.read_bytes()
            link._seen[PEER] = {"name": "mac", "host": "mac"}
            with mock.patch.object(pl, "_win_unprotect", side_effect=OSError("profile unavailable")):
                with self.assertRaises(LookupError):
                    link.unpair("mac")
                self.assertIn(PEER, link.store.unreadable)
                peer = {"node": PEER, "name": "mac"}
                link._inbound[PEER] = {"peer": peer}
                link._outbound["pending"] = {"peer": peer, "expires": 1}
                hint = f"agiw unpair {PEER}"
                with self.subTest("snapshot"):
                    self.assertIn(hint, link.snapshot()["peers"][0]["error"])
                with self.subTest("invite"), self.assertRaisesRegex(PermissionError, hint):
                    link.invite("mac")
                with self.subTest("accept"), self.assertRaisesRegex(PermissionError, hint):
                    link.accept("mac", "123456")
                self.assertEqual(link.unpair(PEER), {"unpaired": PEER})
                self.assertEqual(link._pair_epoch[PEER], 1)
                self.assertFalse(link._inbound or link._outbound)
                self.assertFalse(record.exists())
                self.assertFalse(FAKE_REGISTRY)
            send.assert_not_called()
            record.write_bytes(original)
            self.assertEqual(link.trusted(), {})
            link.store.pin(PEER, "mac", "mac", b"b" * 32)
            self.assertIn(PEER, link.store.load())

    def test_windows_revocation_with_damaged_identity(self):
        for operation in ("remove", "quarantine", "restore"):
            for both in (False, True):
                with self.subTest(operation=operation, both=both):
                    self.check_damaged_identity(operation, both)

    def check_damaged_identity(self, operation, both):
        from agiw import cli

        FAKE_REGISTRY.clear()
        state = self.folder / f"{operation}-{both}"
        store = pl.TrustStore(state)
        record = store.dir / f"{PEER}.json"
        primary, backup = state / pl.IDENTITY_FILE, state / pl.IDENTITY_BACKUP
        with as_windows(mock.Mock(return_value=(ME, [ME]))):
            local = pl.load_identity(state)
            store.pin(PEER, "mac", "mac", b"a" * 32)
        original, identity = record.read_bytes(), backup.read_bytes()
        primary.write_bytes(b"{")
        if both:
            backup.write_bytes(b"{")
        # Keep unrelated peers, and other local identities when the backup identifies ours.
        keep = {f"{PEER}:{local}": "f" * 32}
        if not both:
            keep[f"{pl.uuidlib.uuid4()}:{PEER}"] = "d" * 32
        FAKE_REGISTRY.update(keep)
        FAKE_REGISTRY[PEER] = FAKE_REGISTRY[f"{local}:{PEER}"]

        def exposed(path):
            return (ME, [ME, OTHER]) if path == str(record) else (ME, [ME])

        with as_windows(exposed), mock.patch.object(cli, "hold_state_lock"):
            args = mock.Mock(state_dir=state)
            if operation == "remove":
                self.assertTrue(store.remove(PEER))
            elif operation == "quarantine":
                pl._win_retire_exposed(state)
            elif both:
                with self.assertRaisesRegex(cli.CliError, "neither"):
                    cli.cmd_restore_identity(args, mock.Mock())
                self.assertEqual(primary.read_bytes(), b"{")
            if operation != "restore":
                self.assertFalse(record.exists())
                self.assertEqual(FAKE_REGISTRY, keep)
            if both:
                backup.write_bytes(identity)
            self.assertEqual(cli.cmd_restore_identity(args, mock.Mock()), 0)
            self.assertEqual(pl.load_identity(state), local)
            self.assertFalse(record.exists())
            self.assertEqual(FAKE_REGISTRY, keep)
        record.write_bytes(original)
        with as_windows(mock.Mock(return_value=(ME, [ME]))):
            self.assertEqual(store.load(), {})

    def test_windows_dpapi_failure_preserves_pairing_until_retry(self):
        import ctypes

        record = self.folder / "trusted" / f"{PEER}.json"
        unprotect = pl._win_unprotect
        crypt = mock.Mock()
        crypt.CryptUnprotectData.return_value = False
        with as_windows(mock.Mock(return_value=(ME, [ME]))):
            link = pl.PeerLink(self.folder, "windows", "pc", lambda: {})
            store = link.store
            store.pin(PEER, "mac", "mac", b"a" * 32)
            original, registry = record.read_bytes(), FAKE_REGISTRY.copy()
            with (
                mock.patch.object(pl, "_win_api", return_value=(ctypes, None, None, None)),
                mock.patch.object(pl, "_win_crypt32", [crypt]),
                mock.patch.object(pl, "_win_unprotect", unprotect),
            ):
                self.assertEqual(store.load(), {})
                crypt.CryptUnprotectData.assert_called_once()
                self.assertTrue(record.exists())
                self.assertFalse(store.quarantined)
                row = link.snapshot()["peers"][0]
                self.assertEqual(row["state"], "unknown")
                self.assertIsNone(row["paired"])
                with self.assertRaises(PermissionError):
                    store.pin(PEER, "mac", "mac", b"b" * 32)
            self.assertEqual(record.read_bytes(), original)
            self.assertEqual(FAKE_REGISTRY, registry)
            self.assertEqual(store.load()[PEER]["key"], b"a" * 32)

    def test_owner_rights_preserves_tokens_trust_and_generations(self):
        private = mock.Mock(return_value=(ME, [ME, "S-1-3-4", pl._SYSTEM_SID, pl._ADMINS_SID]))
        store = pl.TrustStore(self.folder)
        with as_windows(private), mock.patch.object(pl, "_gen_revoke_all", side_effect=FAKE_REGISTRY.clear) as revoke:
            self.assertEqual(pl.load_control_token(self.folder), self.token)
            store.pin(PEER, "pc", "windows", b"k" * 32)
            record = self.folder / "trusted" / f"{PEER}.json"
            name = f"{pl.load_identity(self.folder)}:{PEER}"
            stored, generation = record.read_bytes(), FAKE_REGISTRY[name]
            for _ in range(2):
                self.assertEqual(store.load()[PEER]["key"], b"k" * 32)
                self.assertEqual(pl.load_control_token(self.folder), self.token)
            pl._win_tightened.clear()  # the next process must preserve the same private secrets
            self.assertEqual(pl.load_control_token(self.folder), self.token)
            self.assertEqual(store.load()[PEER]["key"], b"k" * 32)
            revoke.assert_not_called()
            self.assertEqual(record.read_bytes(), stored)
            self.assertEqual(FAKE_REGISTRY[name], generation)
            self.assertFalse(store.quarantined)

    def test_owner_rights_requires_the_current_account_to_own_the_object(self):
        for owner in (OTHER, pl._ADMINS_SID, pl._SYSTEM_SID):
            with self.subTest(owner=owner), as_windows(mock.Mock(return_value=(owner, ["S-1-3-4"]))) as run:
                with self.assertRaises(pl.LooseSecret):
                    pl._win_check_private(str(self.folder), "test folder")
                with self.assertRaises(PermissionError):
                    pl._restrict_dir(self.folder)
                run.assert_not_called()

    def test_owner_rights_does_not_accept_other_allow_sids(self):
        for other in (OTHER, EVERYONE, "S-1-5-32-545", "S-1-3-0"):
            with self.subTest(other=other), as_windows(mock.Mock(return_value=(ME, [ME, "S-1-3-4", other]))):
                with self.assertRaises(pl.LooseSecret):
                    pl._win_check_private(str(self.folder), "test folder")

    def test_owner_rights_does_not_cache_a_private_access_list(self):
        acl = [ME, "S-1-3-4"]
        with as_windows(lambda _target: (ME, list(acl))):
            self.assertEqual(unsealed(pl._read_private(self.secret).strip()), self.token)
            acl.append(EVERYONE)
            with self.assertRaises(pl.LooseSecret):
                pl._read_private(self.secret)

    def test_windows_rechecks_owner_and_dacl_on_every_secret_read(self):
        answers = [(ME, [ME, pl._SYSTEM_SID]), (ME, [ME, EVERYONE])]
        targets = []

        def security(target):
            targets.append(target)
            return answers[min(len(targets), len(answers)) - 1]

        with as_windows(security):
            self.assertEqual(unsealed(pl._read_private(self.secret).strip()), self.token)
            # Same file, inode and (creation-time) ctime; only the DACL changed, and it must be seen.
            with self.assertRaises(pl.LooseSecret):
                pl._read_private(self.secret)
        self.assertEqual(len(targets), 2)
        self.assertTrue(all(isinstance(t, int) for t in targets), "checked through the open handle, not the path")
        self.assertNotIn(str(self.secret), pl._verified)

    def test_windows_folder_is_rechecked_on_every_restrict_dir_call(self):
        acl = {"sids": [ME, pl._SYSTEM_SID, pl._ADMINS_SID]}
        targets = []

        def security(target):
            targets.append(target)
            return ME, list(acl["sids"])

        with as_windows(security) as run:
            pl._restrict_dir(self.folder)  # verified, secrets below checked, made exact once with icacls, read back
            pl._restrict_dir(self.folder)  # verified again: no cache and no second icacls
            self.assertEqual(run.call_count, 1)
            # By full path from the system folder, never a bare name that PATH or the working folder resolves.
            self.assertEqual(
                run.call_args.args[0],
                [ICACLS, str(self.folder), "/inheritance:r", "/grant:r", f"*{ME}:(OI)(CI)F", "/Q"],
            )
            self.assertEqual(run.call_args.kwargs["cwd"], SYSTEM32)
            self.assertEqual(targets, [str(self.folder), str(self.secret), str(self.folder), str(self.folder)])
            acl["sids"] = [ME, EVERYONE]  # widened; on Windows the inode and creation time stay the same
            with self.assertRaises(pl.LooseSecret):
                pl._restrict_dir(self.folder)  # icacls ran again, but the read-back still lists Everyone
            self.assertEqual(run.call_count, 2)
            self.assertFalse(self.secret.exists(), "the token was readable by Everyone, so it was deleted")

            def tighten(*_args, **_kwargs):
                acl["sids"] = [ME]
                return mock.Mock(returncode=0)

            run.side_effect = tighten
            pl._restrict_dir(self.folder)
            run.side_effect, run.return_value = None, mock.Mock(returncode=5)
            acl["sids"] = [ME, OTHER]
            with self.assertRaises(PermissionError):
                pl._restrict_dir(self.folder)  # a failing icacls is never taken for success
            calls = run.call_count
            with mock.patch.object(pl, "_win_system_dir", side_effect=PermissionError("no system folder")):
                with self.assertRaises(PermissionError):
                    pl._restrict_dir(self.folder)  # icacls is never looked up any other way
            self.assertEqual(run.call_count, calls)
        self.assertNotIn(str(self.folder), pl._verified)

    def test_windows_foreign_or_administrators_owner_is_refused(self):
        for owner in (OTHER, pl._ADMINS_SID, pl._SYSTEM_SID):
            with as_windows(mock.Mock(return_value=(owner, [ME]))) as run:
                with self.assertRaises(pl.LooseSecret, msg=owner):
                    pl._read_private(self.secret)
                with self.assertRaises(pl.LooseSecret, msg=owner):
                    pl._read_private(self.secret, secret=False)  # an owner can rewrite even the identity
                with self.assertRaises(PermissionError, msg=owner):
                    pl._restrict_dir(self.folder)
                with self.assertRaises(PermissionError, msg=owner):
                    pl.load_control_token(self.folder)
                run.assert_not_called()  # a foreign-owned folder is refused, never "fixed" with icacls
        self.assertEqual(unsealed(self.secret.read_text().strip()), self.token)
        # Our folder, but a token file someone else owns: rotated, never reused.
        with as_windows(lambda target: (ME, [ME]) if isinstance(target, str) else (OTHER, [ME])):
            fresh = pl.load_control_token(self.folder)
        self.assertNotEqual(fresh, self.token)
        self.assertEqual(unsealed(self.secret.read_text().strip()), fresh)

    def test_windows_null_dacl_and_reparse_points_are_refused(self):
        with as_windows(mock.Mock(return_value=(ME, None))) as run:
            with self.assertRaises(pl.LooseSecret):
                pl._read_private(self.secret)
            with self.assertRaises(pl.LooseSecret):
                pl._restrict_dir(self.folder)  # tightening was tried, but a NULL DACL read back is refused
            self.assertEqual(run.call_count, 1)
        reparse = mock.Mock(st_file_attributes=0x400, st_mode=stat.S_IFDIR | 0o700, st_ino=1, st_ctime_ns=1)
        with (
            as_windows(mock.Mock(return_value=(ME, [ME]))) as run,
            mock.patch.object(pl.os, "lstat", return_value=reparse),
        ):
            for attempt in (
                lambda: pl._restrict_dir(self.folder),
                lambda: pl._read_private(self.secret),
                lambda: pl._only_me(self.secret, False),
            ):
                with self.assertRaises(PermissionError) as caught:
                    attempt()
                self.assertIn("reparse point", str(caught.exception))
            run.assert_not_called()

    def test_windows_tightening_a_widened_folder_does_not_launder_its_secrets(self):
        acl = {"tight": False}

        def security(target):
            return (ME, [ME]) if acl["tight"] else (ME, [ME, EVERYONE])  # the file inherited Everyone too

        def icacls(*_args, **_kwargs):
            acl["tight"] = True  # re-inheritance strips Everyone from the files as well
            return mock.Mock(returncode=0)

        with as_windows(security) as run:
            run.side_effect = icacls
            pl._restrict_dir(self.folder)
            # It would look private now, but it was readable: it is gone from disk, not merely remembered.
            self.assertFalse(self.secret.exists())
            fresh = pl.load_control_token(self.folder)
            self.assertNotEqual(fresh, self.token)
            self.assertEqual(unsealed(pl._read_private(self.secret).strip()), fresh)

    def test_windows_widened_folder_retires_secrets_that_only_look_private(self):
        # Someone with write + WRITE_DAC on the folder writes their own token / trust record
        # into the victim-owned files, then sets each file's DACL to the victim only. Leaf metadata now looks
        # private, but the folder is still open, so nothing below it can be trusted.
        trusted, record = self.trust_record()
        attacker_token = "a" * 64
        self.secret.write_text(attacker_token + "\n")
        folders = {str(self.folder), str(trusted)}
        acl = {"tight": False}

        def security(target):
            if str(target) in folders and not acl["tight"]:
                return (ME, [ME, EVERYONE])  # the folder is still widened
            return (ME, [ME])  # every leaf was made to look private

        def icacls(*_args, **_kwargs):
            acl["tight"] = True
            return mock.Mock(returncode=0)

        with as_windows(security) as run:
            run.side_effect = icacls
            pl._restrict_dir(self.folder)
            fresh = pl.load_control_token(self.folder)
        self.assertNotEqual(fresh, attacker_token)
        self.assertFalse(record.exists())
        self.assertEqual(len(list(trusted.glob(f"{PEER}.json.quarantined-*"))), 1)

    def test_windows_case_variant_secrets_are_retired_from_a_widened_folder(self):
        # Windows opens 'Control-Token' and 'trusted/<UUID>.JSON' for the canonical names.
        trusted, record = self.trust_record()
        os.rename(self.secret, self.folder / "Control-Token.tmp")  # two steps: a case-only rename
        os.rename(self.folder / "Control-Token.tmp", self.folder / "Control-Token")
        upper = trusted / f"{PEER.upper()}.JSON"
        os.rename(record, trusted / "x.tmp")
        os.rename(trusted / "x.tmp", upper)
        acl = {"tight": False}

        def security(target):
            if not acl["tight"] and os.path.basename(str(target)).casefold() in (
                "",
                self.folder.name.casefold(),
                "trusted",
            ):
                return (ME, [ME, EVERYONE])
            return (ME, [ME])

        def icacls(*_args, **_kwargs):
            acl["tight"] = True
            return mock.Mock(returncode=0)

        with as_windows(security) as run:
            run.side_effect = icacls
            pl._restrict_dir(self.folder)
        names = {n.casefold() for n in os.listdir(self.folder)}
        self.assertNotIn("control-token", names, "the renamed token was retired")
        self.assertFalse(upper.exists())
        self.assertEqual(len([n for n in os.listdir(trusted) if ".quarantined-" in n]), 1)

    def test_windows_records_in_a_renamed_trust_folder_are_retired_too(self):
        # 'trusted' renamed to 'trust-container' (then given the 8.3 alias TRUSTED) must not
        # shelter its records from retirement.
        trusted, record = self.trust_record()
        moved = self.folder / "trust-container"
        os.rename(trusted, moved)
        acl = {"tight": False}

        def security(_target):
            return (ME, [ME]) if acl["tight"] else (ME, [ME, EVERYONE])

        def icacls(*_args, **_kwargs):
            acl["tight"] = True
            return mock.Mock(returncode=0)

        with as_windows(security) as run:
            run.side_effect = icacls
            pl._restrict_dir(self.folder)
        self.assertFalse((moved / f"{PEER}.json").exists())
        self.assertEqual(len([n for n in os.listdir(moved) if ".quarantined-" in n]), 1)

    def test_windows_secret_planted_before_the_folder_closes_is_retired_too(self):
        acl = {"tight": False}

        def security(target):
            return (ME, [ME]) if acl["tight"] else (ME, [ME, EVERYONE])

        def icacls(*_args, **_kwargs):
            # the other account drops a fresh token in between the first pass and the tightening
            self.secret.write_text("b" * 64 + "\n")
            acl["tight"] = True
            return mock.Mock(returncode=0)

        with as_windows(security) as run:
            run.side_effect = icacls
            pl._restrict_dir(self.folder)
        self.assertFalse(self.secret.exists(), "the planted token was retired by the second pass")

    def test_windows_private_folder_keeps_private_secrets(self):
        trusted, record = self.trust_record()

        def security(_target):
            return (ME, [ME])

        with as_windows(security):
            pl._restrict_dir(self.folder)
            self.assertEqual(pl.load_control_token(self.folder), self.token)
        self.assertTrue(record.exists(), "nothing was open, so nothing is retired")

    def test_windows_exposure_is_retired_on_disk_and_survives_a_restart(self):
        trusted, record = self.trust_record()
        acl = {"tight": False}

        def security(_target):
            # trusted/ inherits from the state folder, so tightening the state folder makes all of it look private
            return (ME, [ME]) if acl["tight"] else (ME, [ME, EVERYONE])

        def icacls(*_args, **_kwargs):
            acl["tight"] = True
            return mock.Mock(returncode=0)

        peers = self.folder / "peers.json"
        # Process 1: only the poll thread's snapshot write tightens the folder; nothing reads the token.
        with as_windows(security) as run:
            run.side_effect = icacls
            pl.write_snapshot(peers)({"peers": []})
            self.assertEqual(run.call_count, 1)
        self.assertTrue(acl["tight"] and peers.exists())
        self.assertFalse(self.secret.exists(), "the exposed token was deleted, not only noted in memory")
        self.assertFalse(record.exists())
        self.assertEqual(len(list(trusted.glob(f"{PEER}.json.quarantined-*"))), 1)
        self.assertEqual(pl.TrustStore(self.folder).quarantined, [PEER])
        # Process 2: a restart with nothing in memory (as_windows starts empty) and everything private now.
        with as_windows(security):
            fresh = pl.load_control_token(self.folder)
            self.assertEqual(pl.TrustStore(self.folder).load(), {})
        self.assertNotEqual(fresh, self.token)
        self.assertEqual(unsealed(self.secret.read_text().strip()), fresh)

    def test_windows_tightening_the_state_folder_retires_exposed_records_below_it(self):
        trusted, record = self.trust_record()
        outside = Path(tempfile.mkdtemp())
        (outside / "trusted").mkdir()
        elsewhere = outside / "trusted" / f"{PEER}.json"
        elsewhere.write_text(PEER_RECORD)
        try:
            (self.folder / "linked").symlink_to(outside, target_is_directory=True)
        except OSError:  # native Windows without the symlink privilege: the rest still runs
            pass
        acl = {"tight": False}

        def security(_target):
            return (ME, [ME]) if acl["tight"] else (ME, [ME, EVERYONE])

        def icacls(*_args, **_kwargs):
            acl["tight"] = True  # icacls on the state folder also re-inherits into trusted/ and its records
            return mock.Mock(returncode=0)

        store = pl.TrustStore(self.folder)
        with as_windows(security) as run:
            run.side_effect = icacls
            pl.load_control_token(self.folder)  # PeerLink.__init__ tightens the state folder before any trust read
            self.assertEqual(run.call_args_list[0].args[0][1], str(self.folder))
            self.assertEqual(store.load(), {})  # the record looks private now, but it was readable
        self.assertFalse(record.exists())
        self.assertEqual(store.quarantined, [PEER])
        self.assertTrue(elsewhere.exists(), "a link inside the state folder is never followed")
        self.assertEqual(list((outside / "trusted").glob("*.quarantined-*")), [])

    def test_windows_secret_that_cannot_be_retired_blocks_the_tightening(self):
        acl = {"tight": False}

        def security(_target):
            return (ME, [ME]) if acl["tight"] else (ME, [ME, EVERYONE])

        def icacls(*_args, **_kwargs):
            acl["tight"] = True
            return mock.Mock(returncode=0)

        with as_windows(security) as run:
            run.side_effect = icacls
            with mock.patch.object(pl.os, "unlink", side_effect=PermissionError("in use")):
                with self.assertRaises(PermissionError):
                    pl._restrict_dir(self.folder)
                with self.assertRaises(PermissionError):
                    pl.load_control_token(self.folder)
            run.assert_not_called()  # not tightened, so the exposure is still visible to the next attempt
            self.assertFalse(acl["tight"])
            self.assertEqual(unsealed(self.secret.read_text().strip()), self.token)
            fresh = pl.load_control_token(self.folder)  # retiring works now: deleted, tightened, replaced
            self.assertEqual(run.call_count, 1)
        self.assertNotEqual(fresh, self.token)

    def test_windows_exposed_trust_record_is_quarantined(self):
        trusted, record = self.trust_record()
        store = pl.TrustStore(self.folder)
        with as_windows(lambda target: (ME, [ME]) if isinstance(target, str) else (ME, [ME, OTHER])):
            self.assertEqual(store.load(), {})
        self.assertFalse(record.exists())
        self.assertEqual(store.quarantined, [PEER])
        FAKE_REGISTRY[PEER] = "f" * 32  # quarantine revoked the old generation; this is a fresh pairing
        record.write_text(
            json.dumps({**PEER_RECORD_PLAIN, "linkKey": sealed("ab" * 32 + ":" + "f" * 32, "agiw-peer link " + PEER)})
        )
        with as_windows(mock.Mock(return_value=(ME, [ME]))):
            pl.load_identity(self.folder)
            self.assertIn(PEER, store.load())

    def test_windows_unsealed_or_foreign_sealed_token_is_never_used(self):
        # A handle kept from before tightening can put back a file; it must not carry a
        # token the other account knows. Plain text, or a blob sealed by another account, is rotated away.
        private = mock.Mock(return_value=(ME, [ME]))
        for planted in ("a" * 64, sealed("b" * 64, "agiw-peer control-token", key=b"another account")):
            self.secret.write_text(planted + "\n")
            with as_windows(private):
                token = pl.load_control_token(self.folder)
            self.assertNotIn(token, ("a" * 64, "b" * 64))
            self.assertEqual(unsealed(self.secret.read_text().strip()), token)

    def test_windows_link_keys_are_sealed_and_bound_to_their_peer(self):
        private = mock.Mock(return_value=(ME, [ME]))
        store = pl.TrustStore(self.folder)
        with as_windows(private):
            store.pin(PEER, "pc", "windows", b"k" * 32)
            raw = json.loads((self.folder / "trusted" / f"{PEER}.json").read_text())
            self.assertTrue(raw["linkKey"].startswith(pl.SEAL_PREFIX))
            self.assertEqual(store.load()[PEER]["key"], b"k" * 32)
        other = "99999999-9999-4999-8999-999999999999"
        moved = {**raw, "nodeUuid": other}  # a valid blob, but sealed for PEER's record
        (self.folder / "trusted" / f"{other}.json").write_text(json.dumps(moved))
        plain = {**raw, "linkKey": "cd" * 32}
        (self.folder / "trusted" / f"{PEER}.json").write_text(json.dumps(plain))
        with as_windows(private):
            self.assertEqual(store.load(), {})
        names = os.listdir(self.folder / "trusted")
        self.assertEqual(len([n for n in names if ".quarantined-" in n]), 2)

    def test_windows_restored_record_after_unpair_or_quarantine_is_never_trusted(self):
        # A genuine sealed record, put back unchanged after unpairing or quarantine, must not
        # bring that trust back (its former peer still knows the link key).
        private = mock.Mock(return_value=(ME, [ME]))
        store = pl.TrustStore(self.folder)
        record = self.folder / "trusted" / f"{PEER}.json"
        with as_windows(private):
            store.pin(PEER, "pc", "windows", b"k" * 32)
            original = record.read_bytes()
            self.assertIn(PEER, store.load())
            store.remove(PEER)  # unpair
        record.write_bytes(original)  # the exact old file, restored through an old handle
        with as_windows(private):
            self.assertEqual(store.load(), {}, "revoked in the registry, so the restored record is refused")
            store.pin(PEER, "pc", "windows", b"k" * 32)
            fresh = record.read_bytes()
            self.assertIn(PEER, store.load())
        record.write_bytes(original)  # an older genuine record over a newer pairing
        with as_windows(private):
            self.assertEqual(store.load(), {}, "superseded generation")
        self.assertTrue(any(".quarantined-" in n for n in os.listdir(self.folder / "trusted")))
        self.assertEqual(FAKE_REGISTRY, {}, "quarantine revoked the generation too")
        self.assertNotEqual(fresh, original)

    def test_windows_record_hidden_under_another_name_is_revoked_by_a_widened_folder(self):
        # Rename trusted/<uuid>.json to stash.bin before the cleanup, put it back after.
        private = mock.Mock(return_value=(ME, [ME]))
        store = pl.TrustStore(self.folder)
        trusted = self.folder / "trusted"
        with as_windows(private):
            store.pin(PEER, "pc", "windows", b"k" * 32)
        os.rename(trusted / f"{PEER}.json", trusted / "stash.bin")
        acl = {"tight": False}

        def security(_target):
            return (ME, [ME]) if acl["tight"] else (ME, [ME, EVERYONE])

        def icacls(*_args, **_kwargs):
            acl["tight"] = True
            return mock.Mock(returncode=0)

        with as_windows(security) as run:
            run.side_effect = icacls
            pl._restrict_dir(self.folder)
        self.assertEqual(FAKE_REGISTRY, {}, "every pairing was revoked")
        os.rename(trusted / "stash.bin", trusted / f"{PEER}.json")  # restored through an old handle
        with as_windows(private):
            self.assertEqual(store.load(), {})

    def test_windows_failed_global_revocation_blocks_the_tightening(self):
        acl = {"tight": False}

        def security(_target):
            return (ME, [ME]) if acl["tight"] else (ME, [ME, EVERYONE])

        with as_windows(security) as run:
            with mock.patch.object(pl, "_gen_revoke_all", side_effect=PermissionError("registry denied")):
                with self.assertRaises(PermissionError):
                    pl._restrict_dir(self.folder)
            run.assert_not_called()

    def test_windows_unreadable_registry_gives_no_trust_but_keeps_the_record(self):
        private = mock.Mock(return_value=(ME, [ME]))
        store = pl.TrustStore(self.folder)
        with as_windows(private):
            store.pin(PEER, "pc", "windows", b"k" * 32)
            with mock.patch.object(pl, "_gen_get", side_effect=PermissionError("registry denied")):
                self.assertEqual(store.load(), {})
                self.assertEqual(store.registry_error, "PermissionError")
            self.assertTrue((self.folder / "trusted" / f"{PEER}.json").exists(), "not quarantined")
            self.assertIn(f"{pl.load_identity(self.folder)}:{PEER}", FAKE_REGISTRY, "not revoked")
            self.assertIn(PEER, store.load(), "trusted again once the registry answers")

    def test_windows_stale_load_cannot_revoke_a_newer_pairing(self):
        # Load reads the old record, someone unpairs and re-pairs, load must not quarantine the new one.
        private = mock.Mock(return_value=(ME, [ME]))
        store = pl.TrustStore(self.folder)
        with as_windows(private):
            store.pin(PEER, "pc", "windows", b"o" * 32)
            reading, proceed = pl.threading.Event(), pl.threading.Event()
            real_unseal = pl._unseal

            def slow_unseal(stored, purpose):
                reading.set()
                proceed.wait(2)
                return real_unseal(stored, purpose)

            def repair():
                reading.wait(2)
                store.remove(PEER)
                store.pin(PEER, "pc", "windows", b"n" * 32)

            other = pl.threading.Thread(target=repair)
            with mock.patch.object(pl, "_unseal", slow_unseal):
                other.start()
                loader = pl.threading.Thread(target=store.load)
                loader.start()
                time.sleep(0.3)
                proceed.set()
                loader.join(5)
            other.join(5)
            self.assertEqual(store.load()[PEER]["key"], b"n" * 32, "the newer pairing survived")

    @staticmethod
    def fake_winreg(values, fail_after=None, error=None):
        """A winreg stand-in: EnumValue(key, 0) returns the first remaining value, or raises OSError
        winerror 259 when none are left, or `error` once `fail_after` values were deleted."""
        deleted = []

        class Key:
            def __enter__(self):
                return self

            def __exit__(self, *exc):
                return False

        def enum_value(_key, index):
            if fail_after is not None and len(deleted) >= fail_after:
                raise error
            if index >= len(values):
                exc = OSError("no more data")
                exc.winerror = 259
                raise exc
            return (list(values)[index], "x" * 32, 1)

        def delete_value(_key, name):
            values.pop(name)
            deleted.append(name)

        return mock.Mock(
            HKEY_CURRENT_USER=0,
            KEY_QUERY_VALUE=1,
            KEY_SET_VALUE=2,
            OpenKey=lambda *a: Key(),
            EnumValue=enum_value,
            DeleteValue=delete_value,
        ), deleted

    def test_real_revoke_all_drains_every_value_and_stops_only_on_no_more_items(self):
        values = {PEER: "a" * 32, "99999999-9999-4999-8999-999999999999": "b" * 32}
        fake, deleted = self.fake_winreg(values)
        with mock.patch.object(pl.os, "name", "nt"), mock.patch.dict(sys.modules, {"winreg": fake}):
            pl._gen_revoke_all()
        self.assertEqual(values, {})
        self.assertEqual(len(deleted), 2)

    def test_real_revoke_all_propagates_other_errors_even_after_partial_progress(self):
        for fail_after in (0, 1):
            values = {PEER: "a" * 32, "99999999-9999-4999-8999-999999999999": "b" * 32}
            fake, _ = self.fake_winreg(values, fail_after=fail_after, error=PermissionError("access denied"))
            with mock.patch.object(pl.os, "name", "nt"), mock.patch.dict(sys.modules, {"winreg": fake}):
                with self.assertRaises(PermissionError):
                    pl._gen_revoke_all()
            self.assertEqual(len(values), 2 - fail_after, "the remaining generations were not claimed revoked")

    def test_windows_failed_enumeration_blocks_the_tightening(self):
        values = {PEER: "a" * 32}
        fake, _ = self.fake_winreg(values, fail_after=0, error=PermissionError("access denied"))

        def security(_target):
            return (ME, [ME, EVERYONE])

        real_revoke = pl._gen_revoke_all
        with (
            as_windows(security) as run,
            mock.patch.object(pl, "_gen_revoke_all", real_revoke),
            mock.patch.dict(sys.modules, {"winreg": fake}),
        ):
            with self.assertRaises(PermissionError):
                pl._restrict_dir(self.folder)
            run.assert_not_called()
        self.assertEqual(values, {PEER: "a" * 32})

    def test_windows_decision_to_revoke_is_taken_under_the_lock(self):
        # The folder's access list must be read after the lock is held.
        seen_locked = []

        def security(_target):
            seen_locked.append(pl._token_lock._is_owned())
            return (ME, [ME])

        with as_windows(security):
            pl._restrict_dir(self.folder)
        self.assertTrue(seen_locked and all(seen_locked))

    def test_windows_ace_parser_reads_allow_object_and_deny_entries(self):
        sid = bytes([1, 2, 0, 0, 0, 0, 0, 5]) + (32).to_bytes(4, "little") + (544).to_bytes(4, "little")
        mask, guid = (0x1F01FF).to_bytes(4, "little"), b"g" * 16

        def ace(kind, body):
            return bytes([kind, 0]) + (4 + len(body)).to_bytes(2, "little") + body

        def flags(value):
            return value.to_bytes(4, "little")

        self.assertEqual(pl._ace_allow_sid(ace(0x0, mask + sid)), sid)
        self.assertEqual(pl._ace_allow_sid(ace(0x9, mask + sid + b"condition")), sid)  # callback data follows
        self.assertEqual(pl._ace_allow_sid(ace(0x5, mask + flags(3) + guid + guid + sid)), sid)
        self.assertEqual(pl._ace_allow_sid(ace(0x5, mask + flags(2) + guid + sid)), sid)
        self.assertEqual(pl._ace_allow_sid(ace(0xB, mask + flags(0) + sid)), sid)
        for deny in (0x1, 0x6, 0xA, 0xC):
            self.assertIsNone(pl._ace_allow_sid(ace(deny, mask + sid)))
        for bad in (
            ace(0x4, mask + sid),
            ace(0x11, mask + sid),
            ace(0x0, mask + sid[:-1]),
            ace(0x0, mask),
            ace(0x5, mask + flags(1) + sid),
            ace(0x0, mask + b"\x02" + sid[1:]),
            b"\x00\x00",
            b"",
        ):
            with self.assertRaises(pl.LooseSecret, msg=bad.hex()):
                pl._ace_allow_sid(bad)

    @unittest.skipUnless(sys.platform == "darwin", "macOS keeps the (inode, ctime) cache")
    def test_macos_keeps_the_cache_until_permissions_change(self):
        state = Path(tempfile.mkdtemp())
        pl.load_control_token(state)
        path = state / "control-token"

        def listings(run):
            return sum(1 for call in run.call_args_list if call.args[0][:2] == ["/bin/ls", "-le"])

        with mock.patch.object(pl.subprocess, "run", wraps=pl.subprocess.run) as run:
            pl._read_private(path)
            pl._read_private(path)
            self.assertEqual(listings(run), 1)
            os.chmod(path, 0o600)  # a permission edit, even to the same mode, moves ctime: checked again
            pl._read_private(path)
            self.assertEqual(listings(run), 2)


class TrustFolder(PeerLinkCase):
    def test_repair_clears_only_that_peers_warning_after_write(self):
        with tempfile.TemporaryDirectory() as folder:
            store = pl.TrustStore(Path(folder))
            other = "11111111-1111-4111-8111-111111111111"
            with mock.patch.dict(pl._quarantined, {str(store.dir): [PEER, other, PEER]}):
                with mock.patch.object(pl, "_write_private", side_effect=PermissionError):
                    with self.assertRaises(PermissionError):
                        store.pin(PEER, "pc", "windows", b"x" * 32)
                self.assertEqual(store.quarantined, [PEER, other, PEER])
                store.pin(PEER, "pc", "windows", b"x" * 32)
                self.assertEqual(store.quarantined, [other])

    def test_trust_folder_is_validated_before_it_is_listed(self):
        state = Path(tempfile.mkdtemp())
        (state / "trusted").mkdir()
        store = pl.TrustStore(state)
        order = []
        real_listdir = os.listdir
        trusted = str(state / "trusted")

        def listdir(path="."):
            if str(path) == trusted:
                order.append("list")  # only listings of the trust folder itself count
            return real_listdir(path)

        def refuse(_directory):
            order.append("validate")
            raise PermissionError("not a private folder")

        with mock.patch.object(pl, "_restrict_dir", refuse), mock.patch.object(pl.os, "listdir", listdir):
            self.assertEqual(store.load(), {})
        self.assertEqual(order, ["validate"], "a folder that fails validation is never listed")
        order.clear()
        with (
            mock.patch.object(pl, "_restrict_dir", lambda _d: order.append("validate")),
            mock.patch.object(pl.os, "listdir", listdir),
        ):
            store.load()
        self.assertEqual(order, ["validate", "list"])
        fresh = Path(tempfile.mkdtemp())
        self.assertEqual(pl.TrustStore(fresh).load(), {})
        self.assertFalse((fresh / "trusted").exists(), "loading creates nothing")

    @unittest.skipIf(os.name == "nt", "POSIX symlinks")
    def test_symlinked_trust_folder_yields_no_trust_and_is_left_alone(self):
        elsewhere = Path(tempfile.mkdtemp())
        node = "99999999-9999-4999-8999-999999999999"
        record = elsewhere / f"{node}.json"
        pl._write_private(
            record, json.dumps({"nodeUuid": node, "name": "pc", "host": "windows", "linkKey": "cd" * 32, "pinnedAt": 1})
        )
        state = Path(tempfile.mkdtemp())
        os.symlink(elsewhere, state / "trusted")
        with mock.patch.object(pl.Path, "glob", side_effect=AssertionError("listed before validation")):
            self.assertEqual(pl.TrustStore(state).load(), {})
        self.assertTrue(record.exists())


class FinishRace(PeerLinkCase):
    def test_concurrent_identical_finishes_both_get_the_ack_and_pin_once(self):
        mac = Node(self, "mac", "example-mac")
        pc = Node(self, "windows", "winpc01")
        pc.hello_to(mac)
        mac.hello_to(pc)
        pin = mac.link.invite("winpc01")["pin"]
        invite_id = next(iter(mac.link._outbound))
        joiner = pl.Spake("joiner", pin, mac.link.me(), pc.link.me(), invite_id)
        code, reply = mac.link.on_start({**pc.link.me(), "invite": invite_id, "x": pl._hex(joiner.public)})
        self.assertEqual(code, 200)
        keys = joiner.finish(reply["y"])
        body = {"invite": invite_id, "attempt": reply["attempt"], "confirm": keys["joinerConfirm"]}

        inner = mac.link._lock
        first_out, second_out = pl.threading.Event(), pl.threading.Event()
        entries = {"first": 0, "second": 0}

        class Scheduled:
            """The link's own lock, with one rule: 'first' may not take it a second time until 'second'
            has held it once. A finish that looks up and transitions under two separate acquisitions
            lets 'second' miss the completion and answer 404; a single one cannot."""

            def __enter__(self):
                name = pl.threading.current_thread().name
                if name in entries:
                    entries[name] += 1
                    if name == "first" and entries[name] == 2:
                        second_out.wait(2)
                return inner.__enter__()

            def __exit__(self, *exc):
                result = inner.__exit__(*exc)
                name = pl.threading.current_thread().name
                if name in entries and entries[name] == 1:
                    (first_out if name == "first" else second_out).set()
                return result

        results = {}

        def finish(name):
            results[name] = mac.link.on_finish(dict(body))

        with (
            mock.patch.object(mac.link, "_lock", Scheduled()),
            mock.patch.object(mac.link.store, "pin", wraps=mac.link.store.pin) as pinned,
        ):
            first = pl.threading.Thread(target=finish, args=("first",), name="first", daemon=True)
            first.start()
            self.assertTrue(first_out.wait(2))
            second = pl.threading.Thread(target=finish, args=("second",), name="second", daemon=True)
            second.start()
            first.join(5)
            second.join(5)
        self.assertFalse(first.is_alive() or second.is_alive())
        authentic = (200, {"paired": True, "ack": keys["finishAck"]})
        self.assertEqual(results, {"first": authentic, "second": authentic})
        self.assertEqual(pinned.call_count, 1)
        self.assertIn(pc.link.node, mac.link.trusted())


class RepinGeneration(PeerLinkCase):
    """A Windows re-pin must not revoke the record on disk before its replacement is written."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.state = Path(folder.name)
        self.store = pl.TrustStore(self.state)

    def test_failed_repin_write_keeps_the_pairing(self):
        def private(target):
            return ME, [ME]

        with as_windows(private):
            self.store.pin(PEER, "peer", "linux", b"k" * 32)
            with mock.patch.object(pl, "_write_private", side_effect=OSError(28, "No space left on device")):
                with self.assertRaises(OSError):
                    self.store.pin(PEER, "peer", "linux", b"k" * 32)
            self.assertEqual(list(self.store.load()), [PEER])
            self.assertEqual(self.store.quarantined, [])

    def test_repin_does_not_bring_back_a_pairing_revoked_while_it_ran(self):
        def private(target):
            return ME, [ME]

        with as_windows(private):
            self.store.pin(PEER, "peer", "linux", b"k" * 32)
            real = pl._write_private

            def revoked_first(path, text):
                # Another process unpairs between the check and the write.
                pl._gen_delete(f"{pl.load_identity(self.state)}:{PEER}")
                real(path, text)

            with mock.patch.object(pl, "_write_private", revoked_first):
                self.store.pin(PEER, "peer", "linux", b"k" * 32)
            self.assertEqual(self.store.load(), {})


class RepinRevokedAfterLoad(PeerLinkCase):
    """Another process revokes between a re-pin's load and its read of the generation."""

    def repin_after(self, other_process):
        def private(target):
            return ME, [ME]

        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        store, other = pl.TrustStore(Path(folder.name)), pl.TrustStore(Path(folder.name))
        with as_windows(private):
            store.pin(PEER, "peer", "linux", b"k" * 32)
            real = store.load

            def load():
                pins = real()
                other_process(other)
                return pins

            with mock.patch.object(store, "load", load):
                with self.assertRaises(PermissionError):
                    store.pin(PEER, "peer", "linux", b"k" * 32)
            return {node: pin["key"] for node, pin in other.load().items()}

    def test_an_unpair_after_the_load_stays_revoked(self):
        self.assertEqual(self.repin_after(lambda other: other.remove(PEER)), {})

    def test_a_new_pairing_made_after_the_load_is_not_overwritten(self):
        def repaired(other):
            other.remove(PEER)
            other.pin(PEER, "peer", "linux", b"n" * 32)

        self.assertEqual(self.repin_after(repaired), {PEER: b"n" * 32})


class UnpairPending(PeerLinkCase):
    """unpair also cancels a pairing that is not saved yet, and the in-flight exchange then fails closed."""

    def setUp(self):
        self.mac = Node(self, "mac", "example-mac")
        self.pc = Node(self, "windows", "winpc01")
        self.pc.hello_to(self.mac)
        self.mac.hello_to(self.pc)

    def started(self):
        pin = self.mac.link.invite("winpc01")["pin"]
        invite_id = next(iter(self.mac.link._outbound))
        joiner = pl.Spake("joiner", pin, self.mac.link.me(), self.pc.link.me(), invite_id)
        code, reply = self.mac.link.on_start({**self.pc.link.me(), "invite": invite_id, "x": pl._hex(joiner.public)})
        self.assertEqual(code, 200)
        keys = joiner.finish(reply["y"])
        return {"invite": invite_id, "attempt": reply["attempt"], "confirm": keys["joinerConfirm"]}

    def test_cancel_outbound_invite_by_name_or_node_retires_the_pin(self):
        for peer in ("winpc01", self.pc.link.node):
            pin = self.mac.link.invite("winpc01")["pin"]
            self.assertEqual(len(self.mac.link.snapshot()["invitesShowingPin"]), 1)
            self.assertEqual(self.mac.link.unpair(peer), {"cancelled": self.pc.link.node})
            self.assertEqual(self.mac.link.snapshot()["invitesShowingPin"], [])
            with self.assertRaises(ConnectionError):
                self.pc.link.accept("example-mac", pin)  # /pair/start answers 404: the PIN is gone
        self.assertEqual(self.mac.link.trusted(), {})
        self.assertEqual(self.pc.link.trusted(), {})

    def test_cancel_after_start_makes_the_finish_fail(self):
        body = self.started()
        self.assertEqual(self.mac.link.unpair("winpc01"), {"cancelled": self.pc.link.node})
        self.assertEqual(self.mac.link.on_finish(dict(body))[0], 404)
        self.assertEqual(self.mac.link.trusted(), {})

    def test_cancel_inbound_invite(self):
        pin = self.mac.link.invite("winpc01")["pin"]
        self.assertTrue(self.pc.link.snapshot()["peers"][0]["inviteWaiting"])
        self.assertEqual(self.pc.link.unpair("example-mac"), {"cancelled": self.mac.link.node})
        self.assertFalse(self.pc.link.snapshot()["peers"][0]["inviteWaiting"])
        with self.assertRaises(LookupError):
            self.pc.link.accept("example-mac", pin)
        self.assertEqual(self.pc.link.trusted(), {})

    def test_cancel_inbound_invite_while_accept_is_in_flight_pins_nothing_here(self):
        pin = self.mac.link.invite("winpc01")["pin"]
        real_http = pl._http

        def http(address, port, method, path, *rest):
            reply = real_http(address, port, method, path, *rest)
            if path.endswith("/pair/finish"):
                self.pc.link.unpair("example-mac")
            return reply

        with mock.patch.object(pl, "_http", http):
            with self.assertRaises(PermissionError):
                self.pc.link.accept("example-mac", pin)
        self.assertEqual(self.pc.link.trusted(), {})

    def test_cancel_completed_exchange_before_save_pins_nothing(self):
        body = self.started()
        link, node, results = self.mac.link, self.pc.link.node, []
        with mock.patch.object(link.store, "pin", wraps=link.store.pin) as pinned:
            with pl._token_lock:  # on_finish decides, then waits here before it writes
                worker = pl.threading.Thread(target=lambda: results.append(link.on_finish(dict(body))), daemon=True)
                worker.start()
                deadline = time.monotonic() + 5
                while not link._completed:
                    self.assertLess(time.monotonic(), deadline, "on_finish never took the invite")
                    time.sleep(0.005)
                # A decided inviter save is a pairing about to exist: unpair reports and revokes it.
                self.assertEqual(link.unpair("winpc01"), {"unpaired": node})
            worker.join(10)
        self.assertFalse(worker.is_alive())
        self.assertEqual(link._pair_epoch.get(node), 1)
        self.assertEqual(results[0][0], 409)
        self.assertEqual(pinned.call_count, 0)
        self.assertEqual(link._completed, {})
        self.assertEqual(link.trusted(), {})
        self.assertEqual(link.store.load(), {})
        self.assertEqual(link.on_finish(dict(body))[0], 404)  # a retry finds nothing either

    def test_unknown_peer_still_raises_the_same_lookup_error(self):
        self.mac.link.invite("winpc01")
        with self.assertRaises(LookupError) as raised:
            self.mac.link.unpair("nobody")
        self.assertEqual(str(raised.exception), "no single paired machine matches 'nobody'")
        self.assertEqual(len(self.mac.link.snapshot()["invitesShowingPin"]), 1)

    def test_trusted_unpair_is_unchanged(self):
        pair(self, self.mac, self.pc)
        self.assertEqual(self.mac.link.unpair("winpc01"), {"unpaired": self.pc.link.node})
        self.assertEqual(self.mac.link.trusted(), {})
        with self.assertRaises(LookupError):
            self.mac.link.unpair("winpc01")

    def test_cli_reports_a_cancelled_pending_pairing(self):
        args = mock.Mock(state_dir=self.mac.dir, status_port=1, peer="winpc01")
        for doc, line in (
            ({"cancelled": "n1"}, "cancelled the pending pairing with n1\n"),
            ({"unpaired": "n1"}, "unpaired n1\n"),
        ):
            with mock.patch.object(pl, "_control", return_value=doc), mock.patch("sys.stdout") as out:
                self.assertEqual(pl._cmd_unpair(args), 0)
            self.assertEqual("".join(c.args[0] for c in out.write.call_args_list), line)


class InviterSaveOutsideLock(PeerLinkCase):
    """The inviter's finish writes the trust record without holding the link lock. The link is never
    started, so no socket is opened; the trust store is the real one in a temporary folder."""

    INVITE = "b" * 32
    KEYS = {"joinerConfirm": "c" * 64, "finishAck": "d" * 64, "link": b"e" * 32}
    REVOKED = (409, {"error": "pairing was revoked before it could be saved"})

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        state = Path(folder.name)
        if os.name == "nt" and hasattr(self, "registry_path"):
            self.register_node_directory(state)
        self.link = pl.PeerLink(state, "mac", "example-mac", lambda: status("mac"), status_port=0, beacon_port=0)
        self.link._outbound[self.INVITE] = {
            "id": self.INVITE,
            "expires": self.link.clock() + 60,
            "attempt": "f" * 32,
            "spake": dict(self.KEYS),
            "peer": {"node": PEER, "name": "pc", "host": "windows"},
        }
        self.body = {"invite": self.INVITE, "attempt": "f" * 32, "confirm": self.KEYS["joinerConfirm"]}
        self.acked = (200, {"paired": True, "ack": self.KEYS["finishAck"]})
        self.entered, self.release = pl.threading.Event(), pl.threading.Event()
        self.pin_calls, self.results, self.workers = [], {}, []
        real_pin = self.link.store.pin

        def blocked_pin(*args):
            self.pin_calls.append(args)
            self.entered.set()
            self.assertTrue(self.release.wait(10), "the test never released the save")
            return real_pin(*args)

        patch = mock.patch.object(self.link.store, "pin", blocked_pin)
        patch.start()
        self.addCleanup(patch.stop)
        self.addCleanup(self.finish_workers)

    def spawn(self, name, call):
        def run():
            try:
                self.results[name] = call()
            except Exception as exc:  # kept as the result, so the test's assertion on it reports it
                self.results[name] = exc

        worker = pl.threading.Thread(target=run, name=name, daemon=True)
        self.workers.append(worker)
        worker.start()
        return worker

    def finish_workers(self):
        self.release.set()
        for worker in self.workers:
            worker.join(10)
        self.assertFalse([w.name for w in self.workers if w.is_alive()])

    def warm_trust_cache(self):
        # trusted() reloads through _token_lock, which the save holds: that stall is a known residual and
        # is not what these tests measure. A warm cache keeps readers on the link lock alone.
        self.link._trusted_cache = (time.monotonic() + 3600, self.link.store.load())

    def start_blocked_finish(self):
        self.spawn("finish", lambda: self.link.on_finish(dict(self.body)))
        self.assertTrue(self.entered.wait(5), "the inviter save never started")

    def wait_for(self, condition, message):
        deadline = time.monotonic() + 5
        while not condition():
            self.assertLess(time.monotonic(), deadline, message)
            time.sleep(0.005)

    def link_lock_held_elsewhere(self):
        if self.link._lock.acquire(blocking=False):
            self.link._lock.release()
            return False
        return True

    def test_snapshot_completes_while_the_inviter_save_is_blocked(self):
        self.warm_trust_cache()
        self.link.handle_datagram(pl.make_hello(PEER, "windows", "pc", 8768, time.time()), "192.168.1.2")
        self.start_blocked_finish()
        self.assertFalse(self.link_lock_held_elsewhere(), "the save holds the link lock")
        reader = self.spawn("reader", self.link.snapshot)
        reader.join(2)
        self.assertFalse(reader.is_alive(), "snapshot waited for the trust save")
        row = next(r for r in self.results["reader"]["peers"] if r["node"] == PEER)
        self.assertFalse(row["paired"], "a save still in flight is not a pairing yet")
        self.assertEqual(self.link.nonces_for(PEER).limit, 512)  # another link-lock user, same thread
        self.finish_workers()
        self.assertEqual(self.results["finish"], self.acked)
        self.assertEqual(self.link.trusted()[PEER]["key"], self.KEYS["link"])
        self.assertTrue(self.link.snapshot()["peers"][0]["paired"])

    def unpair_during_the_blocked_save(self, peer, warm):
        if warm:
            self.warm_trust_cache()
        self.start_blocked_finish()
        self.spawn("unpair", lambda: self.link.unpair(peer))
        # unpair now waits (on the trust folder) with the link lock held, so it is ordered after the write
        # and before the finish can look again.
        self.wait_for(self.link_lock_held_elsewhere, "unpair never reached the link lock")
        self.finish_workers()
        self.assertEqual(self.results["unpair"], {"unpaired": PEER})
        self.assertEqual(self.results["finish"], self.REVOKED)
        self.assertEqual(len(self.pin_calls), 1)
        self.assertNotIn(PEER, self.link.trusted())
        self.assertEqual(self.link.store.load(), {})
        self.assertFalse((self.link.store.dir / f"{PEER}.json").exists())
        self.assertEqual(self.link._completed, {})
        self.assertNotEqual(self.link.on_finish(dict(self.body))[0], 200, "a later retry revived the pairing")
        self.assertEqual(self.link.store.load(), {})

    def test_unpair_during_the_blocked_save_revokes_it(self):
        self.unpair_during_the_blocked_save(PEER, warm=True)
        self.assertEqual(self.link._pair_epoch, {PEER: 1})

    def test_unpair_by_name_with_a_cold_trust_cache_revokes_the_blocked_save(self):
        self.unpair_during_the_blocked_save("pc", warm=False)

    def test_unpair_before_the_write_starts_means_nothing_is_written(self):
        with pl._token_lock:  # the finish passes its decision, then waits here before writing
            self.spawn("finish", lambda: self.link.on_finish(dict(self.body)))
            self.wait_for(lambda: self.INVITE in self.link._completed, "the finish never took the invite")
            self.assertEqual(self.link.unpair(PEER), {"unpaired": PEER})
        self.finish_workers()
        self.assertEqual(self.results["finish"], self.REVOKED)
        self.assertEqual(self.pin_calls, [])
        self.assertEqual(self.link.store.load(), {})

    def test_a_revoked_save_leaves_a_newer_pairing_alone(self):
        self.start_blocked_finish()
        done = self.link._completed[self.INVITE]
        newer = {**PEER_RECORD_PLAIN, "key": b"n" * 32}
        with (
            mock.patch.object(self.link.store, "load", return_value={PEER: newer}),
            mock.patch.object(self.link.store, "remove") as remove,
        ):
            with self.link._lock:
                self.link._pair_epoch[PEER] = done["epoch"] + 1
                del self.link._completed[self.INVITE]
            self.finish_workers()
            self.assertEqual(self.results["finish"], self.REVOKED)
            remove.assert_not_called()

    def retry_waiting_on_the_blocked_save(self):
        self.start_blocked_finish()
        done = self.link._completed[self.INVITE]
        waiting, real_wait = pl.threading.Event(), done["saved"].wait

        def wait(timeout):
            waiting.set()
            return real_wait(timeout)

        patch = mock.patch.object(done["saved"], "wait", wait)
        patch.start()
        self.addCleanup(patch.stop)
        self.spawn("retry", lambda: self.link.on_finish(dict(self.body)))
        self.assertTrue(waiting.wait(5), "the retry did not wait for the first finish")
        self.assertNotIn("retry", self.results, "a retry answered before the save finished")

    def test_retry_during_the_blocked_save_is_idempotent(self):
        self.retry_waiting_on_the_blocked_save()
        self.finish_workers()
        self.assertEqual(self.results, {"finish": self.acked, "retry": self.acked})
        self.assertEqual(len(self.pin_calls), 1)
        self.assertEqual(self.link.trusted()[PEER]["key"], self.KEYS["link"])

    def test_retry_during_a_revoked_save_is_never_acked(self):
        self.warm_trust_cache()
        self.retry_waiting_on_the_blocked_save()
        self.spawn("unpair", lambda: self.link.unpair(PEER))
        self.wait_for(self.link_lock_held_elsewhere, "unpair never reached the link lock")
        self.finish_workers()
        self.assertEqual(self.results["unpair"], {"unpaired": PEER})
        self.assertEqual(self.results["finish"], self.REVOKED)
        code, reply = self.results["retry"]
        self.assertEqual(code, 409)
        self.assertNotIn("ack", reply)
        self.assertEqual(len(self.pin_calls), 1)
        self.assertEqual(self.link.store.load(), {})


class CaseVariants(PeerLinkCase):
    """A default macOS volume and Windows are case-insensitive: a planted case variant opens for the canonical
    name. Variants are never written by this code, so they are never used."""

    def test_case_variant_control_token_is_not_used(self):
        state = Path(tempfile.mkdtemp())
        planted = "c" * 64
        variant = state / "Control-Token"
        fd = os.open(variant, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "w") as handle:
            handle.write(planted + "\n")
        token = pl.load_control_token(state)
        self.assertNotEqual(token, planted)
        self.assertEqual([n for n in os.listdir(state) if n.casefold() == "control-token"], ["control-token"])

    def test_case_variant_trust_folder_or_record_yields_no_trust(self):
        mac = Node(self, "mac", "example-mac")
        pc = Node(self, "windows", "winpc01")
        pair(self, mac, pc)
        trusted = mac.dir / "trusted"
        record = trusted / f"{pc.link.node}.json"
        os.rename(record, trusted / "x.tmp")
        os.rename(trusted / "x.tmp", trusted / f"{pc.link.node.upper()}.JSON")
        self.assertEqual(pl.TrustStore(mac.dir).load(), {})
        self.assertTrue(any(".quarantined-" in n for n in os.listdir(trusted)))
        other = Node(self, "mac", "m2")
        pair(self, other, pc)
        os.rename(other.dir / "trusted", other.dir / "t.tmp")
        os.rename(other.dir / "t.tmp", other.dir / "TRUSTED")
        self.assertEqual(pl.TrustStore(other.dir).load(), {}, "a case-variant trust folder is never read")

    def test_trust_folder_whose_stored_name_differs_yields_no_trust_and_refuses_pins(self):
        # Simulates Windows resolving 'trusted' through an 8.3 alias to a folder stored under another name.
        mac = Node(self, "mac", "example-mac")
        pc = Node(self, "windows", "winpc01")
        pair(self, mac, pc)
        store = pl.TrustStore(mac.dir)
        real = pl.os.path.realpath
        alias = str(mac.dir / "trusted")

        def realpath(path, *a, **k):
            resolved = real(path, *a, **k)
            return os.path.join(os.path.dirname(resolved), "trust-container") if resolved == real(alias) else resolved

        with mock.patch.object(pl.os.path, "realpath", realpath):
            self.assertEqual(store.load(), {})
            with self.assertRaises(PermissionError):
                store.pin("12345678-1234-4234-8234-123456789abc", "x", "windows", b"k" * 32)
        self.assertFalse((mac.dir / "trusted" / "12345678-1234-4234-8234-123456789abc.json").exists())

    def test_pin_never_touches_a_linked_trust_folder(self):
        state = Path(tempfile.mkdtemp())
        outside = Path(tempfile.mkdtemp())
        node = "12345678-1234-4234-8234-123456789abc"
        victim = outside / f"{node.upper()}.JSON"
        victim.write_text("someone else's file")
        os.symlink(outside, state / "trusted")
        with self.assertRaises(PermissionError):
            pl.TrustStore(state).pin(node, "pc", "windows", b"k" * 32)
        self.assertTrue(victim.exists(), "nothing outside the trust store was listed or deleted")
        self.assertEqual(os.listdir(outside), [victim.name])

    def test_pairing_into_a_case_variant_trust_folder_fails_loudly(self):
        state = Path(tempfile.mkdtemp())
        (state / "TRUSTED").mkdir(mode=0o700)
        with self.assertRaises(PermissionError):
            pl.TrustStore(state).pin("12345678-1234-4234-8234-123456789abc", "pc", "windows", b"k" * 32)
        self.assertEqual(sorted(os.listdir(state / "TRUSTED")), [], "nothing was written that load() would refuse")

    def test_pin_clears_a_planted_case_variant_first(self):
        state = Path(tempfile.mkdtemp())
        store = pl.TrustStore(state)
        node = "12345678-1234-4234-8234-123456789abc"
        (state / "trusted").mkdir(mode=0o700)
        planted = state / "trusted" / f"{node.upper()}.JSON"
        fd = os.open(planted, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "w") as handle:
            handle.write("{}")
        store.pin(node, "pc", "windows", b"k" * 32)
        self.assertEqual(sorted(os.listdir(state / "trusted")), [f"{node}.json"])
        self.assertIn(node, store.load())


class StatusDocs(PeerLinkCase):
    def test_both_shapes_and_rejections(self):
        self.assertEqual(pl.validate_status(status("windows"), "windows")["host"], "windows")
        presence = {**status("x"), "kind": "agiw-peer", "host": "winpc01", "platform": "windows"}
        self.assertEqual(pl.validate_status(presence, "windows")["host"], "winpc01")
        for doc in (
            status("mac"),
            status("windows", "running"),
            {**status("windows"), "schemaVersion": 2},
            {**status("windows"), "models": [{}] * 33},
            [],
            {**presence, "platform": "mac"},
        ):
            with self.assertRaises(ValueError):
                pl.validate_status(doc, "windows")

    def test_stale_status_file_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "s.json"
            path.write_text(json.dumps(status("windows")))
            self.assertEqual(pl.file_status(path)()["host"], "windows")
            old = time.time() - 60
            os.utime(path, (old, old))
            with self.assertRaises(ValueError):
                pl.file_status(path)()


peer_link = pl


class StatusStrictnessTests(unittest.TestCase):
    def doc(self, **extra):
        return {"schemaVersion": 1, "host": "windows", "observedAt": "2026-11-07T00:00:00Z", "models": [], **extra}

    def test_schema_version_must_be_the_integer_one(self):
        peer_link.validate_status(self.doc(), "windows")
        for odd in (True, 1.0, "1", 2, None):
            with self.assertRaises(ValueError, msg=repr(odd)):
                peer_link.validate_status(self.doc(schemaVersion=odd), "windows")

    def test_duplicate_keys_are_refused(self):
        with self.assertRaises(ValueError):
            peer_link.strict_json('{"health": "down", "health": "ok"}')
        with self.assertRaises(ValueError):
            peer_link.strict_json('{"a": {"x": 1, "x": 2}}')
        self.assertEqual(peer_link.strict_json('{"a": 1, "b": {"a": 2}}'), {"a": 1, "b": {"a": 2}})

    def test_component_free_text_never_crosses(self):
        out = peer_link.project_status(
            self.doc(
                components=[
                    {
                        "id": "nisi",
                        "label": "/Users/someone",
                        "state": "ready",
                        "detail": "edit pair /Users/someone/secret",
                    },
                    {"id": "nisi", "state": "ready"},
                    {
                        "id": "jev",
                        "state": "configured",
                        "detail": "Jev opted in on this Mac (key never read or shared)",
                    },
                    {"id": "pair", "state": "ready", "detail": "x"},
                ]
            )
        )
        self.assertEqual(
            out["components"],
            [
                {"id": "nisi", "label": "Nisi route adapter", "state": "ready"},
                {
                    "id": "jev",
                    "label": "Jev",
                    "state": "configured",
                    "detail": "Jev opted in on this Mac (key never read or shared)",
                },
            ],
        )
        self.assertNotIn("/Users", json.dumps(out))
        odd = peer_link.project_status(self.doc(components=[{"id": "jev", "state": "Has a Space /x"}]))
        self.assertEqual(odd["components"], [{"id": "jev", "label": "Jev"}])

    def test_unknown_state_or_odd_id_never_breaks_the_projection(self):
        out = peer_link.project_status(
            self.doc(
                components=[
                    {"id": "nisi", "state": "idle"},
                    {"id": ["jev"], "state": "ready"},
                    {"id": "jev", "state": "error", "detail": None},
                ]
            )
        )
        self.assertEqual(
            out["components"],
            [
                {"id": "nisi", "label": "Nisi route adapter", "state": "idle"},
                {"id": "jev", "label": "Jev", "state": "error"},
            ],
        )

    def test_duplicate_key_error_does_not_echo_the_key(self):
        with self.assertRaises(ValueError) as caught:
            peer_link.strict_json('{"PEER-CHOSEN-TEXT": 1, "PEER-CHOSEN-TEXT": 2}')
        self.assertNotIn("PEER-CHOSEN", str(caught.exception))

    def test_negative_model_numbers_are_dropped(self):
        out = peer_link.project_status(
            self.doc(
                models=[
                    {"id": "m", "loadedState": "loaded", "slotsBusy": -1, "slotsTotal": 2, "liveTokensPerSecond": -3.0}
                ]
            )
        )
        self.assertEqual(out["models"], [{"id": "m", "loadedState": "loaded", "slotsTotal": 2}])


if __name__ == "__main__":
    unittest.main()
