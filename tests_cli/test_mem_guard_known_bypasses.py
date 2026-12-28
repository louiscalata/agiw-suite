import os
import sys
import tempfile
import unittest
import unittest.mock
from pathlib import Path

COMMANDS = (
    "npm ci",
    "env -u FOO npm ci",
    "env -S ignored npm ci",
    "env --split-string ignored npm ci",
    "> npm ci",
    "npm ci > build.log",
    "bash -c 'npm ci'",
    "cat <<EOF\nbody\nEOF\nnpm ci",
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
    'echo <<< "$(printf hi)" `npm ci`',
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

    def test_shell_expansions_and_redirects(self):
        for command in (
            "env --split-string npm ci",
            "env -S npm ci",
            "env -S 'npm ci'",
            "env --split-string='npm ci'",
            "env -Snpm ci",
            r"env -S 'npm\_ci'",
            r"env -S 'npm\_ci'; echo `docker run --bad`",
            r"env -S 'npm ci\cignored'",
            "env -S 'npm ci # --help'",
            r"""env -S 'sh -c "npm\_ci"'""",
            'echo "$(npm ci)"',
            "env -u X -S 'npm' ci",
            "cat <<EOF\n$(npm ci)\nEOF",
            "cat <<< foo\nnpm ci",
            "> out npm ci",
            "2>> 'build log' npm ci",
            "< in > out npm ci",
            'cat <<< "$(npm ci)"',
        ):
            with self.subTest(command=command):
                self.assertEqual(mem_guard._match_command(command), ("npm ci", "build"))

    def test_backtick_substitutions(self):
        for command in (
            "echo `npm ci`",
            'echo "`npm ci`"',
            r"echo `echo \`npm ci\``",
            r'echo "`echo \`npm ci\``"',
            'echo "$(echo `npm ci`)"',
            "echo `npm ci` `unfinished",
            "echo $(echo `npm ci`)",
            "echo `echo $(npm ci)`",
            "cat <<EOF\n`npm ci`\nEOF",
        ):
            with self.subTest(command=command):
                payload = {"tool_name": "Bash", "tool_input": {"command": command}}
                self.assertEqual(mem_guard.hook_match(payload), ("npm ci", "build"))
        for command in (
            "echo '`npm ci`'",
            r"echo \`npm ci\`",
            "echo `npm ci",
            r"echo `echo '\`npm ci\`'`",
            "cat <<'EOF'\n`npm ci`\nEOF",
        ):
            with self.subTest(command=command):
                self.assertIsNone(mem_guard._match_command(command))
        self.assertEqual(mem_guard._match_command("npm ci; echo `lms load m`"), ("lms load", "model"))
        self.assertEqual(mem_guard._match_command("npm ci; echo `unfinished"), ("npm ci", "build"))

    def test_strongest_match_survives_both_parses(self):
        for command in (
            "env -S ignored lms load model",
            "lms load model > out npm ci",
            'env -S "\'" lms load model',
            "npm ci; env -S 'lms load model'",
            r"env -S 'lms load \_--help'",
            r"env -S 'lms load\_model'",
            r"npm ci; env -S 'lms\_load\_model'",
            "npm ci; cat <<EOF\n$(lms load model)\nEOF",
        ):
            with self.subTest(command=command):
                self.assertEqual(mem_guard._match_command(command), ("lms load", "model"))

    def test_literal_input_is_not_a_command(self):
        for command in (
            "cat <<'EOF'\n$(npm ci)\nEOF",
            'cat <<"EOF"\n$(npm ci)\nEOF',
            "cat <<\\EOF\n$(npm ci)\nEOF",
            "cat <<E'OF'\n$(npm ci)\nEOF",
            "cat <<EOF\n\\$(npm ci)\nEOF",
            "cat <<< '$(npm ci)'",
            "echo '$(npm ci)'",
            r'echo "\$(npm ci)"',
            r"""env -S '"npm\_ci"'""",
        ):
            with self.subTest(command=command):
                self.assertIsNone(mem_guard._match_command(command))

    def test_known_bypasses_stay_guarded(self):
        for c in COMMANDS:
            with self.subTest(command=c):
                self.assertEqual(
                    mem_guard.hook_match({"tool_name": "Bash", "tool_input": {"command": c}}),
                    ("npm ci", "build"),
                )


if __name__ == "__main__":
    unittest.main()
