"""Run only the Android source contract, using the shell check's real path shape."""

import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent


class AndroidSourceContract(unittest.TestCase):
    def run_smoke(self, scenario):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "ci").mkdir()
            (root / "emulator").mkdir()
            smoke = root / "ci/emulator-smoke.sh"
            source = (ROOT / "android/ci/emulator-smoke.sh").read_text()
            smoke.write_text(source.replace("/tmp/agiw-emulator.log", '"$HOME/log"').replace("/dev/kvm", '"$HOME/kvm"'))
            # occupied: an older emulator already answers on emulator-5554.
            # old_answers / old_without_id: the older emulator registers on emulator-5554
            # only after the launch (with another run's id, or none), while the new
            # emulator stays alive but never registers.
            # slow_offline: the new emulator stays offline for 150 polls (300 s).
            # stale_offline: a dead guest is listed offline before the launch.
            # swap_after_install: another device answers on the serial after install.
            tools = {
                "avdmanager": 'mkdir -p "$ANDROID_AVD_HOME/agiw.avd" && touch "$ANDROID_AVD_HOME/agiw.avd/config.ini"',
                "emulator/emulator": 'echo "$*" > "$HOME/launch"; exec /bin/sleep 20',
                "sleep": "exit 0",
                "gradlew": 'echo "gradle $ANDROID_SERIAL" >> "$HOME/calls"',
                "adb": """echo "$*" >> "$HOME/calls"
serial=$ANDROID_SERIAL
if [ "$1" = -s ]; then serial=$2; shift 2; fi
polls=0
if [ -s "$HOME/launch" ]; then
    polls=$(($(cat "$HOME/polls" 2>/dev/null || echo 0) + 1))
    echo "$polls" > "$HOME/polls"
fi
old=
new=
case "$SCENARIO" in
    occupied) old=emulator-5554 ;;
    old_answers | old_without_id) if [ -s "$HOME/launch" ]; then old=emulator-5554; fi ;;
    own | swap_after_install) if [ -s "$HOME/launch" ]; then new=device; fi ;;
    slow_offline)
        if [ -s "$HOME/launch" ]; then
            if [ "$polls" -ge 150 ]; then new=device; else new=offline; fi
        fi ;;
    stale_offline) if [ -s "$HOME/launch" ]; then new=device; else new=offline; fi ;;
esac
if [ "$1" = devices ]; then
    echo 'List of devices attached'
    if [ -n "$old" ]; then printf '%s\\tdevice\\n' "$old"; fi
    printf 'emulator-5560\\tdevice\\n'
    if [ -n "$new" ]; then printf 'emulator-5554\\t%s\\n' "$new"; fi
    exit 0
fi
if [ -n "$old" ]; then
    if [ "$serial" != "$old" ]; then exit 1; fi
elif [ "$new" != device ] || [ "$serial" != emulator-5554 ]; then
    exit 1
fi
case "$*" in
    get-state) echo device ;;
    'shell getprop sys.boot_completed') echo 1 ;;
    'shell getprop qemu.agiw.smoke')
        if [ "$SCENARIO" = old_answers ]; then
            echo another-launch
        elif [ -z "$old" ] && [ ! -e "$HOME/swapped" ]; then
            for arg in $(cat "$HOME/launch"); do
                case "$arg" in qemu.agiw.smoke=*) echo "${arg#*=}" ;; esac
            done
        fi ;;
    install*) if [ "$SCENARIO" = swap_after_install ]; then touch "$HOME/swapped"; fi ;;
    'shell wm size 720x748') touch "$HOME/cover" ;;
    exec-out*)
        if [ ! -e "$HOME/cover" ]; then echo suite.agiw.monitor:id/address; fi
        echo 'AGIW suite.agiw.monitor:id/read suite.agiw.monitor:id/process content-desc="Read the observer snapshot"' ;;
esac""",
            }
            for name, body in tools.items():
                tool = root / name
                tool.write_text("#!/bin/sh\n" + body + "\n")
                tool.chmod(0o700)
            env = dict(
                HOME=tmp,
                ANDROID_HOME=tmp,
                ANDROID_SERIAL="emulator-5560",
                SCENARIO=scenario,
                PATH=f"{tmp}:/usr/bin:/bin",
            )
            result = subprocess.run(["sh", str(smoke)], env=env, capture_output=True, text=True, timeout=10)
            launch = root / "launch"
            return (
                result,
                launch.read_text().split() if launch.exists() else [],
                (root / "calls").read_text().splitlines(),
            )

    @unittest.skipUnless(os.name == "posix", "shell fixture")
    def test_smoke_targets_only_the_launched_emulator(self):
        for scenario in ("own", "slow_offline", "stale_offline"):
            with self.subTest(scenario=scenario):
                result, launch, calls = self.run_smoke(scenario)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("emulator smoke passed", result.stdout)
                serial = "emulator-" + launch[launch.index("-port") + 1]
                self.assertEqual(serial, "emulator-5554")
                self.assertIn(f"gradle {serial}", calls)
                self.assertIn(f"-s {serial} install -r app/build/outputs/apk/debug/app-debug.apk", calls)
                for call in calls:
                    if not call.startswith("gradle "):
                        self.assertTrue(call.startswith(f"-s {serial} "), call)

    @unittest.skipUnless(os.name == "posix", "shell fixture")
    def test_smoke_refuses_an_old_emulator_on_the_serial(self):
        cases = {
            "occupied": (False, "emulator-5554 already registered with adb"),
            "old_answers": (True, "emulator-5554 does not belong to this launch"),
            "old_without_id": (True, "the emulator may not pass -prop qemu.agiw.smoke through"),
        }
        for scenario, (launched, reason) in cases.items():
            with self.subTest(scenario=scenario):
                result, launch, calls = self.run_smoke(scenario)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(reason, result.stderr)
                self.assertEqual(bool(launch), launched)
                self.assertEqual([c for c in calls if "settings" in c or "install" in c or c.startswith("gradle")], [])
                self.assertEqual([c for c in calls if " wm " in c or " am " in c], [])
                self.assertNotIn("emulator smoke passed", result.stdout)

    @unittest.skipUnless(os.name == "posix", "shell fixture")
    def test_smoke_stops_when_the_serial_changes_hands_after_install(self):
        result, _, calls = self.run_smoke("swap_after_install")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("returned no qemu.agiw.smoke", result.stderr)
        after = calls[calls.index("-s emulator-5554 install -r app/build/outputs/apk/debug/app-debug.apk") + 1 :]
        self.assertEqual([c for c in after if c != "-s emulator-5554 shell getprop qemu.agiw.smoke"], [])
        self.assertNotIn("emulator smoke passed", result.stdout)

    def test_contract_accepts_shell_layout_path_from_either_working_directory(self):
        core = ROOT / "android/monitor-core"
        shell = (core / "check.sh").read_text()
        source = shell.split("<<'PY'\n", 1)[1].split("\nPY", 1)[0]
        # Preserve '..': this is the actual argument from check.sh, not a
        # normalized substitute that would miss its CI path-resolution defect.
        layout = str(core / "../app/src/main/res/layout")
        for cwd in (ROOT, core):
            with self.subTest(cwd=cwd.name):
                result = subprocess.run(
                    [sys.executable, "-", layout], input=source, text=True, capture_output=True, cwd=cwd, timeout=10
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("android layouts: ids and clipping checked", result.stdout)
                self.assertIn("status widget:", result.stdout)


if __name__ == "__main__":
    unittest.main()
