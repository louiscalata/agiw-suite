"""Legacy collector outputs and ordered reads recorded from unmodified source."""

import test_support.posix_only  # noqa: F401  (skips this module on Windows)

# isort: split
import json
import tempfile
import unittest
from pathlib import Path

import nisi_v02
from test_support.collect_nisi_v02_golden.support import load_cases, run_case
from test_support.collector_golden import add_collector_tests


class CollectNisiV02GoldenTests(unittest.TestCase):
    """Preserve complete results, partial snapshots and escaping errors."""

    def test_fixture_refuses_paths_outside_the_temporary_home(self):
        from test_support.collect_nisi_v02_golden.support import _fixture

        with tempfile.TemporaryDirectory() as outer:
            victim = Path(outer) / "unrelated.txt"
            for key in ("drift", "missing", "symlinks"):
                for relative in (str(victim), "../unrelated.txt"):
                    with self.subTest(key=key, relative=relative):
                        victim.write_text("preserve me")
                        case = {"mode": "generation", key: [relative]}
                        with tempfile.TemporaryDirectory(dir=outer) as temporary:
                            with self.assertRaisesRegex(ValueError, "outside the temporary home"):
                                _fixture(nisi_v02, case, Path(temporary))
                        self.assertFalse(victim.is_symlink())
                        self.assertEqual(victim.read_text(), "preserve me")

    def test_fixture_refuses_receipt_paths_and_symlinks_that_leave_the_home(self):
        from test_support.collect_nisi_v02_golden.support import _fixture

        def check(case, prepare=lambda home, outside: None):
            with tempfile.TemporaryDirectory() as outer:
                outside = Path(outer) / "outside"
                outside.mkdir()
                (outside / "secret").write_text("preserve me")
                home = Path(outer) / "home"
                home.mkdir()
                prepare(home, outside)
                text = json.dumps(case).replace("<outside>", str(outside))
                with self.assertRaisesRegex(ValueError, "outside the temporary home"):
                    _fixture(nisi_v02, {"mode": "generation", **json.loads(text)}, home)
                self.assertEqual([path.name for path in outside.iterdir()], ["secret"])
                self.assertEqual((outside / "secret").read_text(), "preserve me")

        up = "../../../../outside"
        for case in (
            {"receipt_folder": "<outside>"},
            {"receipt_folder": up},
            {"receipts": [{"suffix": "x", "absent": True}, {"suffix": f"x/../../{up}"}]},
            {"receipts": [{"suffix": "x", "absent": True}, {"suffix": f"x/../../{up}/new/y", "absent": True}]},
        ):
            with self.subTest(case=case):
                check(case)

        def parent(home, outside):
            (home / "alias").symlink_to(outside)

        def final(home, outside):
            (home / "alias").symlink_to(outside / "secret")

        for key in ("drift", "missing", "symlinks"):
            with self.subTest(key=key, link="parent"):
                check({key: ["alias/secret"]}, parent)
            with self.subTest(key=key, link="final"):
                check({key: ["alias"]}, final)


add_collector_tests(CollectNisiV02GoldenTests, load_cases("commit"), nisi_v02, run_case)


if __name__ == "__main__":
    unittest.main()
