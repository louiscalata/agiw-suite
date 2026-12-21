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
- `python` uses `MonitorPythonPolicy` to select Homebrew, then
  `/usr/local/bin/python3`, then `/usr/bin/python3`. The last path requires
  a Python executable in the active developer directory. The app runs
  `python3 -I -B -u server.py`, even if a Rust executable is present.
- A missing or invalid setting shows “Observer unavailable” and starts neither server.

Both servers receive `--port 0 --parent-pid <app PID>`
and run in `Contents/Resources` with the same environment. The app sends
the private control value over stdin, reads the port and child PID from one
JSON line on stdout, and keeps stderr separate. The same timeout, retries
and shutdown apply. A crash retries the selected server.

## What ships

Both modes ship the Swift app, its Keychain helper and the signed
`agiw-orchestrator` MCP server in `Contents/MacOS`. Both keep the Python
scripts, web pages, Jaryo assets and bundled Nisi. Packaging needs Python
and the Rust toolchain for `aarch64-apple-darwin`.

Rust mode adds `agiw-monitor` and `agiw-status` in `Contents/Resources/bin`.
Only the monitor starts with the app. It needs no Python interpreter.
The original Python command remains at `Contents/Resources/agiw-status`.
The Rust observer finds `bundle_nisi.py` and `pyproject.toml` with
`name = "agiw"` under `[project]` one level above `bin`.

The orchestrator in this checkout looks for those markers in its own
directory or an ancestor. The sibling Resources directory is outside that
search. Without an enclosing checkout, the first lookup of a worker lane
default aborts the orchestrator. The released 1.2.0 server compiled its
defaults into the executable.

## Build inputs and manifest

Both scripts freeze each crate’s `Cargo.toml`, `Cargo.lock` and full `src`
tree, plus `agiw-orchestrator-mcp/.cargo/config.toml` and
`preview-pilot/fleet-workers.json`. The lane file stays in the build
inputs. Cargo builds the selected programs together, offline and locked.
Each executable must be a regular, executable arm64 file. The scripts sign
the helper and programs before the app. The release script compares the
mounted programs and stamped plist to the staged copies and checks the
server selection. It rechecks the inputs and toolchain before publication.

The release script’s Python block and `agiw-build-glue release-manifest`
take the same arguments in this order.

```text
OUT FROZEN COMMIT DIRTY SCRIPT_HASH VERSION BUILD BUNDLE_ID ARCH
XCODE SDK SWIFTC CARGO_VERSION RUSTC_VERSION MCP_HASH DMG_HASH
INSTALL_HASH MONITOR_SERVER APP [INPUT ...]
```

Both modes record `monitorServer`, `cargoVersion`, `rustcVersion`, the signed
orchestrator’s path and SHA-256 in `mcpServer`, and the frozen files in
`inputSha256`. Rust mode adds `rustBinarySha256` for the two signed programs
under `Contents/Resources/bin`. The manifest uses app-relative paths.

## Still open

The Rust trial failed at app signing when it built on a synced Desktop.
Both build modes still need verification with the new staging location.
Disk image checks, launch, control, restart, shutdown and rollback remain open.

The owner must confirm the companion command and bundle layout, approve
the signing identity and any required entitlements, and decide when to
notarize, staple and verify the app on a clean Mac. The draft reuses the
existing identities and adds no entitlements or notarization step. Changing
the default requires a separate decision.
