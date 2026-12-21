# Mac monitor server switch — draft for review

**Python stays the default.** Both `build.sh` and `package-release.sh` read
`MONITOR_SERVER` at build time. Unset or empty selects `python`. The only
other choice is `rust`. Before signing, each script writes the selected
string to `AGIWMonitorServer` in the staged app’s `Contents/Info.plist`.
The source plist stays unchanged.

For a separate disk image from a clean checkout, set
`MONITOR_RELEASE_SIGN_IDENTITY` to the Developer ID Application certificate
SHA-1 and run the following with a fresh output directory.

```sh
MONITOR_SERVER=rust MONITOR_RELEASE_OUTPUT_DIR="$HOME/Desktop/AGIW-Rust-Trial" ./package-release.sh
```

Desktop sync can add metadata that prevents app signing. Keep `TMPDIR` on
local, unsynced storage. The script builds and signs there, then copies the
verified disk image and manifest to the trial folder. It compares both copies
byte for byte before renaming them there. Existing outputs stop the build.

Quit the installed monitor before opening the copy on the disk image.
To switch back, quit that copy, eject the image and reopen the installed app.
`build.sh` replaces `~/Applications/Inference Monitor.app`. If you used it,
quit the app and restore the previous signed Python build or run
`MONITOR_SERVER=python ./build.sh`. Editing an installed app breaks its signature.

## What starts

On each launch or retry the app reads `AGIWMonitorServer` from its bundle.

- `rust` starts only `Contents/Resources/bin/agiw-monitor`. A missing file,
  symbolic link, directory or file without execute permission triggers
  the “Observer unavailable” error. There is no Python fallback.
- `python` uses the existing interpreter search order and runs
  `python3 -I -B -u server.py`, even if a Rust executable is present.
- A missing or invalid setting shows “Observer unavailable” and starts neither server.

Both servers receive `--port 0 --parent-pid <app PID>`
and run in `Contents/Resources` with the same environment. The app sends
the private control value over stdin, reads the port and child PID from one
JSON line on stdout, and keeps stderr separate. The same timeout, retries
and shutdown apply. A crash retries the selected server.

## What ships

The Swift app and its Keychain helper stay in `Contents/MacOS`. Both builds
keep the Python scripts, web pages, Jaryo assets and bundled Nisi. Python
is still needed for packaging. Rust builds require both arm64 programs
under `Contents/Resources/bin`. Only `agiw-monitor` starts with the
app. `agiw-status` is the command-line companion. The original Python
command remains at `Contents/Resources/agiw-status`.

Rust resolves its executable and walks up to the nearest folder containing
both `bundle_nisi.py` and `pyproject.toml` with `name = "agiw"` under
`[project]`. Both must sit directly in `Contents/Resources`, one level above
`bin`. Missing markers can prevent startup.

Cargo builds from frozen sources with the lockfile, offline, in release
mode. Both Cargo targets are present. A failed build or a missing, symlinked
or non-executable output for either program stops packaging. The scripts
sign the programs and helper before the app. The release script signs the
disk image, checks the mounted programs, compares the mounted plist with
the stamped copy and verifies the server choice. The manifest records that
choice, tool versions, source hashes and signed program hashes.

## Still open

A Rust build needs an installed Rust toolchain for `aarch64-apple-darwin`.
The Rust trial failed at app signing when it built on a synced Desktop.
Both build modes still need verification with the new staging location.
Disk image checks, launch, control, restart, shutdown and rollback remain open.

The owner must confirm the companion command and bundle layout, approve
the signing identity and any required entitlements, and decide when to
notarize, staple and verify the app on a clean Mac. The draft reuses the
existing identities and adds no entitlements or notarization step. Changing
the default requires a separate decision.
