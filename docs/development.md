# Development

The supported minimum is Python 3.9. Run commands from the repository root.

## Run the local observer

```sh
python3 -B server.py --port 8765
```

The server prints its port and process ID as JSON and listens on `127.0.0.1`. Standalone launches are observation-only: control requests require the per-launch capability supplied by the native app.

## Source checks

The repository's local source-check commands are:

```sh
MONITOR_ALLOW_ROUTER_FIXTURE_SKIP=1 PYTHONDONTWRITEBYTECODE=1 python3 -B -m unittest discover -p 'test_*.py' -q
node --require ./test_support/warnings-as-errors.cjs --test test_*.mjs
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

The observer's journal contract is documented in [Router state contract](router-state-contract.md).

Report each command's actual result and skip count. Router-fixture skips do not establish acceptance. On Linux, native Windows tests and Android Java checks may be skipped or unavailable. Mac builds, Windows hardware checks, Android lint, APK builds, and emulator checks require their documented platform workflows. Source tests do not establish device acceptance, a signed app, or notarization.

## Distribution boundary

The installable Mac app is 1.0.0 (build 7). Later versions in this repository are source only. `build.sh` installs a local app, and `package-release.sh` creates a local candidate; neither is a routine source check. Do not treat either command as a published or notarized release.
