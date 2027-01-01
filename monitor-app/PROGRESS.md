# Native monitor foundation

The foundation is committed at `a69d5d0`, observer recovery at `e86f8efc` and all ten screens at `0e3b2c6a`. Codex (GPT-6) wrote the observer recovery, interpreter selection, tests and documentation below. The IBM Plex font work is next to be committed on `mac-gap-monitor-redesign-20261221`.

| Date (PST) | Completed |
| --- | --- |
| 2026-12-21 | Checked Astra against the two observers and the web readers. Applied the agreed badge, restart, observer and font decisions. |
| 2026-12-21 | Built the shared model, observer link, controls, SwiftUI shell, treatments and [ten screen contracts](INTERFACES.md). |
| 2026-12-21 | Corrected numeric pressure, recorded heartbeat handling and unreadable auto-unload status. Verified both compiler modes. |
| 2026-12-21 | Checked interpreter selection against `origin/main` at `f2f1a658` and bind diagnostics against both observers. |
| 2026-12-21 | Added five-poll recovery, failure counts and asynchronous retirement. Kept the screen contracts and the existing Retry action. |
| 2026-12-21 | Passed both checks against the checkout and repeated the strict model tests 50 times with a simulated child. |
| 2026-12-21 | Codex (GPT-6) verified the preview inherits the four IBM Plex files and licence from build.sh. A standalone CoreText probe resolved all four files on macOS 27.3. |
| 2026-12-21 | Codex (GPT-6) added process-only font registration. Startup checks each file’s PostScript name and resolved URL before observation. A font failure names the file and ends startup. |
| 2026-12-21 | Codex (GPT-6) mapped Jaryo roles to regular and bold Plex faces. Primary buttons and the compact AGIW heading use bold body text. The menu bar label keeps its native font. |
| 2026-12-21 | Codex (GPT-6) added PlexFontTests for process scope, PostScript names, source URLs and typed failures for missing, swapped and empty files. |
| 2026-12-21 | Codex (GPT-6) verified the standalone test using TMPDIR and the registered face’s scope attribute, then updated DESIGN.md, INTERFACES.md and the preview notes. |
| 2026-12-21 | Codex (GPT-6) ran both check.sh modes on macOS 27.3. Each exited 0 with the app typecheck and eight passing test programs. A separate SwiftUI check matched all 48 role, scale and family combinations. |
| 2026-12-21 | Codex (GPT-6) reproduced the collision in PlexFontTests on macOS 27.3. All four temporary copies registered for the process. PlexFont.register threw registrationFailed("ibm-plex-sans-400.woff2") and all four names resolved to the copies. |
| 2026-12-21 | Codex (GPT-6) repeated the registrations directly in a fresh test process. CoreText returned true for all four bundled URLs. Name lookup chose the copies for Sans Regular and both Mono faces, and the bundled file for Sans Bold. |
| 2026-12-21 | Codex (GPT-6) removed app registration and name lookup. Startup validates each descriptor and the resulting font’s name and URL. Jaryo passes sized copies of those fonts to SwiftUI. The regression checks competing copies and missing, swapped and empty files. |
| 2026-12-21 | Codex (GPT-6) verified the fix on macOS 27.3. Both check.sh runs (default and Swift 5 with complete concurrency checking) exited 0 with the app typecheck and eight passing test programs each. A standalone SwiftUI test matched all 48 role, scale and family combinations with competing copies registered. |

The font checks target macOS 13. Registration support no longer matters for the app. Whether CoreText on macOS 13 can decode these WOFF2 files and create fonts from their descriptors remains unverified. The installed headers do not specify WOFF2 support. App launch and preview remain unverified. The local task cache could not access its disk. The shared board and Jev checks require network access and were excluded from this offline task.

## Observer recovery

**Restart used to block the main thread.** Both restart and quit called the same synchronous stop loop on the main actor. It waits up to 1.5 seconds after termination before sending SIGKILL. Restart now runs that work on a background queue. The retry delay runs concurrently. Launch preparation waits for the stop to finish, then checks the interpreter off the main thread. The main actor checks the generation again before spawning. Quit remains synchronous and drains a pending stop.

- A timeout, transport error or invalid snapshot counts as a failed poll. The compact view and dashboard display the cause, count and next step through the existing phase detail. Five failures retire the child. Losses share the 1, 2 and 4 second delays, then require Retry. A valid snapshot clears the count even when its readings are stale. Resetting the restart budget still requires 60 seconds of fresh observations.
- A 503 with `status: starting` leaves the failure count unchanged. Late generations cannot advance or clear it. HTTP 404 and unsupported schemas require manual Retry.
- Python `server.py:1434` and Rust `rust/agiw-orchestrator-mcp/src/server/launch.rs:212–224` both emit `server.py: cannot bind to 127.0.0.1:`. Startup checks line prefixes across chunks within the first 2,048 stderr bytes. A pending exit or stdout EOF cannot hide this cause. The app retains no stderr text.
- The Python edition checks `/opt/homebrew/bin/python3`, `/usr/local/bin/python3`, then `/usr/bin/python3`. The last path needs an executable Python under the developer directory from `/usr/bin/xcode-select -p`. The release documents Python 3.9+ and a manual version check. Its app does not run a version probe. The Rust edition never checks Python. See `f2f1a658` in `Monitor.swift:149–190,738–745`, `build.sh:36–42`, `package-release.sh:225–230` and `test_monitor_python.py`.

## Contract findings

The argument list, stdin line, stdout record, loopback host and proposed POST bodies match. No observer change is required. These are the differences and details beyond the abbreviated examples.

- `server.py:416–424,749–763`, `inference_collect.py:51–76` and Rust `server/handler.rs:441–456` put the collector in `collectorDiagnostics[].stage`. The list may be empty. A later collector failure can arrive in a 200 carrying old evidence. There is no separate stall field. A starting 503 has no failure deadline.
- `server.py:563–591,1192–1246`, `live_feed.py:96–145` and `fleet_state.py:417–471` separate full reads, overlays and per-fact expiry. Registry is optional. A known positive count can survive partial coverage. Zero requires complete evidence. Client choices are dated metadata per `client_models.py:506–560`. The native reader derives workloads from route rows and Windows jobs. Partial activity may lack a schema and count evidence.
- `mem_guard.py:1115–1137,1386–1434` supplies integer pressure, a textual level, its own sample time and a separate source row. `telemetry.py:2661–2669,3045–3065` uses recorded for a fresh worker heartbeat and for a proxy that cannot establish local residency. The native reader rejects future clocks even where web readers allow small skew.
- `server.py:839–884` returns synchronous **200** for auto-unload and **202** for asynchronous acceptance. `auto_unload.py:503–546` can report false on a read error. The native reader checks the failure marker. `model_control.py:680–685` can confirm inventory while command status remains failed. Model operation IDs are strings. Owner operation IDs are integers. Nisi and Jev settle through their parent GET routes and lack operation IDs. A lost reply stays unattributed when no new matching operation can be identified.
- `server.py:189–207,766–780,878–884,1396–1431` provides cached readiness only. Inference readiness remains unknown. L2 requires an explicit launch flag. This build leaves it closed. Ordinary model and automatic-unload controls have separate eligibility. Unconfigured check jobs return 200 with unknown status and an empty list at `server.py:886–898`.
- `suite_monitor.py:177–202` has a string schema and ISO generation time. `eci_tuning.py:1040–1088` can return pending or unknown without rankings or a schema. Policy and activation are separate. Snapshot bodies must be below 2,000,000 bytes. The native tuning cap is 4 MiB exclusive to accommodate the 2 MiB dataset projection plus policy. Setup derives from existing endpoints.
- `rust/agiw-orchestrator-mcp/src/checkout.rs:25–44` requires both `bundle_nisi.py` and a readable `pyproject.toml` naming project `agiw`.

## Foundation verification

Both commands exited 0 with seven passing test executables, zero warnings and zero skips each. They typechecked the checkout directly. The version banner reports the compiler host. The explicit deployment target is macOS 13.

```sh
./monitor-app/check.sh
./monitor-app/check.sh -swift-version 5 -strict-concurrency=complete
```

```text
swift-driver version: 1.168.6 Apple Swift version 6.4.4 (swiftlang-6.4.4.3.6 clang-2100.5.3.3)
Target: arm64-apple-macosx27.3.0
PASS app typecheck arm64-apple-macosx13.0 -warnings-as-errors
PASS ControlTests
PASS EvidenceTests
PASS HTTPTests
PASS MonitorModelTests
PASS PageTests
PASS PreferencesTests
PASS SupervisorTests
```

The strict `MonitorModelTests` executable also passed 50 of 50 repeated runs. Its simulated stop holds the child until the main actor reaches the launch deadline, then tests both replacement and quit. The tests inject interpreter probes, child handles, clocks and HTTP responses.

Fixture sources include `test_support/fleet-state.json`, `test_model_control.py`, `test_model_control.mjs`, `test_monitor_ui.mjs`, `test_suite_monitor.py`, `test_eci_tuning.py`, `test_eci_jobs.py`, `test_online_code_repair.py`, `test_bundled_components.py` and `test_jev_connection.py`. The fixtures use synthetic identities and producer-shaped subsets.

## File line counts

Paths are relative to `monitor-app/`. Each number is a newline count. Screen counts refer to the committed stubs at `a69d5d0`.

| Folder | File and lines |
| --- | --- |
| `App` | `Dashboard.swift 251`, `InferenceMonitor.swift 214`, `Jaryo.swift 96`, `SharedViews.swift 123` |
| `Core` | `Controls.swift 531`, `EvaluationPage.swift 260`, `Evidence.swift 367`, `MonitorModel.swift 322`, `ObserverClient.swift 159`, `ObserverProcess.swift 266`, `PageLoading.swift 64`, `Pages.swift 150`, `Preferences.swift 92`, `Snapshot.swift 315`, `SuitePage.swift 151`, `Supervisor.swift 208` |
| `Screens` | `ActivityScreen.swift 13`, `CompactScreen.swift 13`, `ComponentsScreen.swift 15`, `DiagnosticsScreen.swift 16`, `EvaluationScreen.swift 12`, `MachinesScreen.swift 12`, `ModelsScreen.swift 16`, `OverviewScreen.swift 12`, `SetupScreen.swift 13`, `SuiteScreen.swift 12` |
| `Tests` | `ControlTests.swift 238`, `EvidenceTests.swift 175`, `HTTPTests.swift 101`, `MonitorModelTests.swift 185`, `PageTests.swift 139`, `PreferencesTests.swift 124`, `SupervisorTests.swift 253`, `Support.swift 12` |
| `Tests/Fixtures` | `control-inventory.json 30`, `page-components.json 18`, `page-evaluation.json 66`, `page-jev.json 5`, `page-jobs.json 25`, `page-readiness.json 15`, `page-suite.json 61`, `snapshot.json 469` |
| `.` | `DESIGN.md 19`, `INTERFACES.md 105`, `check.sh 19`, `PROGRESS.md 76` |

## Foundation handoff

Screen bodies belong to the screen workers. [Cutover](INTERFACES.md#cutover) remains separate. App launch, live HTTP, actual observer processes, Keychain operations, Ventura UI, accessibility, screenshot jury, signing, installation and CI are **NOT_RUN**. CPU, memory and live interface timing are **Not measured**. The local task cache could not access its disk, the shared board was unavailable and Jev could not write its ledger. This file records the lane update.

## Native build checks

| Date (PST) | Work by Codex (GPT-6) |
| --- | --- |
| 2026-12-22 | A. Both packagers freeze the three production Swift trees. The optimized compile caught a button callback that needed `@escaping` in `ModelsScreen.swift`. Both native check modes passed after the fix, each with one typecheck and eight test programs. |
| 2026-12-22 | C. `check_app_link.py` linked the monitor and helper from each frozen inventory. All four standalone outputs reported arm64 and a macOS 13.0 minimum. The checker passed 13 unit tests. |
| 2026-12-22 | B. The Mac job retains the old shell and helper typechecks, runs both native checks and calls the link checker. Local navigation tests passed 11 of 11 and the four requested Node files passed 33 of 33. |

The two packaging scripts, tests that invoke them, loopback HTTP tests, GitHub Actions, packaged observers, signing, launch and installation were **NOT_RUN**. The local task cache could not access its disk. The shared board was unavailable and Jev requires network access.

## Offline packaging review

| Date (PST) | Work by Codex (GPT-6) |
| --- | --- |
| 2026-12-22 | Stubbed Git in the architecture fixture and restricted peer HTTP to each fixture's loopback port. The worktree index checksum stayed unchanged. |
| 2026-12-22 | Updated INSTALL.txt to name Components and “Run Nisi self-check”. The link checker now requires a new output under a resolved temporary root outside the checkout. |
| 2026-12-22 | Matched the checker's UTF-8 ordering to both packagers' C-locale traversal. The fake tools matched both extracted Swift commands for each script with the default, Python and Rust settings. |
| 2026-12-22 | Python 3.13.18 ran 140 tests across the seven requested modules. 133 passed, 0 skipped and 7 hit loopback bind restrictions (15 errors including subtests). Those 7 passed separately with in-process socket pairs and mocked UDP. Bash 3.2.57 syntax and ShellCheck 0.11.0 passed both scripts. Ruff 0.17.4 lint and format checks passed all 7 changed Python files. |

Real loopback exchanges, direct packaging runs, signing, installation and CI were **NOT_RUN** in this review. The task cache could not access its disk, the shared board was unavailable and Jev requires network access.

## Native fleet readings

2026-12-28 PST · Codex (GPT-6) reproduced the stale PC label, shared the full-sample display rule across Overview, Compact, Machines and the inspector, and extended EvidenceTests. The PC fixture showed Answering at 3 s and Stale at 3.01 s. Apple Swift 6.4.4 passed the app typecheck and all eight suites in both default and Swift 5 strict-concurrency modes. Live UI and observer checks were **NOT_RUN**.

2026-12-31 PST · Codex (GPT-6) reproduced the clock warning for Windows and Mac peers 0.5 s ahead, limited the 2 s allowance to peer machine reports, and added peerClocks to EvidenceTests. Only the four in-tolerance peer readings changed across 31 comparisons. Apple Swift 6.4.4 passed the app typecheck and all eight suites in default and Swift 5 strict-concurrency modes. Android does not read fleet machine facts. Live device checks were **NOT_RUN**.
