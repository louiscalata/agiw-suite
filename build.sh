#!/bin/bash
set -euo pipefail

# Installation requires a native Apple silicon shell; refuse before creating paths.
if [[ "$(uname -s)" != Darwin || "$(uname -m)" != arm64 ]]; then
    echo "Apple silicon is required. Run this installer in a native arm64 macOS terminal (not Rosetta)." >&2
    exit 2
fi

sign_identity="${MONITOR_SIGN_IDENTITY:-}"
if [[ -z "$sign_identity" ]]; then
    identities="$(security find-identity -v -p codesigning)"
    for kind in "Developer ID Application" "Apple Development"; do
        candidates=()
        while IFS= read -r candidate; do
            candidates+=("$candidate")
        done < <(sed -nE "s/^ *[0-9]+\\) ([0-9A-F]{40}) \"$kind: .*/\\1/p" <<<"$identities")
        if (( ${#candidates[@]} > 0 )); then
            break
        fi
    done
    if (( ${#candidates[@]} != 1 )); then
        echo "Exactly one Developer ID Application or Apple Development signing identity is required; found ${#candidates[@]}. Set MONITOR_SIGN_IDENTITY to the certificate SHA-1 from: security find-identity -v -p codesigning" >&2
        exit 1
    fi
    sign_identity="${candidates[0]}"
fi
if [[ ! "$sign_identity" =~ ^[0-9a-fA-F]{40}$ ]]; then
    echo "MONITOR_SIGN_IDENTITY must be an exact 40-character certificate SHA-1." >&2
    exit 1
fi

project_dir="$(cd -- "$(dirname -- "$0")" && pwd -P)"
applications_dir="$HOME/Applications"
app_path="$applications_dir/Inference Monitor.app"
python_path="/opt/homebrew/bin/python3"
if [[ ! -x "$python_path" ]]; then python_path="/usr/local/bin/python3"; fi
if [[ ! -x "$python_path" ]]; then python_path="/usr/bin/python3"; fi
if [[ ! -x "$python_path" ]]; then
    echo "Python 3 is required to safely install Inference Monitor." >&2
    exit 1
fi
resources=(
    eci_tuning.py eci_fast_check.py eci_fast_check.schema.json eci_tuning_catalog.json eci_tuning_routes.json eci_tuning.schema.json
    eci_jobs.py eci_job_routes.py eci_job_host.py eci_fast_check_adapter.py
    web/eci-tuning.html web/eci-tuning.mjs web/eci-tuning.css
    web/fonts/ibm-plex-sans-400.woff2 web/fonts/ibm-plex-sans-700.woff2
    web/fonts/ibm-plex-mono-400.woff2 web/fonts/ibm-plex-mono-700.woff2 web/fonts/OFL-IBM-Plex.txt
    server.py telemetry.py machine_state.py agiw_status.py agiw-status activity.py client_models.py model_control.py
    telemetry_inventory.py telemetry_records.py telemetry_router_projection.py telemetry_windows_evidence.py
    durable_model_journal.py auto_unload.py online_code_repair.py nisi_v02.py bounded_child.py
    windows_probe.py live_feed.py gpu_probe.py local_callers.py mem_guard.py peer_feed.py peer_link.py
    mem_guard_common.py mem_guard_consumers.py mem_guard_events.py mem_guard_policy.py mem_guard_probes.py
    pair_status.py usage-format.mjs web/index.html web/app.js web/online-code-mode.mjs
    web/map-layout.mjs web/model-control-view.mjs web/simple-view.mjs web/simple-view.css web/style.css
    inference_collect.py inference_stats.py fleet_state.py pc_tunnel.py remote_machines.py speculative_config.py speculative_launch.py speculative_telemetry.py web/monitor.html web/monitor.mjs web/monitor.css
    web/monitor-tabs.mjs web/monitor-board.mjs web/monitor-map.mjs web/jaryo.css web/jaryo.mjs
    web/identity.html web/identity.mjs web/machines.html web/machines.mjs web/fleet-state.mjs web/monitor-store.mjs web/setup.html web/setup.mjs
    jaryo/tokens.json jaryo/theme.mjs jaryo/primitives.css jaryo/README.md
    jaryo/marks/d1-stamp.svg jaryo/marks/d2-ledger.svg jaryo/marks/d3-schematic.svg
    jaryo/marks/d4-split.svg jaryo/marks/d4-split-before.svg jaryo/marks/d4-split-wordmark.svg
    jaryo/marks/d4-split-on-dark.svg jaryo/marks/d4-split-on-light.svg
    jaryo/marks/d5-signal.svg jaryo/marks/favicon.svg
    brand/macos/AppIcon.icns brand/macos/MenuBarMark.png brand/macos/MenuBarMark@2x.png
    bundle_nisi.py bundled_components.py jev_connection.py web/components.html web/components.js web/components.css
    suite_monitor.py suite_lanes_local.py suite_lanes_frontier.py web/suite.html web/suite.mjs web/suite.css
    agiw/__init__.py agiw/state_lock.py
)
monitor_server="${MONITOR_SERVER:-python}"
bin_args=(--bin agiw-orchestrator)
case "$monitor_server" in
    python) ;;
    rust)
        resources+=(pyproject.toml)
        rust_programs=(agiw-monitor agiw-status)
        for program in "${rust_programs[@]}"; do
            bin_args+=(--bin "$program")
        done
        ;;
    *) echo "MONITOR_SERVER must be python or rust." >&2; exit 2 ;;
esac
descriptor_limit="$(ulimit -Sn)"
if [[ "$descriptor_limit" != unlimited && "$descriptor_limit" -lt 1024 ]]; then
    ulimit -Sn 1024
fi
rust_crate=rust/agiw-orchestrator-mcp
rust_inputs=(
    rust/agiw-orchestrator-mcp/Cargo.toml
    rust/agiw-orchestrator-mcp/Cargo.lock
    rust/agiw-orchestrator-mcp/.cargo/config.toml
    rust/agiw-posix-sys/Cargo.toml
    rust/agiw-posix-sys/Cargo.lock
    preview-pilot/fleet-workers.json
)
rust_sources=(rust/agiw-orchestrator-mcp/src rust/agiw-posix-sys/src)
swift_sources=(monitor-app/Core monitor-app/App monitor-app/Screens)
for directory in "${swift_sources[@]}"; do
    if [[ ! -d "$project_dir/$directory" || -L "$project_dir/$directory" ]]; then
        echo "Missing or symlinked Swift source directory: $directory" >&2
        exit 2
    fi
done
for directory in "${rust_sources[@]}"; do
    if [[ ! -d "$project_dir/$directory" || -L "$project_dir/$directory" ]]; then
        echo "Missing or symlinked Rust source directory: $directory" >&2
        exit 2
    fi
done
for resource in "${resources[@]}" Info.plist JevKeychain.swift freeze_build_inputs.py "${rust_inputs[@]}"; do
    if [[ ! -f "$project_dir/$resource" || -L "$project_dir/$resource" ]]; then
        echo "Missing or symlinked build input: $resource" >&2
        exit 1
    fi
done
if ! command -v cargo >/dev/null 2>&1; then
    echo "cargo is required to build the orchestrator MCP server. Installation refused." >&2
    exit 1
fi
mkdir -p "$applications_dir"
stage_dir="$(mktemp -d "$applications_dir/.inference-monitor-build.XXXXXX")"
stage_dir="$(cd -- "$stage_dir" && pwd -P)"
trap 'rm -rf -- "$stage_dir"' EXIT
input_dir="$stage_dir/inputs"
# Retain the root and the helper itself before reading executable source.
"$python_path" - "$project_dir" "$input_dir" "${resources[@]}" Info.plist "${swift_sources[@]}" JevKeychain.swift "${rust_sources[@]}" "${rust_inputs[@]}" vendor/nisi <<'PYFREEZE'
import os
import stat
import sys

root = os.open(sys.argv[1], os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
helper = os.open('freeze_build_inputs.py', os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=root)
with os.fdopen(helper, 'rb') as source:
    if not stat.S_ISREG(os.fstat(source.fileno()).st_mode):
        raise SystemExit('Nonregular build input helper')
    namespace = {'__name__': 'freeze_build_inputs'}
    exec(compile(source.read(), 'freeze_build_inputs.py', 'exec'), namespace)
namespace['freeze_inputs'](root, sys.argv[2], sys.argv[3:])
PYFREEZE
swift_files=()
for directory in "${swift_sources[@]}"; do
    LC_ALL=C find -s "$input_dir/$directory" -type f -name '*.swift' -print0 > "$stage_dir/swift-files"
    if [[ ! -s "$stage_dir/swift-files" ]]; then
        echo "No frozen Swift sources in $directory" >&2
        exit 2
    fi
    while IFS= read -r -d '' file; do
        swift_files+=("$file")
    done < "$stage_dir/swift-files"
done
stage_app="$stage_dir/Inference Monitor.app"
mkdir -p "$stage_app/Contents/MacOS" "$stage_app/Contents/Resources/web"
"$python_path" "$input_dir/bundle_nisi.py" --destination "$stage_app/Contents/Resources/nisi"
cargo_target_dir="$stage_dir/cargo-target"
(
    cd -- "$input_dir/$rust_crate"
    sep=$'\x1f'
    if [[ "$input_dir$stage_dir$HOME" == *"$sep"* ]]; then
        echo "Refusing to build: the inputs, staging or HOME path contains U+001F, which would split a Cargo flag." >&2
        exit 1
    fi
    CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR="$cargo_target_dir" \
    MACOSX_DEPLOYMENT_TARGET=13.0 \
    CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=${input_dir}=/frozen${sep}--remap-path-prefix=${stage_dir}=/stage${sep}--remap-path-prefix=${HOME}=/home" \
    cargo build --release --locked --offline --target aarch64-apple-darwin \
        --manifest-path "$input_dir/$rust_crate/Cargo.toml" "${bin_args[@]}"
)
release_bin="$cargo_target_dir/aarch64-apple-darwin/release"
stage_program() {
    local binary="$release_bin/$1" destination="$2/$1"
    if [[ ! -f "$binary" || -L "$binary" || ! -x "$binary" ]]; then
        echo "Missing, symlinked or non-executable Rust output: $1" >&2
        exit 1
    fi
    cp "$binary" "$destination"
    if [[ ! -f "$destination" || -L "$destination" || ! -x "$destination" ||
          "$(lipo -archs "$destination")" != arm64 ]] || ! cmp -s "$binary" "$destination"; then
        echo "Staged $1 must contain only arm64 and match the compiled executable." >&2
        exit 1
    fi
}
stage_program agiw-orchestrator "$stage_app/Contents/MacOS"
if [[ "$monitor_server" == rust ]]; then
    rust_bin="$stage_app/Contents/Resources/bin"
    mkdir -p "$rust_bin"
    for program in "${rust_programs[@]}"; do
        stage_program "$program" "$rust_bin"
    done
fi
xcrun swiftc -O -warnings-as-errors -target arm64-apple-macosx13.0 \
    -framework SwiftUI -framework AppKit -framework Metal -framework Security -framework Combine \
    "${swift_files[@]}" -o "$stage_app/Contents/MacOS/InferenceMonitor"
xcrun swiftc -O -warnings-as-errors -target arm64-apple-macosx13.0 -framework Cocoa -framework Security \
    "$input_dir/JevKeychain.swift" -o "$stage_app/Contents/MacOS/JevKeychain"
if [[ "$(lipo -archs "$stage_app/Contents/MacOS/InferenceMonitor")" != arm64 ]]; then
    echo "Compiled app must contain only arm64; installation refused." >&2
    exit 1
fi
if [[ "$(lipo -archs "$stage_app/Contents/MacOS/JevKeychain")" != arm64 ]]; then
    echo "Jev helper must contain only arm64; installation refused." >&2
    exit 1
fi
if [[ "$(lipo -archs "$stage_app/Contents/MacOS/agiw-orchestrator")" != arm64 ]]; then
    echo "Orchestrator must contain only arm64; installation refused." >&2
    exit 1
fi
cp "$input_dir/Info.plist" "$stage_app/Contents/Info.plist"
plutil -insert AGIWMonitorServer -string "$monitor_server" "$stage_app/Contents/Info.plist"
for resource in "${resources[@]}"; do
    mkdir -p "$stage_app/Contents/Resources/$(dirname "$resource")"
    cp "$input_dir/$resource" "$stage_app/Contents/Resources/$resource"
done
# The app icon and the menu-bar mark are looked up at the top of Resources.
for mark in AppIcon.icns MenuBarMark.png MenuBarMark@2x.png; do
    cp "$input_dir/brand/macos/$mark" "$stage_app/Contents/Resources/$mark"
done
plutil -lint "$stage_app/Contents/Info.plist"
signed_paths=("$stage_app/Contents/MacOS/JevKeychain" "$stage_app/Contents/MacOS/agiw-orchestrator")
if [[ "$monitor_server" == rust ]]; then
    for program in "${rust_programs[@]}"; do
        codesign --force --sign "$sign_identity" --options runtime --timestamp=none "$rust_bin/$program"
        codesign --verify --strict "$rust_bin/$program"
        signed_paths+=("$rust_bin/$program")
    done
fi
codesign --force --sign "$sign_identity" --identifier JevKeychain --options runtime --timestamp=none "$stage_app/Contents/MacOS/JevKeychain"
codesign --force --sign "$sign_identity" --identifier agiw-orchestrator --options runtime --timestamp=none "$stage_app/Contents/MacOS/agiw-orchestrator"
codesign --force --sign "$sign_identity" --options runtime --timestamp=none "$stage_app"
for signed in "${signed_paths[@]}" "$stage_app"; do
    team="$(codesign -d --verbose=2 "$signed" 2>&1 | sed -n 's/^TeamIdentifier=//p')"
    if [[ ! "$team" =~ ^[A-Z0-9]{10}$ ]]; then
        echo "The signing identity has no Apple Team ID; the Keychain would tie the Jev key to this one build. Installation refused." >&2
        exit 1
    fi
done
echo "Signing mode: certificate identity ($sign_identity), Team ID $team."
codesign --verify --deep --strict "$stage_app"

# Hold the same observer-only lock across replacement. A running application is
# never overwritten, and a simultaneous launch cannot overlap installation.
"$python_path" - "$stage_app" "$app_path" <<'PY'
import fcntl
import os
from pathlib import Path
import shutil
import sys
import tempfile

source, destination = map(Path, sys.argv[1:])
state = Path.home() / '.local/state/inference-monitor'
state.mkdir(mode=0o700, parents=True, exist_ok=True)
with (state / 'app.lock').open('a+') as lock:
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        raise SystemExit('Inference Monitor is running. Quit it before rebuilding; the installed app was not changed.')
    if destination.is_symlink():
        raise SystemExit('Refusing to replace a symlink at the application destination.')
    backup = None
    if destination.exists():
        backup_root = Path(tempfile.mkdtemp(prefix='.inference-monitor-backup.', dir=destination.parent))
        backup = backup_root / destination.name
        os.rename(destination, backup)
    try:
        os.rename(source, destination)
    except BaseException:
        if backup is not None:
            os.rename(backup, destination)
            backup.parent.rmdir()
        raise
    if backup is not None:
        shutil.rmtree(backup.parent)
print(f'Built, signed, and installed: {destination}')
print('The app has not been launched.')
PY
