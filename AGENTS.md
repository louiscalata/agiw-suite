# AGIW Suite

Agents working in this repository follow this file. AGIW is a menu-bar monitor for people who run local models: activity, memory pressure, worker status, and explicit load and unload.

## Ethos

A missing or stale reading is unknown. It is never idle, zero, quiet, or none. Opening the app starts no coding task and loads no model. The observer listens on `127.0.0.1` only. The LAN peer link stays off until someone turns it on. Source tests use fixtures and mocked calls. A green suite is not a device pass, a notarized app, or a measured speedup. When a check did not run, say NOT_RUN.

## Repository map

| Tree | What it is |
| --- | --- |
| Mac | `Monitor.swift`, `JevKeychain.swift`, `Info.plist`, `build.sh`, `login-agent.sh`, `package-release.sh`. Menu-bar app for Apple silicon, macOS 13 or later. |
| Windows | `windows/`. Preview tray and loopback observer. Not a released installer. |
| CLI | `agiw/`, `pyproject.toml`, `peer_link.py`, `machine_state.py`, `tests_cli/`. The `agiw` command pairs a Mac and a Windows PC. |
| Web | `web/`. Overview, `/monitor`, setup, components, identity, machines. `server.py` serves them. |
| Android | `android/`. Read-only monitor, version 1.1.0. Not a store package. |
| Jaryo | `jaryo/` kit, `web/jaryo.css`, `web/jaryo.mjs`, and the marks in `brand/`. |

Linux is retired as a product machine. On Linux product commands exit 2 and change nothing. Argument-parser `--help` and `--version` still work.

## Commands

Run these from the repository root. Python 3.9 is the supported minimum. CI also runs the observer suites on 3.14 and uses Node 22. Record the actual command, version, result and skip count for the revision being checked; historical counts are not verification of a new change.

```sh
python3 -B server.py --port 8765
```

Stdout is one JSON line, `{"port": 8765, "pid": ...}`. `http://127.0.0.1:8765/` and `/monitor` return HTTP 200. A control POST returns HTTP 403 until the Mac app supplies the per-launch capability. Ctrl-C stops the process.

```sh
MONITOR_ALLOW_ROUTER_FIXTURE_SKIP=1 PYTHONDONTWRITEBYTECODE=1 python3 -B -m unittest discover -p 'test_*.py' -q
node --require ./test_support/warnings-as-errors.cjs --test test_*.mjs \
  jaryo/mcp-recovery.test.mjs jaryo/demo/*.test.mjs preview-pilot/*.test.mjs \
  wrapper-patch/web-edition/test_adapt_rules.mjs \
  wrapper-patch/web-edition/test_edition_preferences.mjs \
  wrapper-patch/web-edition/test_jaryo_admission.mjs
(cd windows && PYTHONDONTWRITEBYTECODE=1 python3 -B -m unittest discover -s tests -p 'test_*.py' -q)
for f in build.sh login-agent.sh package-release.sh; do bash -n "$f" || exit 1; done
python3 -B bundle_nisi.py --verify
node --check web/components.js
node --check web/monitor.mjs
node vendor/nisi/package/bin/nisi.mjs --version
node vendor/nisi/package/bin/nisi.mjs demo
node jaryo/cli.mjs check
node jaryo/cli.mjs tokens
sh android/monitor-core/check.sh
python3 -B -m agiw --version
```

Expect exit 0. The Python runs print a skip count: router-writer cases, and on Linux the native Windows cases. Report that count. Skips are not acceptance. `MONITOR_ALLOW_ROUTER_FIXTURE_SKIP=1` skips a router dual-read case only when its writer is absent. Nisi verify prints `PASS` and `0.3.3`. The demo prints `COMPLETED`, `reportStored: true`, and `modelCalls: 0`. Jaryo check prints `ok`. `agiw --version` prints `agiw 1.1.0 (agiw-peer/2)`.

```sh
python3 -B -m agiw doctor
```

On Linux this exits 2. The message says Linux is not supported and nothing was changed.

### Mac

The Xcode steps in `.github/workflows/source-checks.yml` require macOS. `build.sh` replaces `$HOME/Applications/Inference Monitor.app` on an Apple silicon Mac. That is an install, not a source check. `package-release.sh` requires a Developer ID identity; neither script is a routine verification command.

### Windows

The `windows/` unittest above is the part that runs on Linux, with native cases skipped. The Windows edition workflow runs those cases on Windows. A PowerShell tray launch on a PC is NOT_RUN here.

### CLI

The CLI workflow runs `PYTHONDONTWRITEBYTECODE=1 python3 -B -m unittest discover -s tests_cli -q` on macOS, Windows and hosted Ubuntu. Tests inject the supported host kind on Linux; a Linux CI pass does not make Linux a supported product host.

### Android

`sh android/monitor-core/check.sh` checks source contracts and requires a Java runtime for its Java stage. Gradle lint, the debug APK and emulator smoke run in `.github/workflows/android.yml`. Report each stage separately. Emulator results do not establish physical-device acceptance.

### Web

`node --require ./test_support/warnings-as-errors.cjs --test test_*.mjs` and the two `node --check` lines cover the pages. Forced-colors emulation is the Ubuntu job in source checks. Windows High Contrast on hardware is NOT_RUN.

## CI

For Mac jobs in `source-checks.yml` and `cli.yml`, pushes to `main` use the configured `mac-m5` runner. Windows jobs in `cli.yml` and `windows-edition.yml` always use GitHub-hosted Windows, so `main` gets a Windows result even when the PC is off. The PC runner `pc-win` is used only by `windows-pc.yml`, which reruns both Windows suites on it. A newer push cancels an older `windows-pc.yml` run that is still waiting for the PC, so a stalled PC never blocks `main`. Every pull request uses GitHub-hosted runners.

| Workflow | When | Where |
| --- | --- | --- |
| `.github/workflows/source-checks.yml` | push to `main`, every pull request | Mac jobs use `mac-m5` or GitHub-hosted macOS as described above. Python 3.9/3.14 and Node 22. GitHub-hosted Ubuntu runs forced-colors, overview ink and the kit smoke. The combined required check is `monitor`. |
| `.github/workflows/rust-orchestrator-mcp.yml` | push to `main`, every pull request | GitHub-hosted Ubuntu and macOS. Rust parity tests use Python 3.13.18. |
| `.github/workflows/cli.yml` | path-filtered | Mac jobs use `mac-m5` or GitHub-hosted macOS as described above. Windows jobs use GitHub-hosted Windows. Linux fixture jobs use GitHub-hosted Ubuntu 24.04. Python 3.9/3.12. |
| `.github/workflows/windows-edition.yml` | path-filtered | GitHub-hosted Windows. Python 3.9/3.12 plus root and offline nested Node tests. |
| `.github/workflows/windows-pc.yml` | push to `main` (both suites' paths), workflow_dispatch | Calls `cli.yml` (Windows rows only) and `windows-edition.yml` on `pc-win`. Not a required check. |
| `.github/workflows/android.yml` | path-filtered | Hosted Ubuntu unit tests, lint, debug APK and an emulator smoke. |
| `.github/workflows/nisi-release-pin.yml` | weekly (Monday 16:00 UTC) and workflow_dispatch | Hosted Ubuntu. Compares the manifest SHA-256 and version pinned in `bundle_nisi.py` with the latest Nisi release and fails when the pin is behind. `contents: read` only. No secrets. |

The kit smoke uses Ubuntu 22.04 for compatibility with the pinned Chromium sandbox. Other hosted Ubuntu jobs keep their workflow-selected image. Inspect the workflow and current job receipts before claiming a runner or check passed. Registration and an online runner do not prove execution.

## Conventions

Python tests are unittest. JavaScript tests are `node --test`. Use `python3 -B` and `PYTHONDONTWRITEBYTECODE=1`. Keep a change in its tree: Mac files at the root, Windows under `windows/`, the command under `agiw/` and `tests_cli/`, pages under `web/`, the phone under `android/`, the kit under `jaryo/`. The license is Apache-2.0. Do not copy or adapt code from the GPL-licensed `old-phone-os` repository into AGIW Suite. Code may flow from AGIW Suite to `old-phone-os` under its license terms; preserve applicable notices and license obligations. AGIW Suite is not published to npm or PyPI; direct users to its GitHub repository and verify registry ownership before recommending a matching package. Leave credentials, private hostnames, and unsanitized machine state out of commits and issues. Use the existing `roadmap.md` as the canonical plan. Preserve source ownership and unrelated work. Push reviewed feature branches, then merge the exact reviewed head with a merge commit after the required checks pass; never bypass them. Longer notes: `CONTRIBUTING.md`, `docs/README.md`, `docs/development.md`, `docs/status.md`.

## Hard rules

- Do not copy or adapt code from `old-phone-os` into this Apache-2.0 repository. Code may flow from this repository to `old-phone-os` under its GPL-3.0-or-later terms.
- NEVER edit `AGIW.md`.
- The Mac app **1.2.0 (build 16)** bundles Nisi **0.3.3** and the `agiw-orchestrator` MCP server **0.1.0**. The CLI, Windows preview and Android monitor each identify as **1.1.0**.
- GitHub is the only source for `AGIW-Inference-Monitor-1.2.0-arm64.dmg`. The app is Developer ID signed and notarized by Apple. The ticket is stapled to the DMG.
- GitHub previously published **1.1.1 (build 15)** as `AGIW-Inference-Monitor-1.1.1-arm64.dmg`. It was built from `54479a100a05c29cd7eec182dd7411eaf2ccc219`, bundles Nisi **0.3.2**, and is Developer ID signed without Apple notarization. The older **1.0.0 (build 7)** download remains affected by the local-control authentication issue. [Release status](docs/status.md#release-status)
- No device installs. A Galaxy Z Flip6 install needs Louis. Leave the debug APK off a phone.
- No tags and no releases. Leave tags, GitHub releases, and publication alone. `package-release.sh` is not a release.
- Honest NOT_RUN. A skip, an emulator, a Linux refusal, or a check that did not run stays NOT_RUN or a reported skip. It is not hardware acceptance.
- The Mac never launches headless Chrome, Playwright, or Lighthouse. Browser tests run in hosted Linux CI or on the PC, and Chrome there uses `--use-mock-keychain --password-store=basic`.
- Reuse the existing runner mappings. Do not register, start, stop or restart runner services as a source-check step.

## Jaryo

Ink on paper. The accent is Copper `#C47A3A`, used for fills and focus with black labels on it, never as text. Text is Plex Sans. Code and figures are Plex Mono.

`node jaryo/cli.mjs tokens` prints `jaryo/tokens.json`. Its retained foundation records provisional Inter and surface `black-white`; `appliedChoiceFile` records the applied choice file and SHA-256, and `chosenFamilyIds` records all 17 choices. The Android color check allows `#000000` and `#FFFFFF` only. When web typography or accents diverge from the foundation, record and verify an explicit platform variant; do not silently change Android's fonts or palette. Keep token contracts, CSS, distribution assets and affected checks in agreement. D4 Split is rejected. Files in `jaryo/marks/` are studies, not the wordmark.
