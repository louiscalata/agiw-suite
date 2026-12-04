# Roadmap

This is the maintenance plan for AGIW Suite. It does not promise new product features.

## Current priorities

1. Keep product documentation aligned with the source and distinguish source previews from installable software.
2. Preserve the evidence rules: missing or stale readings remain unknown; opening the app starts no model or task; the observer stays on loopback; the peer link stays off until enabled.
3. Keep source checks deterministic and fixture-based. Report skipped and unavailable checks explicitly.
4. Treat platform acceptance separately: source tests do not establish Mac hardware, Windows hardware, physical Android device, signed package, or notarized app acceptance.
5. Review privacy, license, and generated-asset provenance when changing the corresponding source tree.

## Acceptance limits

- The [release status](docs/status.md#release-status) records the published Mac downloads. This checkout is the source for development.
- The [release checklist](docs/release-checklist.md) covers clean-Mac verification.
- The [fast-check contract](docs/eci-fast-check.md) and [check jobs](docs/eci-check-jobs.md) cover screening and its source-only admission boundary.
- Windows and Android are source previews, not released installers.
- No device installation, release publication, or registry publication is part of source verification.
- Linux is not a supported product machine. Linux fixture checks do not change that support boundary.
