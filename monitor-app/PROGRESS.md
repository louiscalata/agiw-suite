# Native monitor foundation

Codex (GPT-6) wrote all changes in this lane, including the Swift application, shared models, screen stubs, fixtures, tests, check script and documentation. All work is local and unstaged on `mac-gap-monitor-redesign-20261221`.

| Date (PST) | Completed |
| --- | --- |
| 2026-12-21 | Checked Astra against the two observers and the web readers. Applied the agreed badge, restart, observer and font decisions. |
| 2026-12-21 | Built the shared model, observer link, controls, SwiftUI shell, treatments and [ten screen contracts](INTERFACES.md). |
| 2026-12-21 | Corrected numeric pressure, recorded heartbeat handling and unreadable auto-unload status. Verified both compiler modes. |

## Contract findings

The argument list, stdin line, stdout record, loopback host and proposed POST bodies match. No observer change is required. These are the differences and details beyond the abbreviated examples.

- `server.py:416–424,749–763`, `inference_collect.py:51–76` and Rust `server/handler.rs:441–456` put the collector in `collectorDiagnostics[].stage`. The list may be empty. A later collector failure can arrive in a 200 carrying old evidence. There is no separate stall field. A starting 503 has no failure deadline.
- `server.py:563–591,1192–1246`, `live_feed.py:96–145` and `fleet_state.py:417–471` separate full reads, overlays and per-fact expiry. Registry is optional. A known positive count can survive partial coverage. Zero requires complete evidence. Client choices are dated metadata per `client_models.py:506–560`. The native reader derives workloads from route rows and Windows jobs. Partial activity may lack a schema and count evidence.
- `mem_guard.py:1115–1137,1386–1434` supplies integer pressure, a textual level, its own sample time and a separate source row. `telemetry.py:2661–2669,3045–3065` uses recorded for a fresh worker heartbeat and for a proxy that cannot establish local residency. The native reader rejects future clocks even where web readers allow small skew.
- `server.py:839–884` returns synchronous **200** for auto-unload and **202** for asynchronous acceptance. `auto_unload.py:503–546` can report false on a read error. The native reader checks the failure marker. `model_control.py:680–685` can confirm inventory while command status remains failed. Model operation IDs are strings. Owner operation IDs are integers. Nisi and Jev settle through their parent GET routes and lack operation IDs. A lost reply stays unattributed when no new matching operation can be identified.
- `server.py:189–207,766–780,878–884,1396–1431` provides cached readiness only. Inference readiness remains unknown. L2 requires an explicit launch flag. This build leaves it closed. Ordinary model and automatic-unload controls have separate eligibility. Unconfigured check jobs return 200 with unknown status and an empty list at `server.py:886–898`.
- `suite_monitor.py:177–202` has a string schema and ISO generation time. `eci_tuning.py:1040–1088` can return pending or unknown without rankings or a schema. Policy and activation are separate. Snapshot bodies must be below 2,000,000 bytes. The native tuning cap is 4 MiB exclusive to accommodate the 2 MiB dataset projection plus policy. Setup derives from existing endpoints.
- `rust/agiw-orchestrator-mcp/src/checkout.rs:25–44` requires both `bundle_nisi.py` and a readable `pyproject.toml` naming project `agiw`. For the Python build Codex chose the first path in `build.sh:36`, `/opt/homebrew/bin/python3`, with no interpreter search. Confirm that choice at cutover.

## Verification

Both commands exited 0 with seven passing test executables and zero skips each. Output was identical in both modes. The version banner reports the compiler host. The explicit deployment target is macOS 13.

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

Fixture sources include `test_support/fleet-state.json`, `test_model_control.py`, `test_model_control.mjs`, `test_monitor_ui.mjs`, `test_suite_monitor.py`, `test_eci_tuning.py`, `test_eci_jobs.py`, `test_online_code_repair.py`, `test_bundled_components.py` and `test_jev_connection.py`. The fixtures use synthetic identities and producer-shaped subsets.

## File line counts

Paths are relative to `monitor-app/`. Each number is a newline count.

| Folder | File and lines |
| --- | --- |
| `App` | `Dashboard.swift 251`, `InferenceMonitor.swift 214`, `Jaryo.swift 96`, `SharedViews.swift 123` |
| `Core` | `Controls.swift 531`, `EvaluationPage.swift 260`, `Evidence.swift 367`, `MonitorModel.swift 298`, `ObserverClient.swift 158`, `ObserverProcess.swift 183`, `PageLoading.swift 64`, `Pages.swift 150`, `Preferences.swift 92`, `Snapshot.swift 315`, `SuitePage.swift 151`, `Supervisor.swift 191` |
| `Screens` | `ActivityScreen.swift 13`, `CompactScreen.swift 13`, `ComponentsScreen.swift 15`, `DiagnosticsScreen.swift 16`, `EvaluationScreen.swift 12`, `MachinesScreen.swift 12`, `ModelsScreen.swift 16`, `OverviewScreen.swift 12`, `SetupScreen.swift 13`, `SuiteScreen.swift 12` |
| `Tests` | `ControlTests.swift 238`, `EvidenceTests.swift 175`, `HTTPTests.swift 101`, `MonitorModelTests.swift 105`, `PageTests.swift 139`, `PreferencesTests.swift 77`, `SupervisorTests.swift 152`, `Support.swift 12` |
| `Tests/Fixtures` | `control-inventory.json 30`, `page-components.json 18`, `page-evaluation.json 66`, `page-jev.json 5`, `page-jobs.json 25`, `page-readiness.json 15`, `page-suite.json 61`, `snapshot.json 469` |
| `.` | `DESIGN.md 19`, `INTERFACES.md 105`, `check.sh 19`, `PROGRESS.md 62` |

## Remaining work

Screen bodies and [cutover](INTERFACES.md#cutover) are intentionally deferred. App launch, live HTTP, actual observer processes, Keychain operations, Ventura UI, accessibility, screenshot jury, signing, installation and CI are **NOT_RUN**. CPU and memory are **Not measured**. The local task cache could not access its disk. The external board was absent. This file keeps the lane update in scope. Service-based reviews and Jev were excluded by the offline and file boundaries.
