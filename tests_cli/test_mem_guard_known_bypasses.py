import os
import sys
import tempfile
import unittest
import unittest.mock
from pathlib import Path


COMMANDS = (
    "echo '>' ; npm ci",
    "echo '>' | npm ci",
    "echo > `npm ci`",
    "cat <<< `npm ci`",
    "echo > >(npm ci)",
    "<<<text npm ci",
    "A=1 <<<text command npm ci",
    "nice -n 1 <<<text npm ci",
    "<<< text npm ci",
    "A=1 <<< text command npm ci",
    "nice -n 1 <<< text npm ci",
    "<<<\ttext npm ci",
    "A=1 <<<\ttext command npm ci",
    "nice -n 1 <<<\ttext npm ci",
    "0<<<'two words' npm ci",
    "A=1 0<<<'two words' command npm ci",
    "nice -n 1 0<<<'two words' npm ci",
    "0<<< 'two words' npm ci",
    "A=1 0<<< 'two words' command npm ci",
    "nice -n 1 0<<< 'two words' npm ci",
    "0<<<\t'two words' npm ci",
    "A=1 0<<<\t'two words' command npm ci",
    "nice -n 1 0<<<\t'two words' npm ci",
    "echo <<< \"$(printf hi)\" `npm ci`",
)


class TestMemGuardKnownBypasses(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        global mem_guard
        cls._home = tempfile.TemporaryDirectory()
        cls._env_patch = unittest.mock.patch.dict(os.environ, {"HOME": cls._home.name})
        cls._env_patch.start()
        sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
        import mem_guard

    @classmethod
    def tearDownClass(cls):
        cls._env_patch.stop()
        cls._home.cleanup()

    def test_known_bypasses_stay_guarded(self):
        for c in COMMANDS:
            with self.subTest(command=c):
                self.assertEqual(
                    mem_guard.hook_match(
                        {"tool_name": "Bash", "tool_input": {"command": c}}
                    ),
                    ("npm ci", "build"),
                )


if __name__ == "__main__":
    unittest.main()
