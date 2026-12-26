import io
import os
import unittest
from unittest import mock

from support import isolate_windows_registry, pl, temp_dir

from agiw import cli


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


class RestoreIdentity(unittest.TestCase):
    def setUp(self):
        accept_elevated_owner(self)
        isolate_windows_registry(self)
        self.state = temp_dir(self, "agiw-restore-identity-") / "state"
        self.node = pl.load_identity(self.state)
        self.primary = self.state / pl.IDENTITY_FILE

    def invoke(self, *args):
        output, error = [], io.StringIO()
        with mock.patch("sys.stderr", error):
            code = cli.main(["--state-dir", str(self.state), *args], out=output.append, kind="mac")
        return code, "\n".join(output), error.getvalue()

    def test_truncated_identity_is_restored_without_a_pin(self):
        self.primary.write_bytes(self.primary.read_bytes()[:17])
        with self.assertRaises(pl.IdentityDamaged):
            pl.load_identity(self.state)
        code, output, error = self.invoke("restore-identity")
        self.assertEqual(code, 0, error)
        self.assertIn(self.node, output)
        self.assertEqual(pl.load_identity(self.state), self.node)

    def test_both_copies_damaged_refuses_and_changes_nothing(self):
        self.primary.write_bytes(b"{")
        (self.state / pl.IDENTITY_BACKUP).write_bytes(b"")
        code, output, error = self.invoke("restore-identity")
        self.assertEqual((code, output), (cli.EXIT_FAILED, ""))
        self.assertIn("agiw: neither", error)
        self.assertIn("nothing was changed", error)
        self.assertEqual(self.primary.read_bytes(), b"{")
        self.assertEqual((self.state / pl.IDENTITY_BACKUP).read_bytes(), b"")

    def test_purge_plan_deletes_the_backup(self):
        delete, _folders, keep = cli.purge_plan(self.state)
        self.assertIn(self.state / pl.IDENTITY_BACKUP, delete)
        self.assertIn(self.primary, delete)
        self.assertEqual(keep, [])


if __name__ == "__main__":
    unittest.main()
