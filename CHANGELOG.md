# Changelog

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

- AGIW Suite Monitor: validate and redact route writes, report malformed ledger rows and collector exceptions safely, humanize retry windows, and count Codex task runs started in the last 24 hours.

- The Map shows Suite only after its inference feed advertises `suitePageAvailable`. The Mac observer advertises it in successful responses. Windows omits it and does not serve Suite. [Map navigation](docs/suite-monitor.md#map-navigation)

## [1.1.1] - 2026-11-20

GitHub published Mac app **1.1.1 (build 15)** as `AGIW-Inference-Monitor-1.1.1-arm64.dmg` for Apple silicon. The app was built from `54479a100a05c29cd7eec182dd7411eaf2ccc219`, bundles Nisi **0.3.2**, and is Developer ID signed without Apple notarization. The CLI, Windows preview and Android monitor remain at **1.1.0**. [Release status](docs/status.md#release-status)

The download includes the per-launch capability check for local control requests. That check was already in the v1.1.0 source. The older 1.0.0 (build 7) download remains affected by the authentication issue. [Security notes](SECURITY.md)

### Changes since the v1.1.0 source tag

- Pairing revocation cancels pending invitations and unsaved exchanges. The inviter releases the link lock before saving trust. (#205 follow-ups)
- The Android monitor reads fold posture and improves font scaling and TalkBack labels. A CI emulator smoke check covers the monitor. (#79, #81, #86)
- Nisi moves from 0.2.0 to the published 0.3.2 package. (#224, #231)
- `agiw-orchestrator` adds a small MCP server (Streamable HTTP on loopback with a bearer
  token, or stdio for Secure MCP Tunnel) with `status`, `plan`, `queue_task` and `task_result` tools.
  `plan` calls only `free_pool_call.py` with gpt-5.6-terra, gpt-5.6-luna or gpt-5.4-mini; it never
  runs code, pushes or merges. (#256) [MCP server guide](docs/orchestrator-mcp.md)

- Repo-patch: the prompt's format example is now placeholders only (`<path/from/allowlist>`, `<exact existing lines ...>`) with "Never output the example itself." and the allowed paths listed; a reply whose edits all target the old example or other non-allowlisted paths gets the one retry with a corrective note (receipt `firstAttempt.error` `EXAMPLE_COPY` or `OFF_ALLOWLIST`) before `ALLOWLIST_VIOLATION`; the no-op retry note quotes the unchanged SEARCH text and says REPLACE must differ.
- Repo-patch prompts tell the model the file contents are in the message, require at least one block and show how to insert new text (dropping a sentence that let a small model refuse insertion tasks). Large-file excerpts rank rare task keywords on whole-word matches, add matching headings and their sections, and use a 16,000-character budget. A reply with no blocks is retried once whether it stopped or ran out of tokens, with a reminder naming the allowed paths. `patch.promptChars` and `patch.fileChars` record how much text and of which files reached the prompt.

- Repo-patch now records what a reply wrote when the staged diff is empty: a `NO_CHANGE` result carries `patch.outputExcerpt`, a retry records `patch.firstAttempt.outputExcerpt`, and `patch.noopEdits` counts edits whose SEARCH and REPLACE were the same after newline and trailing-whitespace normalization. An all-no-op first reply is retried once, like a reply with no blocks, and the retry reminder says the REPLACE text must differ from the SEARCH text.

- The fleet job worker can use a local `jev-task` CLI as the repo-patch analyzer: pass `--jev-task PATH|auto` or set `AGIW_JEV_TASK`. It stays off by default, runs with `--driver never` and a stripped environment, and passes the projected text through a 0600 temp file.
- Repo-patch asks the loopback model for SEARCH/REPLACE blocks instead of whole files, so a small model can edit one passage of a large document without exceeding `max_diff_bytes`; a JSON `files` reply is still accepted. Requests now always carry a sized `max_tokens`, honour `disable_thinking` per request, and record `patch` diagnostics (format, edits, effective token cap, finish reason, short error) on the report and the worker receipt.

- Repo-patch now puts the output format and "Respond only with SEARCH/REPLACE blocks, no explanation." before the files and again after the task, says it has no tools, and sends only deterministic excerpts (`[lines start-end]`) for files over 12,000 characters. A `DIFF_TOO_LARGE`/`DIFF_TOO_MANY_LINES` block now records `diffBytes`, `maxDiffBytes`, `changedLines` and a bounded `diffExcerpt` on `patch`; one retry follows a `length` reply that contained no blocks; and a legacy JSON full-file reply keeps a CRLF file's line endings.

- Repo-patch records bounded, advisory Jev pre/post analysis by default. Set `jev_analysis: false` to skip it; without an injected analyzer, both phases report unavailable when reached.

Merged on 14 November 2026:

- #160 (`0315afb`) re-running `agiw service install` on Windows ends a Running or Queued peer-link task with `schtasks /End` before `/Run`, so the new code starts. A task that does not stop, or a State that is Unknown or cannot be read, starts nothing and exits 1 with the `/End` command to run.
- #161 (`553db72`) stops two telemetry tests racing first-run script latency, and the `lms` reader no longer blocks on a pipe that a child process keeps open after the command exits.
- #162 (`24ad90b`) keeps Overview map captions at full contrast when a node is selected or faded; only the halo, ring and core dim.
- #163 (`04f9cb8`) adds the screening check-job engine (`eci_jobs.py`, `docs/eci-check-jobs.md`). Its gate ships closed and it starts no model, server or lane.
- #164 (`34f1b89`) opens the Overview at `/` in the Mac dashboard window; the compact popover keeps `/monitor`. The shell keeps theme, text size and the window frame in its own preferences and returns a failed page to its landing page. The app was not built or opened: native rendering is NOT_RUN.
- #165 (`23edba4`) publishes the router state contract (`docs/router-state-contract.md`) and runs the router dual-read cases against test writers in `test_support/router_contract/`. A fixture pass is not router acceptance.
- #166 (`caa4d9e`) makes Text size reachable beside Theme on every page that has the Theme control, keeps both choices in the documented `agiw-theme` and `agiw-text-size` keys, and documents the preference contract (`docs/monitor-preferences.md`).
- #167 (`95995df`) adds the lane-context pre-check (`context_exceeded`) and three read-only check-job GET routes. `MonitorServer` serves them only when handed a route object; the default is none, and no caller passes one.
- #168 (`cc4c5c7`) lists what is not live, and why, in the Diagnostics panel.

- Add model fast-check planning, statistics and admission gates, an opt-in HTTP harness adapter, and read-only dataset integration for both observers. `AGIW_ECI_TUNING_DATASET_DIR` selects a normalized local `dataset.json`; unset configuration uses the bundled catalog, and invalid configured data reports unknown. Screening results remain separate from full ECI scores and cannot update routing policy. Real model checks, native rendering and independent full ECI runs remain NOT_RUN.

- #138 (`607b302`) makes Diagnostics read-only: opening it reads cached observations and starts no repair. Repair requests choose one target (`local`, `route` or `nisi`) with `reviewed: true`; bundled `all` and `both` scopes are rejected.

- #119 (`8230e60`) replaces Fix inference with the AGIW x ECI Model Tuning Tool after #117. The old name, control IDs and `/api/inference/fix` route are deprecated compatibility aliases; `/api/eci-tuning/repair` uses the same guarded repair. Opening the tool never starts repair; Run check confirms it. This is not a tagged release.

- #117 (`eedb253`) adds the AGIW x ECI Model Tuning Tool: offline ingest, protocol-separated rankings, explicit policy apply, and a read-only model tuning page with provisional and pending scores.

- #114 (`66a660a`) reconciles the agent guide with current source and CI ownership.
- #122 (`b80607b`) routes Linux CI jobs to hosted Ubuntu and uses Ubuntu 22.04 for the sandboxed kit smoke.
- #123 (`3a5b4da`) integrates the Plex observer web variant and its font distribution checks.

These entries record local merge history; CI outcomes and current-source native acceptance remain unverified here. See the [source verification addendum](docs/source-verification.md#local-merge-reconciliation-12-november-2026).

Previously merged after the v1.1.0 tag:

- #69 Android monitor encoding, insets, and Gradle tests.
- #71 Flip6 inner and cover readings stay when the window turns.
- #72 Map key and activity dots use Jaryo ink.
- #73 Jaryo tokens on the Android monitor screens.
- #74 Docs name this checkout 1.1.0.
- #75 Overview panels stay readable in the light theme.
- #76 The control-route check is described as part of the v1.1.0 source.
- #77 A Jev archive file added in the same timestamp tick is reported.
- #78 Mac route tests run on Linux.
- #79 Flip hinge posture, font scale, and TalkBack labels.
- #80 A missing or unreachable observer stays on the monitor screen.
- #81 Android monitor tests, including an emulator smoke, run in CI.
- #82 Forced-colors emulation on the monitor pages in Ubuntu CI.
- #83 Acceptance block uses plain words.
- #84 The footer About control has a 44px target.
- #85 Development notes say the Windows review is not a pass.
- #86 The README says fold posture is read, and that a physical Flip 6 is not.
- #88 `GET /api/snapshot` is documented as the read-only export.
- #89 The changelog uses Keep a Changelog form.

## [1.1.0] - 2026-11-09

Tagged `v1.1.0` and published on 9 November 2026 as a source release. No build assets are attached. At the time, the signed Mac download was **1.0.0 (7)**.

Version identifiers for the Mac app, the `agiw` command, the Windows observer, and the Android monitor are **1.1.0**. The Mac build number is **14**. The unreleased source label 1.2.0 (13) was never shipped. Bundled public Nisi stays pinned at **0.2.0**.

Details are in [docs/release-notes/v1.1.0.md](docs/release-notes/v1.1.0.md).

Merged through the 1.1.0 preparation commit: #2, #3, #4, #6, #7, #8, #9, #10, #11, #13, #14, #15, #16, #17, #18, #19, #20, #21, #22, #23, #24, #25, #26, #27, #28, #29, #30, #31, #32, #33, #34, #35, #36, #37, #38, #39, #40, #41, #42, #43, #44, #45, #46, #47, #48, #49, #50, #51, #52, #53, #54, #55, #56, #57, #58, #59, #60, #61, #62, #63, #64, #65.

On the v1.1.0 tag after that list: #66 (version identifiers), #67 (Jaryo shell), #68 (installable Jaryo kit).

Not merged: #1 and #5 were closed without merge. #12 was closed without merge on 9 November 2026. The same Linux-node outcome had already landed in #10 and #11. #12 is not part of 1.1.0.
