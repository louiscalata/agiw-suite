# Mac monitor server switch — draft for review

**Python stays the default.** Both `build.sh` and `package-release.sh` read
`MONITOR_SERVER` at build time. Unset it or choose `python` for the existing
package without Rust. Choose `rust` to include the Rust programs. A failed
Rust build stops packaging. To switch back, quit the app and restore the
previous signed Python build or rebuild with `MONITOR_SERVER=python`.
Editing an installed bundle breaks its signature.

## What starts

The app starts `Contents/Resources/bin/agiw-monitor` if it is an executable
file. Otherwise it follows the existing Python search order and runs
`python3 -I -B -u server.py`. Both receive `--port 0 --parent-pid <app PID>`
and run in `Contents/Resources` with the same environment. The app sends
the private control value over stdin, reads the port and child PID from one
JSON line on stdout, and keeps stderr separate. The same timeout, retries
and shutdown apply. A crash retries the selected server.

## What ships

The Swift app and its Keychain helper stay in `Contents/MacOS`. Both builds
keep the Python scripts, web pages, Jaryo assets and bundled Nisi. Python
is still needed for packaging and fallback. Rust builds add two arm64
programs under `Contents/Resources/bin`. Only `agiw-monitor` starts with the
app. `agiw-status` is the command-line companion. The original Python
command remains at `Contents/Resources/agiw-status`.

Rust resolves its executable and walks up to the nearest folder containing
both `bundle_nisi.py` and `pyproject.toml` with `name = "agiw"` under
`[project]`. Both must sit directly in `Contents/Resources`, one level above
`bin`. Missing markers can abort startup.

Cargo builds from frozen sources with the lockfile, offline, in release
mode. The scripts sign the programs and helper before the app, then sign
the release disk image. The release script checks the mounted copies and
records tool versions, source hashes and signed program hashes in the manifest.

## Still open

The `agiw-monitor` target is pending on another branch. A Rust build needs
that target and an installed Rust toolchain for `aarch64-apple-darwin`.
Both builds, signing, disk image checks, launch, control, restart, shutdown
and rollback remain untested.

The owner must confirm the companion command and bundle layout, approve
the signing identity and any required entitlements, and decide when to
notarize, staple and verify the app on a clean Mac. The draft reuses the
existing identities and adds no entitlements or notarization step. Changing
the default requires a separate decision.
