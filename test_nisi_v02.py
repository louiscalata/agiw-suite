import test_support.posix_only  # noqa: F401  (skips this module on Windows)

# isort: split
import datetime as dt
import hashlib
import json
import os
import signal
import stat
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

import nisi_v02
from test_support.fixture_permissions import private_mkdir

COMMIT = "a1e3ca5aa42ddf65c8314b3a1de5f22ff069a71f"
NOW = dt.datetime(2026, 9, 25, 12, tzinfo=dt.timezone.utc).timestamp()


def write(path: Path, contents: bytes) -> str:
    private_mkdir(path.parent)
    path.write_bytes(contents)
    path.chmod(0o600)
    return hashlib.sha256(contents).hexdigest()


def fixture(home: Path) -> tuple[Path, Path, Path]:
    base = home / ".local/share/nisi-runtime"
    runtime = base / COMMIT
    archive_hash = write(base / f"{COMMIT}.tar", b"private test archive")
    runtime_files = {
        "package.json": json.dumps({"name": "nisi", "version": "0.2.0-private.0", "private": True}).encode(),
        "workflow/contracts.mjs": b"contracts fixture",
        "adapters/local-chat.mjs": b"local fixture",
        "hosts/local-models/opencode-orchestration-v1.mjs": b"host fixture",
    }
    pins = {name: write(runtime / name, content) for name, content in runtime_files.items()}
    write(
        runtime / "INSTALL-MANIFEST.json",
        json.dumps({"commit": COMMIT, "archiveSha256": archive_hash, "files": pins}).encode(),
    )
    hosts = {}
    for name, relative in nisi_v02._HOST_FILES.items():
        path = home / relative
        hosts[name] = {"installedPath": str(path), "afterSha256": write(path, name.encode())}
    receipt = base / f"rollback-{COMMIT[:8]}-fixture/receipt.json"
    write(
        receipt,
        json.dumps(
            {
                "commit": COMMIT,
                "runtimeRoot": str(runtime),
                "runtimeArchiveSha256": archive_hash,
                "status": "VERIFIED",
                "verifiedAt": "2026-09-24T12:00:00Z",
                "routedAt": "2026-09-24T11:55:00Z",
                "files": hosts,
                "verification": {
                    "work": {"status": "RESPONSE_VALIDATED", "prompt": "SECRET"},
                    "validation": {
                        "contract": "PASS",
                        "syntax": "PASS",
                        "tests": "NOT_RUN",
                        "certification": "NOT_RUN",
                        "accepted": False,
                        "candidate": "SECRET",
                    },
                },
            }
        ).encode(),
    )
    return runtime, receipt, base


def listed_model(runtime_id="opencode.local", model_id="m"):
    return {
        "runtimeId": runtime_id,
        "modelId": model_id,
        "displayName": "Model",
        "type": "llm",
        "sizeBytes": 123,
        "reportedDigest": None,
        "presence": "PROVIDER_LISTED",
        "loadedState": "REPORTED_NOT_LOADED",
        "instanceIds": [],
        "locality": "NOT_VERIFIED",
        "inference": "NOT_TESTED",
        "license": "NOT_REVIEWED",
        "providerFee": "UNKNOWN",
        "useAuthorization": "NONE",
    }


def runtime_row(runtime_id="opencode.local", status="LISTED", models=None):
    return {
        "runtimeId": runtime_id,
        "provider": "lmstudio-v1",
        "endpoint": "http://127.0.0.1:1234/api/v1/models",
        "status": status,
        "code": None if status == "LISTED" else "INVENTORY_UNAVAILABLE",
        "responseSha256": "a" * 64 if status == "LISTED" else None,
        "models": [listed_model(runtime_id)]
        if models is None and status == "LISTED"
        else []
        if models is None
        else models,
    }


def bridge_envelope(rows, status="LISTED"):
    return {
        "kind": "codemode.nisi.bridge.v1",
        "operation": "status",
        "status": "RETURNED",
        "recoveryRequired": False,
        "result": {
            "schemaVersion": 1,
            "scope": "REGISTERED_RUNTIME_INVENTORY_ONLY",
            "status": status,
            "runtimes": rows,
        },
    }


GENERATION = "4bbabe71f193500183827ca4772518eede4ad426"


def generation_fixture(home: Path) -> tuple[Path, Path, Path]:
    """A schema-2 runtime generation (no commit, no archive) and a v2 activation receipt."""
    base = home / ".local/share/nisi-runtime"
    runtime = base / GENERATION
    runtime_files = {
        "package.json": json.dumps({"name": "nisi", "version": "0.2.0-private.0", "private": True}).encode(),
        "workflow/contracts.mjs": b"contracts fixture",
        "adapters/local-chat.mjs": b"local fixture",
        "hosts/local-models/opencode-orchestration-v1.mjs": b"host fixture",
        "hosts/local-models/output-budget.mjs": b"budget fixture",
    }
    pins = {name: write(runtime / name, content) for name, content in runtime_files.items()}
    manifest_sha = write(
        runtime / "INSTALL-MANIFEST.json",
        json.dumps(
            {
                "kind": "nisi.runtime.local-review-evidence.v1",
                "schemaVersion": 2,
                "generation": GENERATION,
                "commit": None,
                "archiveSha256": None,
                "files": pins,
            }
        ).encode(),
    )
    hosts = {}
    for name, relative in nisi_v02._HOST_FILES.items():
        path = home / relative
        hosts[name] = {"installedPath": str(path), "afterSha256": write(path, name.encode())}
    receipt = base / f"rollback-{GENERATION[:8]}-fixture/receipt.json"
    write(
        receipt,
        json.dumps(
            {
                "kind": "nisi.runtime.activation.v2",
                "generation": GENERATION,
                "runtimeRoot": str(runtime),
                "manifestSha256": manifest_sha,
                "status": "VERIFIED",
                "verifiedAt": "2026-09-24T12:00:00Z",
                "routedAt": "2026-09-24T11:55:00Z",
                "files": hosts,
                "verification": {
                    "work": {"status": "RESPONSE_VALIDATED"},
                    "validation": {
                        "contract": "PASS",
                        "syntax": "PASS",
                        "tests": "NOT_RUN",
                        "certification": "NOT_RUN",
                        "accepted": False,
                    },
                },
            }
        ).encode(),
    )
    return runtime, receipt, base


class NisiGenerationTests(unittest.TestCase):
    def test_generation_receipt_verifies_runtime_and_host_binding(self):
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp)
            generation_fixture(home)
            item, source = nisi_v02.collect_nisi_v02(NOW, home=home)
            self.assertEqual((item["generation"], item["commit"]), (GENERATION, None))
            self.assertEqual(
                (item["runtimeIntegrity"], item["hostBinding"], item["activationStatus"]),
                ("VERIFIED", "VERIFIED", "VERIFIED"),
            )
            self.assertEqual(item["activationProbe"]["workStatus"], "RESPONSE_VALIDATED")
            self.assertEqual(source["state"], "recorded")

    def test_changed_manifest_bytes_break_the_receipt(self):
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp)
            runtime, _, _ = generation_fixture(home)
            manifest = json.loads((runtime / "INSTALL-MANIFEST.json").read_text())
            manifest["note"] = "edited after activation"
            write(runtime / "INSTALL-MANIFEST.json", json.dumps(manifest).encode())
            item, source = nisi_v02.collect_nisi_v02(NOW, home=home)
            self.assertEqual(item["runtimeIntegrity"], "UNKNOWN")
            self.assertEqual(source["state"], "error")

    def test_runtime_file_drift_under_a_generation_is_refused(self):
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp)
            runtime, _, _ = generation_fixture(home)
            write(runtime / "adapters/local-chat.mjs", b"tampered")
            item, source = nisi_v02.collect_nisi_v02(NOW, home=home)
            self.assertEqual(item["runtimeIntegrity"], "UNKNOWN")
            self.assertEqual(source["state"], "error")

    def test_generation_receipt_with_a_commit_or_wrong_folder_is_invalid(self):
        for mutate in ("commit", "folder", "kind"):
            with tempfile.TemporaryDirectory() as temp:
                home = Path(temp)
                _, receipt, base = generation_fixture(home)
                data = json.loads(receipt.read_text())
                if mutate == "commit":
                    data["commit"] = COMMIT
                elif mutate == "kind":
                    data["kind"] = "something-else"
                write(receipt, json.dumps(data).encode())
                if mutate == "folder":
                    receipt.parent.rename(base / "rollback-deadbeef-fixture")
                item, source = nisi_v02.collect_nisi_v02(NOW, home=home)
                self.assertEqual(item["activationStatus"], "UNKNOWN", mutate)
                self.assertEqual(source["state"], "error", mutate)

    def test_manifest_swapped_between_reads_cannot_pass(self):
        # Astra round 4: the hashed bytes and the parsed bytes must be the same read.
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp)
            runtime, _, _ = generation_fixture(home)
            manifest_path = runtime / "INSTALL-MANIFEST.json"
            pinned = manifest_path.read_bytes()
            swapped = json.loads(pinned)
            swapped["files"]["adapters/local-chat.mjs"] = write(runtime / "adapters/local-chat.mjs", b"swapped")
            swapped_raw = json.dumps(swapped).encode()
            real = nisi_v02._bytes
            reads = []

            def flaky(path, limit):
                if Path(path) == manifest_path:
                    reads.append(1)
                    return pinned if len(reads) == 1 else swapped_raw
                return real(path, limit)

            with mock.patch.object(nisi_v02, "_bytes", flaky):
                item, source = nisi_v02.collect_nisi_v02(NOW, home=home)
            self.assertEqual(len(reads), 1, "the manifest is read exactly once")
            self.assertEqual(item["runtimeIntegrity"], "UNKNOWN", "the pinned manifest no longer matches the runtime")
            self.assertEqual(source["state"], "error")

    def test_host_drift_after_a_generation_activation_is_reported(self):
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp)
            generation_fixture(home)
            write(home / nisi_v02._HOST_FILES["nisi_bridge.mjs"], b"changed bridge")
            item, source = nisi_v02.collect_nisi_v02(NOW, home=home)
            self.assertEqual(item["hostBinding"], "DRIFT")
            self.assertEqual(item["driftedHostFiles"], ["nisi_bridge.mjs"])
            self.assertIn("changed since activation", source["detail"])


class NisiV02ProjectionTests(unittest.TestCase):
    def test_valid_integrity_and_historical_probe_stay_separate_from_live_status(self):
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp)
            fixture(home)
            item, source = nisi_v02.collect_nisi_v02(NOW, home=home)
            self.assertEqual(item["commit"], COMMIT)
            self.assertEqual(item["version"], "0.2.0-private.0")
            self.assertEqual(item["runtimeIntegrity"], "VERIFIED")
            self.assertEqual(item["hostBinding"], "VERIFIED")
            self.assertEqual(item["activationProbe"]["workStatus"], "RESPONSE_VALIDATED")
            self.assertFalse(item["activationProbe"]["accepted"])
            self.assertEqual(item["activationProbe"]["tests"], "NOT_RUN")
            self.assertEqual(item["liveInference"], "UNKNOWN")
            self.assertEqual(item["workflowAcceptance"], "UNKNOWN")
            self.assertEqual(item["releaseAcceptance"], "NOT_ESTABLISHED")
            self.assertEqual(source["state"], "recorded")
            self.assertGreater(item["activationAgeSeconds"], 0)
            self.assertNotIn("SECRET", json.dumps([item, source]))
            self.assertNotIn(str(home), json.dumps([item, source]))

    def test_changed_host_bridge_is_not_called_current_verified(self):
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp)
            fixture(home)
            target = home / nisi_v02._HOST_FILES["pipeline_integrations.py"]
            target.write_bytes(b"a later owner change")
            item, source = nisi_v02.collect_nisi_v02(NOW, home=home)
            self.assertEqual(item["runtimeIntegrity"], "VERIFIED")
            self.assertEqual(item["hostBinding"], "DRIFT")
            self.assertEqual(item["driftedHostFiles"], ["pipeline_integrations.py"])
            self.assertEqual(source["state"], "error")

    def test_runtime_pin_drift_refuses_runtime_integrity(self):
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp)
            runtime, _, _ = fixture(home)
            (runtime / "workflow/contracts.mjs").write_bytes(b"tampered")
            item, source = nisi_v02.collect_nisi_v02(NOW, home=home)
            self.assertEqual(item["runtimeIntegrity"], "UNKNOWN")
            self.assertEqual(item["hostBinding"], "UNKNOWN")
            self.assertEqual(source["state"], "error")

    def test_symlinked_runtime_file_is_refused(self):
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp)
            runtime, _, _ = fixture(home)
            target = runtime / "workflow/contracts.mjs"
            replacement = runtime / "other.mjs"
            write(replacement, target.read_bytes())
            target.unlink()
            target.symlink_to(replacement)
            item, source = nisi_v02.collect_nisi_v02(NOW, home=home)
            self.assertEqual(item["runtimeIntegrity"], "UNKNOWN")
            self.assertEqual(source["state"], "error")

    def test_missing_or_malformed_activation_never_claims_connection(self):
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp)
            item, source = nisi_v02.collect_nisi_v02(NOW, home=home)
            self.assertEqual(item["hostBinding"], "UNKNOWN")
            self.assertEqual(source["state"], "unavailable")
            _, receipt, _ = fixture(home)
            receipt.write_text('{"status":"VERIFIED","status":"VERIFIED"}')
            item, source = nisi_v02.collect_nisi_v02(NOW, home=home)
            self.assertEqual(item["runtimeIntegrity"], "UNKNOWN")
            self.assertEqual(source["state"], "error")

    def test_a_host_parent_symlink_cannot_satisfy_a_pin(self):
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp)
            fixture(home)
            directory = home / ".config/opencode"
            moved = home / "moved-opencode"
            directory.rename(moved)
            directory.symlink_to(moved)
            item, source = nisi_v02.collect_nisi_v02(NOW, home=home)
            self.assertEqual(item["hostBinding"], "DRIFT")
            self.assertEqual(item["driftedHostFiles"], ["nisi_local.ts"])
            self.assertEqual(source["state"], "error")

    def test_explicit_bridge_status_projects_only_inventory_and_no_inference(self):
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp)
            fixture(home)
            node = home / "node"
            write(node, b"synthetic node executable")
            node.chmod(0o700)
            envelope = bridge_envelope([runtime_row()])
            with mock.patch.object(
                nisi_v02, "_bounded_process", return_value=(0, json.dumps(envelope).encode())
            ) as run:
                result = nisi_v02.probe_nisi_v02_bridge(NOW, home=home, node_binary=node)
            self.assertEqual(result["status"], "RETURNED")
            self.assertEqual(result["inventoryStatus"], "LISTED")
            self.assertEqual(result["runtimeCount"], 1)
            self.assertEqual(result["modelCount"], 1)
            self.assertEqual(result["modelInference"], "NOT_RUN")
            self.assertEqual(result["workflowAcceptance"], "NOT_RUN")
            self.assertEqual(result["releaseAcceptance"], "NOT_ESTABLISHED")
            self.assertEqual(run.call_args.args[0][-1], "status")
            self.assertEqual(run.call_args.args[0][1], str(home / nisi_v02._HOST_FILES["nisi_bridge.mjs"]))

    def test_listed_aggregate_with_unavailable_or_not_run_row_is_refused(self):
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp)
            fixture(home)
            node = home / "node"
            write(node, b"synthetic node executable")
            node.chmod(0o700)
            for state in ("UNAVAILABLE", "NOT_RUN"):
                rows = [runtime_row(), runtime_row("other.runtime", state)]
                with mock.patch.object(
                    nisi_v02, "_bounded_process", return_value=(0, json.dumps(bridge_envelope(rows)).encode())
                ):
                    result = nisi_v02.probe_nisi_v02_bridge(NOW, home=home, node_binary=node)
                self.assertEqual(result["status"], "UNAVAILABLE")
                self.assertEqual(result["inventoryStatus"], "UNKNOWN")
                self.assertIsNone(result["modelCount"])

    def test_malformed_or_cross_runtime_model_entries_are_never_counted(self):
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp)
            fixture(home)
            node = home / "node"
            write(node, b"synthetic node executable")
            node.chmod(0o700)
            wrong_runtime = listed_model("other.runtime")
            invalid_size = listed_model()
            invalid_size["sizeBytes"] = True
            duplicate = [listed_model(), listed_model()]
            for models in ([{}], [wrong_runtime], [invalid_size], duplicate):
                with mock.patch.object(
                    nisi_v02,
                    "_bounded_process",
                    return_value=(0, json.dumps(bridge_envelope([runtime_row(models=models)])).encode()),
                ):
                    result = nisi_v02.probe_nisi_v02_bridge(NOW, home=home, node_binary=node)
                self.assertEqual(result["status"], "UNAVAILABLE")
                self.assertIsNone(result["modelCount"])

    def test_explicit_probe_refuses_drifted_bridge_before_execution(self):
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp)
            fixture(home)
            (home / nisi_v02._HOST_FILES["nisi_bridge.mjs"]).write_bytes(b"changed")
            with mock.patch.object(nisi_v02, "_bounded_process") as run:
                result = nisi_v02.probe_nisi_v02_bridge(NOW, home=home)
            self.assertEqual(result["status"], "REFUSED")
            self.assertEqual(result["activationHostBinding"], "DRIFT")
            self.assertEqual(result["driftedHostFiles"], ["nisi_bridge.mjs"])
            run.assert_not_called()

    def test_explicit_probe_rejects_invalid_or_duplicate_status_envelopes(self):
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp)
            fixture(home)
            node = home / "node"
            write(node, b"synthetic node executable")
            node.chmod(0o700)
            for raw in (
                b'{"kind":"codemode.nisi.bridge.v1","operation":"work"}',
                b'{"kind":"codemode.nisi.bridge.v1","kind":"codemode.nisi.bridge.v1"}',
            ):
                with mock.patch.object(nisi_v02, "_bounded_process", return_value=(0, raw)):
                    result = nisi_v02.probe_nisi_v02_bridge(NOW, home=home, node_binary=node)
                self.assertEqual(result["status"], "UNAVAILABLE")
                self.assertEqual(result["modelInference"], "NOT_RUN")

    def test_status_child_has_time_and_output_bounds(self):
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp)
            with self.assertRaisesRegex(nisi_v02._InvalidEvidence, "PROBE_TIMEOUT"):
                nisi_v02._bounded_process([sys.executable, "-c", "import time; time.sleep(2)"], home, 0.1, 1024)
            with self.assertRaisesRegex(nisi_v02._InvalidEvidence, "PROBE_OUTPUT_LIMIT"):
                nisi_v02._bounded_process([sys.executable, "-c", "print('x'*4096)"], home, 1, 128)

    def test_nonzero_status_stops_descendant_before_reaping(self):
        with tempfile.TemporaryDirectory() as temp:
            script = '(sleep .3; touch "$HOME/done") >/dev/null 2>&1 & exit 7'
            with mock.patch.object(os, "killpg", wraps=os.killpg) as stop:
                result = nisi_v02._bounded_process(["/bin/sh", "-c", script], Path(temp), 2, 1024)
            self.assertEqual(result, (7, b""))
            stop.assert_called_once()
            time.sleep(0.6)
            self.assertFalse((Path(temp) / "done").exists())

    def test_symlink_node_in_a_bin_directory_resolves_to_its_regular_file(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            real = root / "lib" / "node"
            private_mkdir(real.parent)
            real.write_bytes(b"node")
            real.chmod(0o755)
            link = root / "bin" / "node"
            private_mkdir(link.parent)
            link.symlink_to(real)
            with self.assertRaisesRegex(nisi_v02._InvalidEvidence, "NODE_UNAVAILABLE"):
                nisi_v02._node_binary(link)
            with mock.patch.object(nisi_v02, "_NODE_CANDIDATES", (link,), create=True):
                found = nisi_v02._node_binary(None)
            self.assertEqual(found, Path(os.path.realpath(link)))
            self.assertTrue(stat.S_ISREG(found.lstat().st_mode))
            # A file this user may not run is passed over for the next candidate.
            next_node = root / "next-node"
            next_node.write_bytes(b"node")
            next_node.chmod(0o755)
            with (
                mock.patch.object(nisi_v02, "_NODE_CANDIDATES", (link, next_node), create=True),
                mock.patch.object(nisi_v02.os, "access", return_value=False),
            ):
                self.assertEqual(nisi_v02._node_binary(None), next_node)
            broken = root / "bin" / "broken-node"
            broken.symlink_to("../lib/missing/../node")
            with mock.patch.object(nisi_v02, "_NODE_CANDIDATES", (broken, next_node), create=True):
                self.assertEqual(nisi_v02._node_binary(None), next_node)
            real.chmod(0o777)
            with mock.patch.object(nisi_v02, "_NODE_CANDIDATES", (link,), create=True):
                with self.assertRaisesRegex(nisi_v02._InvalidEvidence, "NODE_UNAVAILABLE"):
                    nisi_v02._node_binary(None)

    def test_node_trust_reads_dot_dot_after_a_link_as_the_system_does(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            shared = root / "shared"
            private_mkdir(shared / "sub")
            for folder in (root, shared):
                (folder / "node").write_bytes(b"node")
                (folder / "node").chmod(0o755)
            (root / "link").symlink_to(shared / "sub")
            real_lstat = Path.lstat

            def lstat(self):
                info = real_lstat(self)
                if Path(self) == shared:
                    values = list(info)
                    values[0] = info.st_mode | 0o002
                    return os.stat_result(values)
                return info

            with mock.patch.object(Path, "lstat", lstat):
                self.assertIsNone(nisi_v02._trusted_node(root / "link" / ".." / "node", follow=False))

    def test_node_trust_checks_intermediate_links_and_parent_directories(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            real = root / "lib" / "node"
            private_mkdir(real.parent)
            real.write_bytes(b"node")
            real.chmod(0o755)
            mid = root / "mid"
            mid.symlink_to(real)
            link = root / "bin" / "node"
            private_mkdir(link.parent)
            link.symlink_to(Path("..") / "mid")
            with mock.patch.object(nisi_v02, "_NODE_CANDIDATES", (link,), create=True):
                found = nisi_v02._node_binary(None)
            self.assertEqual(found, Path(os.path.realpath(link)))

            real_lstat = Path.lstat

            def foreign(name):
                def lstat(self):
                    info = real_lstat(self)
                    if Path(self).name == name:
                        values = list(info)
                        values[4] = os.getuid() + 1
                        return os.stat_result(values)
                    return info

                return lstat

            with (
                mock.patch.object(nisi_v02, "_NODE_CANDIDATES", (link,), create=True),
                mock.patch.object(Path, "lstat", foreign("mid")),
            ):
                with self.assertRaisesRegex(nisi_v02._InvalidEvidence, "NODE_UNAVAILABLE"):
                    nisi_v02._node_binary(None)

            def world_writable(directory):
                def lstat(self):
                    info = real_lstat(self)
                    if Path(self) == directory:
                        values = list(info)
                        values[0] = info.st_mode | 0o002
                        return os.stat_result(values)
                    return info

                return lstat

            for directory in (link.parent, real.parent):
                with (
                    mock.patch.object(nisi_v02, "_NODE_CANDIDATES", (link,), create=True),
                    mock.patch.object(Path, "lstat", world_writable(directory)),
                ):
                    with self.assertRaisesRegex(nisi_v02._InvalidEvidence, "NODE_UNAVAILABLE"):
                        nisi_v02._node_binary(None)

            def group_writable(directory):
                def lstat(self):
                    info = real_lstat(self)
                    if Path(self) == directory:
                        values = list(info)
                        values[0] = (info.st_mode | 0o020) & ~0o002
                        return os.stat_result(values)
                    return info

                return lstat

            with (
                mock.patch.object(nisi_v02, "_NODE_CANDIDATES", (link,), create=True),
                mock.patch.object(Path, "lstat", group_writable(link.parent)),
            ):
                found = nisi_v02._node_binary(None)
            self.assertEqual(found, Path(os.path.realpath(link)))

            nvm = root / ".nvm" / "versions" / "node" / "v20.11.0" / "bin" / "node"
            private_mkdir(nvm.parent)
            nvm.write_bytes(b"node")
            nvm.chmod(0o755)
            with mock.patch.object(nisi_v02, "_NODE_CANDIDATES", (nvm,), create=True):
                self.assertEqual(nisi_v02._node_binary(None), nvm)

            bundle = root / "Example.app" / "Contents" / "MacOS" / "node"
            private_mkdir(bundle.parent)
            bundle.write_bytes(b"node")
            bundle.chmod(0o755)
            with mock.patch.object(nisi_v02, "_NODE_CANDIDATES", (bundle,), create=True):
                self.assertEqual(nisi_v02._node_binary(None), bundle)

    def test_node_trust_checks_the_directory_that_holds_a_followed_parent_link(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            real = root / "cellar" / "node" / "26" / "bin" / "node"
            private_mkdir(real.parent)
            real.write_bytes(b"node")
            real.chmod(0o755)
            holder = root / "opt"
            private_mkdir(holder)
            (holder / "node").symlink_to(Path("..") / "cellar" / "node" / "26")
            link = root / "bin" / "node"
            private_mkdir(link.parent)
            link.symlink_to(Path("..") / "opt" / "node" / "bin" / "node")
            with mock.patch.object(nisi_v02, "_NODE_CANDIDATES", (link,), create=True):
                found = nisi_v02._node_binary(None)
            self.assertEqual(found, Path(os.path.realpath(link)))

            holder.chmod(0o707)
            with mock.patch.object(nisi_v02, "_NODE_CANDIDATES", (link,), create=True):
                with self.assertRaisesRegex(nisi_v02._InvalidEvidence, "NODE_UNAVAILABLE"):
                    nisi_v02._node_binary(None)
            holder.chmod(0o700)

            real_lstat = Path.lstat

            def foreign_holder(self):
                info = real_lstat(self)
                if Path(self) == holder:
                    values = list(info)
                    values[4] = os.getuid() + 1
                    return os.stat_result(values)
                return info

            with (
                mock.patch.object(nisi_v02, "_NODE_CANDIDATES", (link,), create=True),
                mock.patch.object(Path, "lstat", foreign_holder),
            ):
                with self.assertRaisesRegex(nisi_v02._InvalidEvidence, "NODE_UNAVAILABLE"):
                    nisi_v02._node_binary(None)

    def test_status_timeout_kills_descendant_after_leader_exits(self):
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp)
            marker, pid_file = home / "heartbeat", home / "child-pid"
            child = (
                "from pathlib import Path\nimport sys,time\nn=0\n"
                "while True:\n Path(sys.argv[1]).write_text(str(n)); n+=1; time.sleep(.02)\n"
            )
            parent = (
                "from pathlib import Path\nimport subprocess,sys,time\n"
                f"child={child!r}\n"
                "p=subprocess.Popen([sys.executable,'-c',child,sys.argv[1]],"
                "stdout=sys.stdout,stderr=subprocess.DEVNULL)\n"
                "Path(sys.argv[2]).write_text(str(p.pid))\n"
                "deadline=time.monotonic()+.3\n"
                "while not Path(sys.argv[1]).exists() and time.monotonic()<deadline: time.sleep(.01)\n"
            )
            child_pid = None
            try:
                with self.assertRaisesRegex(nisi_v02._InvalidEvidence, "PROBE_TIMEOUT"):
                    nisi_v02._bounded_process(
                        [sys.executable, "-c", parent, str(marker), str(pid_file)], home, 0.5, 1024
                    )
                self.assertTrue(marker.exists())
                child_pid = int(pid_file.read_text())
                before = marker.read_text()
                time.sleep(0.15)
                self.assertEqual(marker.read_text(), before)
            finally:
                if child_pid is not None:
                    try:
                        os.kill(child_pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass


if __name__ == "__main__":
    unittest.main()
