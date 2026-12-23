# Mac screen contracts

Edit only your `Screens/<Name>Screen.swift`. Keep its memberwise initializer. The ten files compile in one module with `Core` and `App`. The shell owns connections, navigation, per-section search and selection, display pause, preferences, observer Retry, review sheets, settlement and quit. Screens never open a URL, start a task, read credentials or issue requests. Invoke only the supplied closures after user input.

## Shared rules

- The signatures below use Swift initializer labels and types. A `Binding<T>` is declared `@Binding var …: T`. Use stable identifiers. Clearing a selection writes `nil`. Never preserve a row by its position or label.
- The shell presents connection loading, starting, retry wait, unknown, stale, failed and paused states. Snapshot screens get `Evidence` only while observing or viewing a frozen capture. `evidence.snapshot` is raw evidence. Use the projections in `Core/Evidence.swift`, including `isCurrent(_:)`, before claiming current readings. A paused capture is historical. The badge continues to age.
- `Page<T>` is `.loading`, `.value(T)` or `.failed(String)`. Handle independent pages separately. Render `Treatment.loading(phase)`, `.failed(reason, retry: refresh)`, `.stale(originalDate)`, `.unknown(reason)` or `.empty(verifiedScope, nextStep)`. Missing, contradictory or expired evidence cannot establish inactivity or zero. An empty search result is scoped to the filter.
- Use `StatusLabel(title:detail:)` and `LedgerRow(label:value:)` with units. Pass `nil` for an unmeasured quantity and “Unknown” for a missing state. A `Button` can use `.buttonStyle(PrimaryAction())`. The shell supplies the section heading and status footer.
- Read `@Environment(\.textScale)` and use `Jaryo.font(.name, scale: scale)` for IBM Plex Sans. Pass `figures: true` for IBM Plex Mono on figures and IDs. Use `.emphasis` for bold body text. Each [role](DESIGN.md) selects a bundled regular or bold face. Avoid weight modifiers. Before starting the observer, the shell loads all four faces from the bundled files’ CoreText descriptors without registration or name lookup. The menu bar label retains the system font.
- Times are Unix seconds unless explicitly strings. Decode `Tests/Fixtures/snapshot.json` with `Snapshot.decode(_:)` and use `Evidence(snapshot: sample, now: 1794484800)`. At +2.5 s the local lane is stale. At +3.01 s the full sample is stale. Decode `page-*.json` with plain `JSONDecoder`. Never embed fixtures in production.

## Overview

**Which endpoints answered and what needs attention?**

`OverviewScreen(evidence: Evidence, query: String, inspect: (String) -> Void, navigate: (SectionID) -> Void)`

Lead with `headline`, `coverageReason()`, `memoryLevel` and current memory reasons. Use status and ledger rows for exceptions, including partial coverage, unavailable, stale and unknown lanes. In the sample 3/4 answered and the fourth is unknown. `inspect` takes a fleet fact ID and opens Machines. Link to Models, Activity or Diagnostics with `navigate`. Defer decorative maps and demo data.

## Machines

**Which host and probe support this reading?**

`MachinesScreen(evidence: Evidence, query: String, selection: Binding<String?>, muted: Binding<Set<String>>)`

Group `lanes` by `parentId` under `machines`. Use `snapshot.inference` for connections. Select a fact ID to show the shell’s `EvidenceInspector`. Muting changes presentation only. Label endpoint identity, host report, listener, worker, capacity and GPU measurements separately. Gate them with producer clocks, `workerFresh`, `macGPUFresh` and `memoryFresh`. Use ledger rows and Unknown for missing runtime data. In the sample `registry:pc:fast` answers while host health is unmeasured. Defer free-form graph gestures.

## Models

**Which exact local model or instance can I change?**

`ModelsScreen(evidence: Evidence, query: String, selection: Binding<String?>, allModels: Binding<Bool>, enabled: Bool, load: (String) -> Void, unload: (String) -> Void, autoUnload: (Bool) -> Void)`

Use `runtimeModels(all: allModels)` for Core 6 or All. Select by host and exact ID. Show loaded, unloaded, busy, queued, unknown, stale and verified empty inventories in ledger rows. Gate controls on `enabled` and `ControlAction.modelAction(for: row.id, snapshot: evidence.snapshot, now: evidence.now)` for Mac rows only. Pass only the ID from the matching action. Read `autoUnload?.confirmedEnabled()` before requesting its opposite. The shell shows `ReviewSheet` and progress. In `control-inventory.json` at 100 s load `publisher/model` or unload idle `alias-1`. Defer policy editing.

## Activity

**What is running now and what was merely recorded?**

`ActivityScreen(evidence: Evidence, query: String, selection: Binding<String?>, disconnected: [String], dismiss: (String) -> Void)`

Use `workloads`, `currentRunCount`, `inFlightJobCount`, `snapshot.activity?.runs`, `events` and `clients`. Display labelled current, queued, blocked, historical, disconnected and unknown rows. Empty work needs complete counts. Select by workload ID, discard attempt detail on attempt change, use only `boundCalls` for traces. `dismiss` removes a retained ID. Sample `route:mac:run-0` has attempt `attempt-0` and a five-token call. Client identity alone says nothing about activity. Defer receipt exploration.

## Suite

**Where did work route and which lanes have limits?**

`SuiteScreen(page: Page<SuitePage>, now: TimeInterval, selection: Binding<String?>, refresh: () -> Void)`

Show tier order, route history, lane status, rates, limits, recent calls and collector errors in ruled rows. Select by lane ID. Check `isCurrent(at: now)` and show stale after 15 s. The shell refreshes every three seconds while visible. In `page-suite.json`, `fixture-lane` has two of four slots busy, an unknown queue and a 60 s retry interval. Defer dense comparisons and routing changes.

## Evaluation

**What was measured, saved and actually activated?**

`EvaluationScreen(evaluation: Page<EvaluationPage>, jobs: Page<JobsPage>, selection: Binding<String?>, refresh: () -> Void)`

Use separate status labels for dataset, screening, comparable rankings, saved policy, activation and read-only jobs. Select by prefixed run, record or job ID. Pending validation gets up to ten reads. Distinguish unknown or unconfigured from verified empty. `page-evaluation.json` has a 0.8 finalist and `NOT_APPLIED`. `page-jobs.json` has interrupted and finished jobs with a closed gate. Defer job submission, policy changes and pairwise tables.

## Diagnostics

**Why is an observation missing and what remedy is permitted?**

`DiagnosticsScreen(evidence: Evidence?, phase: Phase, now: TimeInterval, readiness: Page<ReadinessPage>, ownerActionsEnabled: Bool, refresh: () -> Void, repair: (RepairScope) -> Void, headless: (Bool) -> Void)`

Use `phase.detail`, collector stages, sources, route components and pipeline markers. Show observed, stale, absent, invalid or unavailable cached setup in ledger rows. Call `isCurrent(at: now)`. `page-readiness.json` is observed at 103 s with invalid setup and unknown inference readiness. Explain the closed L2 gate. Only when enabled offer reviewed `.local`, `.route`, `.nisi` repairs and the verified `ControlAction.headlessAction(snapshot:now:)` direction. Defer active readiness probes and arbitrary commands.

## Components

**Are the bundled components intact and which explicit check can I run?**

`ComponentsScreen(components: Page<ComponentsPage>, jev: Page<JevPage>, enabled: Bool, checkNisi: () -> Void, checkJev: () -> Void, configure: () -> Void, refresh: () -> Void)`

Use independent status labels for integrity, Node requirement, check state and Jev configuration. Show unavailable, unconfigured, running, passed, failed and needs-node separately. In `page-components.json` version 0.3.3 passed with zero model calls. In `page-jev.json` secure storage is unavailable. Gate actions on `enabled`. The shell presents reviewed checks, including hosted disclosure. `configure` opens the separate helper for save or removal. Defer CLI help beyond prerequisites.

## Setup

**Which prerequisites remain and where can I resolve them?**

`SetupScreen(evidence: Evidence?, components: Page<ComponentsPage>, jev: Page<JevPage>, navigate: (SectionID) -> Void, refresh: () -> Void)`

Use ledger rows for monitor, LM Studio API, CLI activity, loaded Mac models, package integrity, Node and self-check. Keep Jev and other machines optional. Mark done, not yet, failed, unknown or optional. Only count verified required steps. The sample has an idle local model and the component fixture has a passed self-check. Offer copyable `python3 -m pip install .` for a source checkout and links to native sections. Defer installation and automatic checks.

## Compact

**What needs attention before I open the dashboard?**

`CompactScreen(lanes: [Evidence.Reading], machines: [Evidence.Reading], complete: Bool, memory: Snapshot.Memory?, openLane: (String) -> Void)`

The host supplies coverage, memory level and fixed Open dashboard, Pause and Quit controls. Use concise ledger rows grouped by machine, include current memory reasons and name unknown, stale and unavailable lanes. Pass a lane fact ID to `openLane`. The sample has partial coverage and pending `registry:pro:deep`. Defer changes and detailed inspection to the dashboard.

## Cutover

Line numbers refer to the unchanged worktree base. Reconcile these ranges with the packaging branch before switching.

| File and lines | Later change |
| --- | --- |
| `Monitor.swift:1–1165` | Retire the old shell, including the manual entry at 1162–1165. Compile only the new `@main` in `App/InferenceMonitor.swift`. Keep the separate helper. |
| `build.sh:85,96,146–150` | Validate and freeze all production Swift files under Core, App and Screens. Compile that frozen set with SwiftUI, AppKit, Metal, Security and Combine. Remove WebKit linkage. Exclude Tests. Keep Python default at 69, Rust markers at 65,73 and build stamp at 160. |
| `package-release.sh:80,100,206–212,374` | Mirror the frozen inventory, compiler inputs and manifest. Keep helper signing, default at 57, marker at 61, stamp at 212 and verification at 311. Retain web assets in both builds. |
| `.github/workflows/source-checks.yml:74–75` | Replace the old shell typecheck with `monitor-app/check.sh` and `monitor-app/check.sh -swift-version 5 -strict-concurrency=complete`. Keep the helper check and runner mapping. Update source-slicing tests for the retired bridge with that change. |
| `Info.plist:7–10,19–29` | Preserve executable, bundle ID, macOS 13, agent mode and local networking. Keep `AGIWMonitorServer` in the staged plist only. No source key or version change is needed. |

Before cutover verify the selected Python interpreter, menu text refresh, keyboard and VoiceOver operation, display restoration, both packaged observers and helper on macOS 13. Source checks do not establish those results.
