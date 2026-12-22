# Development

Run these commands from the repository root. See the [README](../README.md) for the released application and prerequisites.

## Try the local view

On a Mac with Python 3, clone this repository and run from its root:

```sh
python3 -B server.py --port 8765
```

The server prints a JSON line containing its port and process ID, without a capability. Standalone launches are observation-only: control POSTs require the per-launch capability delivered by the native shell over its private stdin pipe. Open `http://127.0.0.1:8765/` in a browser; press Ctrl-C in the terminal to stop it. This starts the observer on loopback. Runtime cards can show unavailable or unknown when optional local model, router, or Windows worker services are absent.

## Source checks

For an isolated source checkout, run the GitHub runner's test commands:

```sh
MONITOR_ALLOW_ROUTER_FIXTURE_SKIP=1 PYTHONDONTWRITEBYTECODE=1 PYTHONWARNINGS=error python3 -B -m unittest discover -p 'test_*.py' -q
node --require ./test_support/warnings-as-errors.cjs --test test_*.mjs
(cd windows && PYTHONDONTWRITEBYTECODE=1 PYTHONWARNINGS=error python3 -B -m unittest discover -s tests -p 'test_*.py' -q)
```

An Ubuntu job emulates `forced-colors: active` in Chromium for `/` and `/monitor`, in light and dark. It checks that the selected option and the focused control keep an outline or a border, and that laid-out text stays painted. That job is browser emulation. Windows High Contrast on hardware: NOT_RUN.

Run these browser checks on hosted Linux CI or the PC. On Linux, the forced-colors job uses:

```sh
npm install --prefix /tmp/pw playwright@1.49.1
(cd /tmp/pw && npx playwright install chromium)
NODE_PATH=/tmp/pw/node_modules node checks/forced-colors-emulation.mjs
```

The runner also checks the Mac build inputs: `bash -n` on `build.sh`, `login-agent.sh` and `package-release.sh`, `plutil -lint Info.plist`, an arm64 `swiftc -typecheck` of `Monitor.swift` and `JevKeychain.swift`, `python3 -B bundle_nisi.py --verify` and `node --check` on `web/components.js` and `web/monitor.mjs` ([source-checks.yml](../.github/workflows/source-checks.yml)). On macOS, the Windows tests need a `TMPDIR` without symbolic links anywhere in its path.

CI runs the Python suites on both 3.9 (the supported minimum) and 3.14. The CLI suite is `PYTHONDONTWRITEBYTECODE=1 python3 -B -m unittest discover -s tests_cli -q`. The CI app typecheck targets arm64. Source tests and the isolated Swift policy harness run on the CI host architecture; passing those on Intel does not establish native Apple silicon runtime acceptance.

Some router integration cases need writers from a separate project. The explicit allowance permits a skip only when those writers are absent; without it, missing writers fail the test. Report the actual skips alongside passes. The tests use fixtures and mocked model calls, so a passing source suite does not establish a live route.

Independent coverage runs without the router in `test_router_contract.py`, against the public fixture writers in `test_support/router_contract/`. The `test_telemetry.py` ones need macOS `lsof` and are skipped elsewhere. A pass there shows that the Monitor reads a journal shaped as the [router state contract](router-state-contract.md) describes. It is not router acceptance, and it does not change the skip count above.

Telemetry fixtures should patch the name where the caller looks it up. For the fallback in `telemetry._native_api_endpoint()`, patch `telemetry_inventory._API_PORT`. For JSON decoding in `telemetry._fold_windows_journal()`, patch `telemetry_windows_evidence._json_object`. For decoding in `telemetry._safe_file()`, patch `telemetry_records._json_object`. Calls made inside `telemetry.py` still use its own bindings.

The native app supports Apple silicon only. `build.sh` requires a native arm64 macOS terminal; Intel Macs and Rosetta shells are refused before creating installation paths. It compiles and signs the app, then replaces `$HOME/Applications/Inference Monitor.app` when its owner lock permits. Do not run it as a read-only build check. The installer intentionally writes into the local Applications directory and does not publish content elsewhere.

`build.sh` signs with a certificate that carries an Apple Team ID and refuses ad hoc or self-signed identities. Keychain items made by a program without a Team ID are tied to that one build's code hash, so a rebuild loses the saved Jev key. With a Team ID, every rebuild signed by the same team keeps access. Without `MONITOR_SIGN_IDENTITY`, it uses the only Developer ID Application identity from `security find-identity -v -p codesigning`, or else the only Apple Development identity; any other count stops the build. The keychain matches the helper's designated requirement, which holds both the Team ID and the signing identifier, so the helper is always signed with the identifier `JevKeychain`, the same as `package-release.sh` gives it. A Jev key saved by an earlier ad hoc build stays tied to that build: save it again once from Components after the first Team ID build. Run `build.sh` outside a command sandbox; inside one, `security find-identity` lists no identities and the build stops.

### Build a distribution candidate

These instructions package the full Developer ID edition. The Mac App Store edition is a separate application with its own feature scope and validation; it has a separate release process.

`package-release.sh` builds and signs in a temporary folder under `${TMPDIR:-/tmp}` without installing or launching the app. Keep that folder outside synced storage so sync metadata cannot interfere with signing. The script copies the verified DMG and manifest to `MONITOR_RELEASE_OUTPUT_DIR` (default `dist/`), compares both copies byte for byte and renames them within that directory. It refuses existing outputs, a symlinked output directory or overlapping build and output directories.

Packaging requires a clean source tree, an exact Developer ID Application identity in `MONITOR_RELEASE_SIGN_IDENTITY`, and secure Apple timestamps. It verifies the mounted DMG against frozen inputs, including LICENSE and NOTICE, and writes a manifest with source, toolchain, input and installation-note hashes. Missing, empty or symlinked legal inputs stop the build before output creation. `MONITOR_RELEASE_ALLOW_DIRTY=1` is only for local candidate checks; it marks the output dirty and must not be used for a release.

Both build scripts need Python and Rust 1.89 or later with the `aarch64-apple-darwin` target. Both include the signed `agiw-orchestrator` MCP server. The [server switch and manifest](rust-cutover-draft.md) describe the optional Rust observer, the signed binary hashes and a known limitation with worker defaults outside a checkout.

The packager always produces an arm64 app for Apple silicon Macs, independent of the macOS build host architecture. The app targets macOS 13 or later and by default needs Python 3.9 or later at `/opt/homebrew/bin/python3`, `/usr/local/bin/python3`, or `/usr/bin/python3`. The DMG contains the app, an `INSTALL.txt` note, LICENSE and NOTICE. The legal files also travel with the app in `Contents/Resources/Legal`. Distribution verification includes Apple notarization, ticket validation, a recorded final hash and a quarantined clean-Mac assessment. The repository does not contain the Xcode archive/export procedure used to produce the Build 7 ZIP, so `package-release.sh` does not reproduce that release artifact. The Build 7 ZIP was exported through Xcode with its app ticket attached; its clean-Mac assessment remains open as documented in the [status page](status.md#open-checks). See the [release checklist](release-checklist.md) for the clean-Mac procedure and receipt.

The Mac App Store edition and Windows installer have separate build and acceptance processes. Source checks in this repository do not establish a signed App Store build, native rendering, Windows installation, service behavior or release acceptance.

`python3 scripts/export-build-inputs.py <directory>` freezes the `web/` and `jaryo/` paths named by `build.sh` and the Windows files named by `windows/install.ps1`, with `PROVENANCE.txt` and `manifest.sha256`. The archive has no `.git` directory. A dirty tree is labeled dirty and is not a release input.

The `wrapper-patch/` directory contains integration material for a separately maintained Mac App Store wrapper. This checkout does not perform that wrapper's synchronization, archive or submission.

After choosing the Developer ID Application identity from `security find-identity -v -p codesigning`, run `MONITOR_RELEASE_SIGN_IDENTITY=<certificate-SHA-1> ./package-release.sh` from a clean checkout to create a signed candidate. Notarization, stapling, final hash verification, and a quarantined clean-Mac test remain separate gates.

The packager records the Xcode toolchain selected by `DEVELOPER_DIR` or
`xcode-select -p` and verifies that selection stays stable through packaging.

## Public Nisi CLI

To run the fixed demonstrations from this checkout, install **Node.js 22 or newer**, then use:

```sh
python3 -B bundle_nisi.py --verify
node vendor/nisi/package/bin/nisi.mjs --version
node vendor/nisi/package/bin/nisi.mjs demo
```

Expected results are package verification `PASS`, version `0.3.3`, and a demo report with `outcome: COMPLETED`, `reportStored: true`, and `modelCalls: 0`. The native app checks for an Apple-silicon Node installation at `/opt/homebrew/bin/node` or `/usr/local/bin/node`. Node is a separate prerequisite. Nisi's public CLI provides fixed demonstrations; applications can use its library APIs to define broader workflows. It does not include the private shared router or run arbitrary repository tasks from the command line. See the [vendored Nisi guide](../vendor/nisi/package/README.md).

### Local-only model example

Configure a compatible local chat server with JSON-schema output support and two different local models. With Node.js 22+, run from this repository’s root, replacing the two model-name placeholders:

```sh
node vendor/nisi/package/bin/nisi.mjs local-model \
  http://127.0.0.1:1234/v1/chat/completions AUTHOR_MODEL REVIEWER_MODEL
```

The fixed task generates `retry-config.json` as data. Nisi validates JSON, runs four assertions and sends the exact candidate and results to the reviewer. It allows one repair attempt within the total deadline; it prints a run report and returns a nonzero exit code when the workflow does not complete. Invalid endpoint/model arguments fail before inference.

Use a server configured to execute both models locally; a loopback address alone does not establish where a proxy runs inference. No Jev key or hosted provider is required by this example. It does not run arbitrary repository tasks or execute generated programs. The native GitHub app’s model-free self-check remains a separate entry point. Model weights and the server are installed and managed separately.
