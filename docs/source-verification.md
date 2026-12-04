# Source verification

Run the checks that exercise the changed layer and record the revision, command, runtime version, result and skip count. See [development](development.md#source-checks) for commands and [CI configuration](../.github/workflows/source-checks.yml) for the runner and job definitions.

| Change | Verification |
| --- | --- |
| Observer telemetry, routes and controls | Root Python fixtures and live-feed tests cover stale or missing evidence, loopback routes and request capabilities. |
| Web views and navigation | Root Node tests cover rendering, keyboard behavior and stale readings. Hosted Linux CI covers forced-colors emulation. |
| Pairing and the CLI | CLI unit tests use loopback peers and fake service runners. The CLI workflow also installs the packaged command and exercises its entry points. |
| Windows preview | The Windows edition suite exercises portable fixtures and runs its native cases on Windows. |
| Android monitor | Source contract checks and Java tests run independently of Gradle lint, debug APK creation and emulator smoke. |

Fixture results cover the source and inputs exercised. Record skipped or unrun checks separately. Native rendering, physical-device acceptance, signing, notarization and clean installation each require their own evidence. See the [release checklist](release-checklist.md) and [project status](status.md).

The historical 1.0.0 (build 7) download remains affected by the [local-control authentication issue](../SECURITY.md#known-issue-in-v100-build-7-local-control-authentication).
