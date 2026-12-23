# Documentation index

Start with the [project README](../README.md). Each line says what the page covers.

## Use the app

- [Activate AGIW Suite](activation.md): after installing the 1.2.0 (16) download, to connect LM Studio, verify Nisi, set up Jev and start at login.
- [Features and components](features.md): the monitor's controls and what Nisi and Jev do.
- [ECI model tuning](eci-model-tuning.md): ingest and compare score records, run the CLI, and review requirements for applying a local policy.
- [Model fast check](eci-fast-check.md): freeze paired samples, interpret uncertainty, and ingest separate screening records.
- [ECI check jobs](eci-check-jobs.md): the read-only routes, closed host configuration, queue and context checks.
- [Advanced configuration](advanced-configuration.md): to set resident-model policy, LM Studio port, share recovery, memory readings for sandboxed callers and the Windows edition link.
- [AGIW Suite v1 workflow](workflow.md): how a job moves from a session through the router, the machines and Jev post analysis.
- [Remote machine lanes](three-machine-pipeline.md): how to configure lanes in the remote machine registry, including default-off speculative decoding opt-in.
- [Port roles](three-machine-ports.md): what each port is used for in the pipeline.
- [Inference Monitor map](inference-monitor.md): to learn what the `/monitor` map nodes, tabs and health states mean.
- [AGIW Suite Monitor](suite-monitor.md): schema, lane evidence, pipeline tiers, unknown readings and pending acceptance.
- [Monitor display preferences](monitor-preferences.md): Theme and Text size on every page, their storage keys, the native seed and the change message.
- [agiw command-line tool](cli.md): to pair a Mac and a Windows PC with a PIN, add the firewall rules yourself, run the login service or uninstall.
- [Saved agent command](saved-agent.md): to ask a saved OpenAI agent one question with `agiw-helper`, and what it checks before sending.

## Status and evidence

- [Status](status.md): the 1.2.0 (16) Mac release, the two-machine layout and the open checks.
- [v1.1.0 release notes](release-notes/v1.1.0.md): what changed in the source release.
- [Performance and measurement](performance.md): the comparison protocol, measurement boundaries, and unrun conditions.
- [Release checklist](release-checklist.md): artifact verification, clean-Mac install and the receipt template.
- [Source verification](source-verification.md) describes the checks and their acceptance limits.

## Build and extend

- [Architecture](architecture.md): process boundaries, the evidence model, the local HTTP interface and state ownership.
- [Development](development.md): to run the local view, source checks, the Nisi CLI and a distribution candidate build.
- [Python style](python-style.md): Python style conventions and how the project uses Ruff.
- [Router state contract](router-state-contract.md): the versioned list of router files, fields, limits and failure results the Monitor reads, with the fixtures that test it.

## Data and assets

- [data/](data/): machine-readable comparison protocol.
- [remote-machines.example.json](remote-machines.example.json): an example remote machine lane registry.
- [assets/](assets/): the AGIW mark SVG.
- [Visual identity](jaryo-identity.md): the theme, marks and icon build procedure.

## Outside this folder

- [Roadmap](../roadmap.md): maintenance priorities and acceptance limits.
- [Security reporting](../SECURITY.md): to report a vulnerability or check the known 1.0.0 issue.
- [Contributing](../CONTRIBUTING.md): before opening a pull request.

## Repository layout

The repository root is flat. This table groups its files.

| Group | Files |
| --- | --- |
| Mac app (Swift) | `Monitor.swift`, `JevKeychain.swift`, `Info.plist` |
| Observer and model control (Python) | `server.py`, `telemetry.py`, `inference_collect.py`, `inference_stats.py`, `machine_state.py`, `model_control.py`, `durable_model_journal.py`, `auto_unload.py`, `mem_guard.py` and its five `mem_guard_*.py` modules, `activity.py`, `client_models.py`, `live_feed.py`, `local_callers.py`, `gpu_probe.py`, `windows_probe.py`, `pc_tunnel.py`, `online_code_repair.py` |
| Nisi and Jev (Python) | `bundle_nisi.py`, `bundled_components.py`, `nisi_v02.py`, `jev_connection.py`, `vendor/nisi/` (pinned public Nisi) |
| Machine link and CLI | `agiw/` (package), `agiw-status`, `agiw_status.py`, `peer_link.py`, `peer_feed.py`, `pair_status.py`, `pyproject.toml` |
| Web views | `web/` (monitor, dashboard, components, setup pages), `usage-format.mjs` |
| Build and release | `build.sh`, `package-release.sh`, `login-agent.sh`, `freeze_build_inputs.py`, `scripts/`, `wrapper-patch/` |
| Tests | `test_*.py`, `test_*.mjs`, `invariant_*.py`, `tests_cli/`, `test_support/`, `.github/workflows/` |
| Other editions and assets | `windows/` (Windows edition, unreleased preview), `android/` (read-only Android monitor source, not part of the download), `jaryo/` (shared theme), `brand/` (marks and icons) |
| Docs and policy | `docs/`, `roadmap.md`, `SECURITY.md`, `CONTRIBUTING.md`, `LICENSE`, `NOTICE` |
