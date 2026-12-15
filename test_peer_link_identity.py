import json
import os
import random
import shutil
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import peer_link as pl


def accept_elevated_owner(case: unittest.TestCase) -> None:
    if os.name != "nt":
        return
    import ctypes

    if not ctypes.windll.shell32.IsUserAnAdmin():
        return
    native_owner = pl._win_owner_and_allow_sids

    def test_owner(target):
        owner, sids = native_owner(target)
        return (pl._win_current_sid() if owner == pl._ADMINS_SID else owner), sids

    patcher = mock.patch.object(pl, "_win_owner_and_allow_sids", side_effect=test_owner)
    patcher.start()
    case.addCleanup(patcher.stop)


class Identity(unittest.TestCase):
    def setUp(self):
        accept_elevated_owner(self)
        self.dir = Path(tempfile.mkdtemp(prefix="agiw-identity-"))
        self.addCleanup(shutil.rmtree, self.dir, True)
        self.primary = self.dir / pl.IDENTITY_FILE
        self.backup = self.dir / pl.IDENTITY_BACKUP

    def first_run(self) -> str:
        node = pl.load_identity(self.dir)
        self.assertRegex(node, pl.UUID_RE)
        return node

    def node_in(self, path: Path) -> str:
        return json.loads(path.read_text(encoding="utf-8"))["nodeUuid"]

    def test_first_run_writes_identity_and_backup(self):
        node = self.first_run()
        self.assertEqual(self.node_in(self.primary), node)
        self.assertEqual(self.node_in(self.backup), node)
        self.assertEqual(pl.load_identity(self.dir), node)

    def test_existing_install_without_backup_gains_one(self):
        node = self.first_run()
        self.backup.unlink()
        self.assertEqual(pl.load_identity(self.dir), node)
        self.assertEqual(self.node_in(self.backup), node)

    def test_truncated_identity_refuses_and_keeps_the_file(self):
        node = self.first_run()
        damaged = self.primary.read_bytes()[:17]
        self.primary.write_bytes(damaged)
        with self.assertRaisesRegex(pl.IdentityDamaged, "agiw restore-identity"):
            pl.load_identity(self.dir)
        self.assertEqual(self.primary.read_bytes(), damaged)
        self.assertEqual(self.node_in(self.backup), node)

    def test_empty_identity_refuses(self):
        self.first_run()
        self.primary.write_bytes(b"")
        with self.assertRaises(pl.IdentityDamaged):
            pl.load_identity(self.dir)

    def test_identity_without_uuid_refuses(self):
        self.first_run()
        self.primary.write_text(json.dumps({"nodeUuid": "not-a-uuid"}), encoding="utf-8")
        with self.assertRaisesRegex(pl.IdentityDamaged, "no node UUID"):
            pl.load_identity(self.dir)

    def test_unreadable_identity_refuses(self):
        self.first_run()
        self.primary.unlink()
        self.primary.mkdir()
        with self.assertRaises(pl.IdentityDamaged):
            pl.load_identity(self.dir)

    def test_missing_identity_with_backup_refuses(self):
        self.first_run()
        self.primary.unlink()
        with self.assertRaisesRegex(pl.IdentityDamaged, "is missing"):
            pl.load_identity(self.dir)
        self.assertFalse(self.primary.exists())

    def test_different_nodes_refuse(self):
        self.first_run()
        self.backup.write_text(json.dumps({"nodeUuid": "66666666-6666-4666-8666-666666666666"}), encoding="utf-8")
        with self.assertRaisesRegex(pl.IdentityDamaged, "different nodes"):
            pl.load_identity(self.dir)
        with self.assertRaisesRegex(pl.IdentityDamaged, "different nodes"):
            pl.restore_identity(self.dir)

    def test_restore_rewrites_truncated_identity_with_the_same_node(self):
        node = self.first_run()
        self.primary.write_bytes(self.primary.read_bytes()[:17])
        self.assertEqual(pl.restore_identity(self.dir), node)
        self.assertEqual(pl.load_identity(self.dir), node)

    def test_restore_rewrites_damaged_backup(self):
        node = self.first_run()
        self.backup.write_bytes(b"{")
        with self.assertRaises(pl.IdentityDamaged):
            pl.load_identity(self.dir)
        self.assertEqual(pl.restore_identity(self.dir), node)
        self.assertEqual(self.node_in(self.backup), node)

    def test_restore_brings_back_a_deleted_identity(self):
        node = self.first_run()
        self.primary.unlink()
        self.assertEqual(pl.restore_identity(self.dir), node)
        self.assertEqual(pl.load_identity(self.dir), node)

    def test_restore_refuses_when_both_copies_are_damaged(self):
        self.first_run()
        self.primary.write_bytes(b"{")
        self.backup.write_bytes(b"")
        with self.assertRaisesRegex(pl.IdentityDamaged, "nothing was changed"):
            pl.restore_identity(self.dir)
        self.assertEqual(self.primary.read_bytes(), b"{")
        self.assertEqual(self.backup.read_bytes(), b"")

    def test_peer_link_does_not_start_with_a_truncated_identity(self):
        self.first_run()
        self.primary.write_bytes(self.primary.read_bytes()[:17])
        with self.assertRaises(pl.IdentityDamaged):
            pl.PeerLink(self.dir, "mac", "m", dict, status_port=0, beacon_port=0, bind="127.0.0.1", broadcast=())
        self.assertFalse((self.dir / "control-token").exists())

    def test_every_truncation_refuses_and_restore_returns_the_same_node(self):
        node = self.first_run()
        whole = self.primary.read_bytes()
        for length in range(len(whole)):
            with self.subTest(length=length):
                self.primary.write_bytes(whole[:length])
                with self.assertRaises(pl.IdentityDamaged):
                    pl.load_identity(self.dir)
                self.assertEqual(self.primary.read_bytes(), whole[:length])
                self.assertEqual(pl.restore_identity(self.dir), node)
                self.assertEqual(self.primary.read_bytes(), whole)

    def test_random_corruption_never_yields_another_node(self):
        node = self.first_run()
        whole = self.primary.read_bytes()
        rng = random.Random(20261214)
        for round_ in range(2000):
            data = bytearray(whole)
            for _ in range(rng.randint(1, 4)):
                data[rng.randrange(len(data))] = rng.randrange(256)
            target = self.primary if round_ % 2 == 0 else self.backup
            target.write_bytes(bytes(data))
            with self.subTest(round=round_):
                for step in (pl.load_identity, pl.restore_identity):
                    try:
                        loaded = step(self.dir)
                    except pl.IdentityDamaged:
                        loaded = None
                    self.assertIn(loaded, (node, None))
            self.primary.write_bytes(whole)
            self.backup.write_bytes(whole)


if __name__ == "__main__":
    unittest.main()
