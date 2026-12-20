# AGIW Suite

A menu-bar monitor for engineers who run local models: activity, memory pressure, worker status, and explicit load and unload.

**Status:** The Mac app 1.2.0 (16) is Developer ID signed and notarized by Apple. The Windows and Android editions are source previews, and native hardware checks remain incomplete.

**Run the local observer (Python 3.9+):**

```sh
git clone https://github.com/louiscalata/agiw-suite.git
cd agiw-suite
python3 -B server.py --port 8765
```

Open `http://127.0.0.1:8765/`; this source observer is not the Mac app. See [CONTRIBUTING.md](CONTRIBUTING.md), [SECURITY.md](SECURITY.md), and [LICENSE](LICENSE).

[![CLI](https://github.com/louiscalata/agiw-suite/actions/workflows/cli.yml/badge.svg)](https://github.com/louiscalata/agiw-suite/actions/workflows/cli.yml)
[![Windows edition](https://github.com/louiscalata/agiw-suite/actions/workflows/windows-edition.yml/badge.svg)](https://github.com/louiscalata/agiw-suite/actions/workflows/windows-edition.yml)
[![License](https://img.shields.io/badge/license-Apache%202.0-blue.svg)](LICENSE)

The latest Mac download is **1.2.0 (16)** for Apple silicon, macOS 13 or later. It is available only on GitHub. The notarization ticket is stapled to the DMG. There is no Mac App Store release. The earlier [v1.1.0](https://github.com/louiscalata/agiw-suite/releases/tag/v1.1.0) tag contains source only. No screen capture of the Jaryo interface is stored in this repository.

AGIW Suite is not published to npm or PyPI. Use the [AGIW Suite GitHub repository](https://github.com/louiscalata/agiw-suite); verify the owner before installing packages with a matching name.

**[Download 1.2.0 (16)](https://github.com/louiscalata/agiw-suite/releases/download/v1.2.0/AGIW-Inference-Monitor-1.2.0-arm64.dmg)** · [SHA-256](https://github.com/louiscalata/agiw-suite/releases/download/v1.2.0/AGIW-Inference-Monitor-1.2.0-arm64.dmg.sha256) · [v1.2.0 release notes](https://github.com/louiscalata/agiw-suite/releases/tag/v1.2.0)

The previous 1.1.1 (15) DMG was Developer ID signed without Apple notarization. The 1.2.0 app requires a per-launch capability on its local control routes. The older 1.0.0 (7) ZIP remains affected by the local-control authentication issue described in [Security](SECURITY.md#known-issue-in-v100-build-7-local-control-authentication).

## What is verified

| Surface | State |
| --- | --- |
| Mac download 1.2.0 (16) | Quarantined first open **PASSED** on 19 December 2026 on a clean macOS 27.3 VM without Python 3. Gatekeeper accepted the app as notarized. The app showed “Python 3 is unavailable”. The `stapler`, `codesign` and `spctl` checks passed only on the maintainer’s Mac. |
| Native macOS GUI | **Not yet verified on hardware.** |
| Windows installer | **Not yet released.** The Windows code in this repository is a preview. |
| Galaxy Z Flip6 inner and cover screens | **Not yet tested on a physical Galaxy Z Flip6.** |
| This checkout's loopback observer | Starts with the command below. It does not replace the Mac app. |
| `agiw` command | Installs from this checkout. On Linux every command refuses and changes nothing. |

<a id="install-the-100-download"></a>

## Install the Mac app

Requirements (Apple silicon, macOS 13 or later):

- Readings require Python 3.9+ at `/opt/homebrew/bin/python3`, `/usr/local/bin/python3` or `/usr/bin/python3`. The one at `/usr/bin` needs the Xcode Command Line Tools (`xcode-select --install`).
- Optional: Apple-silicon (arm64) Node.js 22+ at `/opt/homebrew/bin/node` or `/usr/local/bin/node`, for the Nisi self-check. Nisi is the public workflow engine bundled with the app.
- Model weights and services such as LM Studio are separate.

Expected DMG SHA-256 is `c76d8c1a9c3169ce4933fb05a4ef0e426f918b36c5a4fb7718a4adc4d5405351`.

1. Put the DMG and its checksum file in one folder. Run `shasum -a 256 -c AGIW-Inference-Monitor-1.2.0-arm64.dmg.sha256` and expect `OK`.
2. Open the DMG, quit any running copy of the app, and copy `Inference Monitor.app` into Applications.
3. Open the app. It opens normally after the macOS “downloaded from the internet” prompt. Click the chip icon in the menu bar for the compact monitor, or right-click it and choose **Open Dashboard Window**.
4. Expect your LM Studio models and Mac memory readings. A reading that is missing or stale shows as unknown.
5. Optional: open **Browse → Nisi & optional components**, then click **Run Nisi self-check** to run the fixed offline check.

Next: [docs/activation.md](docs/activation.md) connects LM Studio, Nisi and Jev and sets up start at login.

## Quickstart from this checkout

Python 3.9 or newer. From the repository root:

```sh
python3 -B server.py --port 8765
```

On successful startup, stdout contains one JSON line with the bound port and process ID, such as `{"port": 8765, "pid": 12345}`. Errors and optional feature diagnostics go to stderr. The observer listens on `127.0.0.1` only. Open [http://127.0.0.1:8765/](http://127.0.0.1:8765/) for Overview and [http://127.0.0.1:8765/monitor](http://127.0.0.1:8765/monitor) for the inference map. Press Ctrl-C to stop. Without LM Studio, readings stay unknown. A standalone process returns HTTP 403 for control requests. The native Mac app supplies the per-launch capability needed for control.

The separate `agiw` command pairs a Mac and a Windows PC. It is not the monitor.

## AGIW Suite Monitor

`/suite` and `/api/suite` show local lanes, frontier and agent lanes, Jev and Nisi, and pipeline tiers with their escalation order. The monitor reads local metadata and read-only lane probes. It never starts a model or coding task.

Run `python3 -B server.py --port 8765`, then open `http://127.0.0.1:8765/suite`. For terminal output, use `python3 -B suite_monitor.py --once`, `--watch 5`, or `--json`. Record a route with `python3 -B suite_monitor.py route --task TASK --lane LANE [--from LANE] [--outcome OUTCOME]`.

Configuration lives at `~/.config/agiw/suite-monitor.json`; see [the example](docs/suite-monitor.example.json). Unknown is never 0. Probes use read-only GET requests, record no completions, never probe port 1234, and show no secrets. See the [suite monitor contract](docs/suite-monitor.md).

```sh
python3 -m pip install .
python3 -m agiw --version
```

Expect `agiw 1.1.0 (agiw-peer/2)`. A user install may also place an `agiw` script in `~/.local/bin`. If that directory is not on `PATH`, `python3 -m agiw` is the form that runs. On Linux the version flag prints, and every command exits 2 with `Linux is not supported`.

## How it works

The 1.2.0 (16) download bundles Nisi 0.3.3 and the `agiw-orchestrator` MCP server 0.1.0.

1. The app starts a local Python process (the observer) that listens only on IPv4 loopback.
2. The observer samples the Mac: LM Studio inventory and activity, memory pressure and best-effort GPU readings. It can also read a separately configured Windows PC worker through SSH forwards.
3. The app window shows the readings.
4. You change state only through explicit controls, such as guarded model load or unload. Opening the app starts no coding task or model.
5. Optional: run Nisi's self-check, or one fixed Jev connectivity check.

A separate peer link between machines is off by default. When enabled, it listens on the LAN ([SECURITY.md](SECURITY.md#network-boundaries)). Feature overview: [docs/features.md](docs/features.md). Release status: [docs/status.md](docs/status.md). Notes for 1.1.0: [docs/release-notes/v1.1.0.md](docs/release-notes/v1.1.0.md). Changes: [CHANGELOG.md](CHANGELOG.md).

## Limits

- **NOT_RUN on the clean VM.** The unauthenticated control POST check, running the app with Python 3 installed, native rendering with live readings, the Nisi self-check and the Jev credential lifecycle. No completed receipt is stored, so the full clean-Mac install checklist for 1.2.0 stays **NOT_RUN**.
- **Other platforms.** The Windows installer has not been released. The Android monitor has not been tested on a physical Galaxy Z Flip6.
- **Not measured.** There is no measured AGIW speedup. Recorded tokens/s describe separately configured workers and cannot be compared across machines. A loaded model alone does not prove active generation. See [docs/performance.md](docs/performance.md).
- **Jev data.** Check Jev connection sends your key and one fixed test request to TypeSafe. It tests connectivity only, and charges may apply. See [Jev](docs/features.md#jev-optional).
- **Separate pieces.** Model weights, LM Studio, the private router and external Windows workers are not bundled. The Windows edition source in `windows/` is an unreleased preview. The Android tree is a read-only monitor, not a store build.

## Learn more

- [docs/activation.md](docs/activation.md): after installing, to connect models, Nisi and Jev.
- [docs/features.md](docs/features.md): every feature, the local-only pipeline, Nisi, and what Jev sends.
- [docs/status.md](docs/status.md): release status and open checks.
- [docs/architecture.md](docs/architecture.md): process boundaries, local HTTP routes and guardrails.
- [docs/development.md](docs/development.md): to run the local view, source checks and builds.
- [docs/cli.md](docs/cli.md): the separate `agiw` command-line tool that pairs a Mac and a Windows PC.
- [docs/README.md](docs/README.md): every other document and the repository layout.

## Support and license

- Report bugs by [opening an issue](https://github.com/louiscalata/agiw-suite/issues) with sanitized steps. Contributions: [CONTRIBUTING.md](CONTRIBUTING.md).
- Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md). Keep credentials and private hostnames out of public issues.
- License: [Apache License, Version 2.0](LICENSE). Copyright 2026 Louis Calata. See [NOTICE](NOTICE).
