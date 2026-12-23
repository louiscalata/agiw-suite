# Changelog

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

- `agiw-helper` asks a saved OpenAI agent one question about a public repository, with a $1 session spend limit. [Saved agent command](docs/saved-agent.md)
- Routine sampling no longer starts LM Studio. The observer runs `lms` only when LM Studio is already open for this user, and only to connect; otherwise it reports loaded models as not sampled. Explicit load, unload and Fix actions can still start it.

## [1.2.0] - 2026-12-19

Mac app **1.2.0 (build 16)** was published only on GitHub. It is Developer ID signed and notarized by Apple. The ticket is stapled to the DMG. The CLI, Windows preview and Android monitor remain at **1.1.0**.

The app was built from `a35e455bb3a955b81e306336f52e9714db0e3f5d`. Tag `v1.2.0` points to merge commit `504a897e035b587fb408b5bda81adf3e66cde71c` (PR #381). Both commits contain identical files.

- The app contains the signed `agiw-orchestrator` MCP server 0.1.0 at `Contents/MacOS/agiw-orchestrator`. [MCP server guide](docs/orchestrator-mcp.md)
- The MCP server passes its free-pool child only the free-pool key, never `OPENAI_API_KEY`.
- Bundled Nisi moves from 0.3.2 to 0.3.3.
- Without developer tools, Apple's placeholder at `/usr/bin/python3` counts as missing and the app shows its Python message instead of retrying.
- A saved Jev key stays readable across builds signed by the same developer team.

- Jev: pin `jev-1.16.0`, TypeSafe's first long-term-support release, in the Mac connection check and the fleet route judge. A response that names any other served model is still refused.

- AGIW Suite Monitor: validate and redact route writes, report malformed ledger rows and collector exceptions safely, humanize retry windows, and count Codex task runs started in the last 24 hours.

- The Map shows Suite only after its inference feed advertises `suitePageAvailable`. The Mac observer advertises it in successful responses. Windows omits it and does not serve Suite. [Map navigation](docs/suite-monitor.md#map-navigation)

## [1.1.1] - 2026-11-20

GitHub published Mac app **1.1.1 (build 15)** as `AGIW-Inference-Monitor-1.1.1-arm64.dmg` for Apple silicon. The app was built from `54479a100a05c29cd7eec182dd7411eaf2ccc219`, bundles Nisi **0.3.2**, and is Developer ID signed without Apple notarization. The CLI, Windows preview and Android monitor remain at **1.1.0**. [Release status](docs/status.md#release-status)

The download includes the per-launch capability check for local control requests. That check was already in the v1.1.0 source. The older 1.0.0 (build 7) download remains affected by the authentication issue. [Security notes](SECURITY.md)

### Changes since the v1.1.0 source tag

- Pairing revocation cancels pending invitations and unsaved exchanges.
- Reinstalling the Windows peer-link service restarts an existing scheduled task after it has stopped. The CLI reports what to do when it cannot confirm that the task stopped.
- The Android monitor preserves readings across fold and rotation changes and improves font scaling, TalkBack labels and offline behavior.
- The Mac dashboard opens Overview at `/`. The popover keeps the compact map at `/monitor`. Theme and text size are available together, and the native dashboard remembers its window frame.
- Map captions retain full contrast when a node is dimmed. The monitor improves light-theme readability, integrates the Plex typefaces and gives the About control a 44px target.
- Nisi moves from 0.2.0 to the published 0.3.2 package.
- The observer recognizes Jev archive files added within the same timestamp tick and avoids hanging on pipes left open by LM Studio CLI children.
- `agiw-orchestrator` exposes status, planning and task queue tools over loopback HTTP or stdio. [MCP server guide](docs/orchestrator-mcp.md)
- Repo-patch supports SEARCH/REPLACE edits, bounded file excerpts, corrective retries and diagnostic receipts for rejected or empty changes. The worker can use an explicitly configured local `jev-task` analyzer.
- Diagnostics opens read-only. Repair requires confirmation and a single target. The Model Tuning Tool retains the deprecated Fix inference route as a compatibility alias.
- The Model Tuning Tool supports offline score ingest, protocol-specific rankings and explicit policy application. Screening adds a lane-context pre-check, local dataset configuration and read-only check-job routes when configured. Screening alone cannot update routing policy. [Check jobs](docs/eci-check-jobs.md)
- The router state contract documents the files and failure states the observer reads. [Router state contract](docs/router-state-contract.md)

## [1.1.0] - 2026-11-09

Tagged `v1.1.0` and published on 9 November 2026 as a source release. No build assets are attached. At the time, the signed Mac download was **1.0.0 (7)**.

Version identifiers for the Mac app, the `agiw` command, the Windows observer, and the Android monitor are **1.1.0**. The Mac build number is **14**. The unreleased source label 1.2.0 (13) was never shipped. Bundled public Nisi stays pinned at **0.2.0**.

Details are in [docs/release-notes/v1.1.0.md](docs/release-notes/v1.1.0.md).
