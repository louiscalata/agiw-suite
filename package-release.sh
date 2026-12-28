#!/bin/bash
# Build a Developer ID signed GitHub-download candidate without changing the
# installed app or its login agent. Notarization is a separate release gate.
set -euo pipefail

project_dir="$(cd -- "$(dirname -- "$0")" && pwd)"
sign_identity="${MONITOR_RELEASE_SIGN_IDENTITY:-}"
if [[ ! "$sign_identity" =~ ^[0-9a-fA-F]{40}$ ]]; then
    echo "Set MONITOR_RELEASE_SIGN_IDENTITY to an exact Developer ID Application certificate SHA-1." >&2
    exit 2
fi
if [[ "$(uname -s)" != Darwin ]]; then
    echo "A macOS host is required to build the release candidate." >&2
    exit 2
fi
for required_cmd in xcrun xcodebuild xcode-select codesign hdiutil plutil shasum git cmp diff stat lipo cargo rustc /usr/bin/python3; do
    if ! command -v "$required_cmd" >/dev/null 2>&1; then
        echo "Missing required command: $required_cmd" >&2
        exit 2
    fi
done
legal_files=(LICENSE NOTICE)
for legal_file in "${legal_files[@]}"; do
    if [[ ! -f "$project_dir/$legal_file" || -L "$project_dir/$legal_file" || ! -s "$project_dir/$legal_file" ]]; then
        echo "Missing, empty or symlinked legal release input: $legal_file" >&2
        exit 2
    fi
done
source_dirty=0
if [[ -n "$(git -C "$project_dir" status --porcelain --untracked-files=normal)" ]]; then
    source_dirty=1
fi
if [[ "${MONITOR_RELEASE_ALLOW_DIRTY:-0}" != 1 && "$source_dirty" == 1 ]]; then
    echo "Release source is dirty. Commit and review it before building a distributable candidate." >&2
    exit 2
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
for resource in "${resources[@]}" Info.plist JevKeychain.swift package-release.sh freeze_build_inputs.py "${rust_inputs[@]}"; do
    if [[ ! -f "$project_dir/$resource" || -L "$project_dir/$resource" ]]; then
        echo "Missing or symlinked release input: $resource" >&2
        exit 2
    fi
done
stage_dir="$(mktemp -d "${TMPDIR:-/tmp}/.release-build.XXXXXX")"
stage_dir="$(cd -- "$stage_dir" && pwd -P)"
mounted=0
mount_dir=""
cleanup() {
    if [[ "$mounted" == 1 ]]; then
        hdiutil detach "$mount_dir" >/dev/null 2>&1 || true
    fi
    rm -rf -- "$stage_dir"
}
trap cleanup EXIT
input_dir="$stage_dir/inputs"
build_inputs=("${resources[@]}" Info.plist "${swift_sources[@]}" JevKeychain.swift "${legal_files[@]}" package-release.sh freeze_build_inputs.py "${rust_sources[@]}" "${rust_inputs[@]}" vendor/nisi)
# Retain the root and the helper itself before reading executable source.
/usr/bin/python3 - "$project_dir" "$input_dir" "${build_inputs[@]}" <<'PYFREEZE'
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
nisi_inputs=()
# Verify the pinned public release from the frozen tree before build/sign tools.
nisi_input_list="$(/usr/bin/python3 "$input_dir/bundle_nisi.py" --list-inputs)"
while IFS= read -r resource; do
    nisi_inputs+=("$resource")
done <<< "$nisi_input_list"

version="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$input_dir/Info.plist")"
build="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleVersion' "$input_dir/Info.plist")"
bundle_id="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$input_dir/Info.plist")"
if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || [[ ! "$build" =~ ^[1-9][0-9]*$ ]]; then
    echo "Release Info.plist needs a three-part version and a positive integer build." >&2
    exit 2
fi
if [[ "$bundle_id" != local.codemode.inference-monitor ]]; then
    echo "Unexpected bundle ID: $bundle_id" >&2
    exit 2
fi
# The release target is fixed, independent of the build host's architecture.
arch=arm64
source_commit="$(git -C "$project_dir" rev-parse HEAD)"
script_sha256="$(shasum -a 256 "$input_dir/package-release.sh" | awk '{print $1}')"
developer_dir="${DEVELOPER_DIR:-$(xcode-select -p)}"
xcode_version="$(xcodebuild -version)"
sdk_version="$(xcrun --sdk macosx --show-sdk-version)"
swiftc_path="$(xcrun --find swiftc)"
swiftc_version="$(xcrun swiftc --version 2>/dev/null | head -n 1)"
cargo_path="$(command -v cargo)"
cargo_version="$(cd "$input_dir/$rust_crate" && cargo --version)"
rustc_path="$(command -v rustc)"
rustc_version="$(cd "$input_dir/$rust_crate" && rustc --version)"

output_dir="${MONITOR_RELEASE_OUTPUT_DIR:-$project_dir/dist}"
while [[ "$output_dir" == */ && "$output_dir" != / ]]; do output_dir="${output_dir%/}"; done
if [[ -L "$output_dir" ]]; then
    echo "Refusing a symlinked release output directory." >&2
    exit 2
fi
mkdir -p -- "$output_dir"
output_dir="$(cd -P -- "$output_dir" && pwd -P)"
if [[ "$output_dir/" == "$stage_dir/"* || "$stage_dir/" == "${output_dir%/}/"* ]]; then
    echo "Release output and temporary build directories must be separate." >&2
    exit 2
fi
output_id="$(stat -f '%d:%i' "$output_dir")"
release_name="AGIW-Inference-Monitor-${version}-${arch}"
if [[ "$source_dirty" == 1 ]]; then
    release_name="$release_name-dirty"
fi
release_dmg="$output_dir/$release_name.dmg"
release_manifest="$output_dir/$release_name.manifest.json"
if [[ -e "$release_dmg" || -L "$release_dmg" || -e "$release_manifest" || -L "$release_manifest" ]]; then
    echo "Release output already exists; choose a new version or output directory." >&2
    exit 2
fi

mount_dir="$stage_dir/mounted"
payload_dir="$stage_dir/payload"
stage_app="$payload_dir/Inference Monitor.app"
stage_dmg="$stage_dir/$release_name.dmg"
mkdir -p "$stage_app/Contents/MacOS" "$stage_app/Contents/Resources/web" "$stage_app/Contents/Resources/Legal" "$mount_dir"
/usr/bin/python3 "$input_dir/bundle_nisi.py" --destination "$stage_app/Contents/Resources/nisi"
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
xcrun swiftc -O -warnings-as-errors -target "$arch-apple-macosx13.0" \
    -framework SwiftUI -framework AppKit -framework Metal -framework Security -framework Combine \
    "${swift_files[@]}" -o "$stage_app/Contents/MacOS/InferenceMonitor"
xcrun swiftc -O -warnings-as-errors -target "$arch-apple-macosx13.0" -framework Cocoa -framework Security \
    "$input_dir/JevKeychain.swift" -o "$stage_app/Contents/MacOS/JevKeychain"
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
for legal_file in "${legal_files[@]}"; do
    cp "$input_dir/$legal_file" "$payload_dir/$legal_file"
    cp "$input_dir/$legal_file" "$stage_app/Contents/Resources/Legal/$legal_file"
done
plutil -lint "$stage_app/Contents/Info.plist"

signed_paths=("$stage_app/Contents/MacOS/JevKeychain" "$stage_app/Contents/MacOS/agiw-orchestrator")
if [[ "$monitor_server" == rust ]]; then
    for program in "${rust_programs[@]}"; do
        signed_paths+=("$rust_bin/$program")
    done
fi
for signed in "${signed_paths[@]}"; do
    codesign --force --sign "$sign_identity" --options runtime --timestamp "$signed"
    codesign --verify --strict "$signed"
    signature="$(codesign -dv --verbose=4 "$signed" 2>&1)"
    if ! grep -q '^Timestamp=' <<< "$signature" ||
       ! grep -Eq '^TeamIdentifier=[A-Z0-9]{10}$' <<< "$signature" ||
       ! grep -q '^Authority=Developer ID Application:' <<< "$signature"; then
        echo "${signed##*/} lacks a secure Developer ID Application signature." >&2
        exit 1
    fi
done
codesign --force --sign "$sign_identity" --options runtime --timestamp "$stage_app"
codesign --verify --deep --strict --verbose=2 "$stage_app"
app_signature="$(codesign -dv --verbose=4 "$stage_app" 2>&1)"
if ! grep -q '^Timestamp=' <<< "$app_signature" ||
   ! grep -q '^Authority=Developer ID Application:' <<< "$app_signature"; then
    echo "App lacks a secure Developer ID Application signature; release candidate rejected." >&2
    exit 1
fi
if [[ "$(lipo -archs "$stage_app/Contents/MacOS/InferenceMonitor")" != "$arch" ]]; then
    echo "Compiled app architecture differs from the selected release architecture." >&2
    exit 1
fi
if [[ "$(lipo -archs "$stage_app/Contents/MacOS/JevKeychain")" != "$arch" ]]; then
    echo "Jev Keychain helper must be arm64." >&2
    exit 1
fi
if [[ "$(lipo -archs "$stage_app/Contents/MacOS/agiw-orchestrator")" != "$arch" ]]; then
    echo "Orchestrator MCP server must be arm64." >&2
    exit 1
fi

cat > "$stage_dir/INSTALL.txt" <<'EOF'
AGIW Suite Inference Monitor: installation

Requires an Apple silicon Mac with macOS 13 or later.
EOF
if [[ "$monitor_server" == rust ]]; then
    echo "This build starts the Rust observer without Python." >> "$stage_dir/INSTALL.txt"
else
    cat >> "$stage_dir/INSTALL.txt" <<'EOF'
This build requires Python 3.9 or later at /opt/homebrew/bin/python3, /usr/local/bin/python3,
or /usr/bin/python3. The one at /usr/bin/python3 works only after Apple's
Command Line Tools are installed (xcode-select --install). In Terminal, run
the available path with --version (for example, /opt/homebrew/bin/python3
--version) before opening the app.
EOF
fi
cat >> "$stage_dir/INSTALL.txt" <<'EOF'

Copy Inference Monitor.app to Applications, then open it. The app observes local
inference on this Mac. Public Nisi 0.3.3 is included by default: its Apache-2.0
workflow library, journal and CLI. Open Components to inspect the package.
Choose "Run Nisi self-check" to check it without calling a model.
Using Nisi requires Node.js 22 or newer for Apple silicon, installed separately.
The public CLI offers a fixed demo and a fixed local-model example; the owner's
private Nisi/Jev router is a separately installed integration. Model serving,
Windows workers and SharedChami recovery also require configured components.
No models, Node interpreter or Python interpreter are bundled in this DMG.
The app includes its orchestrator MCP server at Contents/MacOS/agiw-orchestrator.
That binary is signed with the app and is not a separate download.
The optional Jev connector uses TypeSafe's hosted API. Configure your own API key
in AGIW's native Components screen; it is stored in this Mac's login Keychain.
Saving the key makes no network request. An explicit Check Jev connection sends
the saved API key in the authorization header and a fixed synthetic test to
TypeSafe over HTTPS. TypeSafe receives your IP address and standard request
metadata. This check sends no files, task prompts or model inventory.
Provider usage terms and charges apply.

AGIW Inference Monitor is licensed under the Apache License, Version 2.0.
See LICENSE and NOTICE beside the app and in the app's Contents/Resources/Legal
folder. External model weights and separately managed services are not included;
their own licenses and terms apply.
Nisi's original license and provenance manifest are inside the app at
Contents/Resources/nisi/package/LICENSE and Contents/Resources/nisi/manifest.json.
EOF
cp "$stage_dir/INSTALL.txt" "$payload_dir/INSTALL.txt"
hdiutil create -volname "AGIW Inference Monitor $version" -srcfolder "$payload_dir" \
    -format UDZO -fs HFS+ "$stage_dmg" >/dev/null
codesign --force --sign "$sign_identity" --timestamp \
    --identifier "$bundle_id.dmg" "$stage_dmg"
codesign --verify --verbose=2 "$stage_dmg"
dmg_signature="$(codesign -dv --verbose=4 "$stage_dmg" 2>&1)"
if ! grep -q '^Timestamp=' <<< "$dmg_signature" ||
   ! grep -q '^Authority=Developer ID Application:' <<< "$dmg_signature"; then
    echo "DMG lacks a secure Developer ID Application signature; release candidate rejected." >&2
    exit 1
fi

hdiutil attach -readonly -noautoopen -nobrowse -mountpoint "$mount_dir" "$stage_dmg" >/dev/null
mounted=1
mounted_app="$mount_dir/Inference Monitor.app"
codesign --verify --deep --strict --verbose=2 "$mounted_app"
if [[ "$(lipo -archs "$mounted_app/Contents/MacOS/InferenceMonitor")" != "$arch" ]]; then
    echo "Mounted app architecture does not match the release label." >&2
    exit 1
fi
mounted_mcp="$mounted_app/Contents/MacOS/agiw-orchestrator"
if [[ ! -f "$mounted_mcp" || -L "$mounted_mcp" || ! -x "$mounted_mcp" ||
      "$(lipo -archs "$mounted_mcp")" != "$arch" ]] ||
   ! cmp -s "$stage_app/Contents/MacOS/agiw-orchestrator" "$mounted_mcp"; then
    echo "Mounted orchestrator differs from the staged binary." >&2
    exit 1
fi
codesign --verify --strict "$mounted_mcp"
if ! cmp -s "$stage_app/Contents/Info.plist" "$mounted_app/Contents/Info.plist" ||
   [[ "$(plutil -extract AGIWMonitorServer raw -expect string "$mounted_app/Contents/Info.plist")" != "$monitor_server" ]]; then
    echo "Mounted app metadata differs from the staged app or selected server." >&2
    exit 1
fi
if [[ "$monitor_server" == rust ]]; then
    for program in "${rust_programs[@]}"; do
        mounted_binary="$mounted_app/Contents/Resources/bin/$program"
        if [[ ! -f "$mounted_binary" || -L "$mounted_binary" || ! -x "$mounted_binary" ||
              "$(lipo -archs "$mounted_binary")" != "$arch" ]] ||
           ! cmp -s "$rust_bin/$program" "$mounted_binary"; then
            echo "Mounted $program differs from the signed arm64 executable." >&2
            exit 1
        fi
        codesign --verify --strict "$mounted_binary"
    done
fi
for resource in "${resources[@]}"; do
    if ! cmp -s "$input_dir/$resource" "$mounted_app/Contents/Resources/$resource"; then
        echo "Mounted app resource differs from the frozen input: $resource" >&2
        exit 1
    fi
done
for resource in "${nisi_inputs[@]}"; do
    if ! cmp -s "$input_dir/$resource" "$mounted_app/Contents/Resources/${resource#vendor/}"; then
        echo "Mounted Nisi resource differs from the pinned input: $resource" >&2
        exit 1
    fi
done
for legal_file in "${legal_files[@]}"; do
    if ! cmp -s "$input_dir/$legal_file" "$mount_dir/$legal_file" ||
       ! cmp -s "$input_dir/$legal_file" "$mounted_app/Contents/Resources/Legal/$legal_file"; then
        echo "Mounted legal file differs from the frozen input: $legal_file" >&2
        exit 1
    fi
done
if ! cmp -s "$stage_dir/INSTALL.txt" "$mount_dir/INSTALL.txt"; then
    echo "Mounted installation note differs from the generated input." >&2
    exit 1
fi
hdiutil detach "$mount_dir" >/dev/null
mounted=0

# Recheck through the same no-follow reader, never through live-path cmp/shasum.
rechecked_dir="$stage_dir/rechecked-inputs"
/usr/bin/python3 "$input_dir/freeze_build_inputs.py" "$project_dir" "$rechecked_dir" "${build_inputs[@]}"
if [[ "$(git -C "$project_dir" rev-parse HEAD)" != "$source_commit" ]] ||
   [[ "$(shasum -a 256 "$rechecked_dir/package-release.sh" | awk '{print $1}')" != "$script_sha256" ]] ||
   [[ "${DEVELOPER_DIR:-$(xcode-select -p)}" != "$developer_dir" ]] ||
   [[ "$(xcodebuild -version)" != "$xcode_version" ]] ||
   [[ "$(xcrun --sdk macosx --show-sdk-version)" != "$sdk_version" ]] ||
   [[ "$(xcrun --find swiftc)" != "$swiftc_path" ]] ||
   [[ "$(xcrun swiftc --version 2>/dev/null | head -n 1)" != "$swiftc_version" ]] ||
   [[ "$(command -v cargo)" != "$cargo_path" ]] ||
   [[ "$(cd "$input_dir/$rust_crate" && cargo --version)" != "$cargo_version" ]] ||
   [[ "$(command -v rustc)" != "$rustc_path" ]] ||
   [[ "$(cd "$input_dir/$rust_crate" && rustc --version)" != "$rustc_version" ]]; then
    echo "Source revision, release script, or selected toolchain changed during the build." >&2
    exit 1
fi
if ! diff -qr "$input_dir/rust" "$rechecked_dir/rust" >/dev/null; then
    echo "Rust inputs changed during the build." >&2
    exit 1
fi
if ! diff -qr "$input_dir/monitor-app" "$rechecked_dir/monitor-app" >/dev/null; then
    echo "Swift inputs changed during the build." >&2
    exit 1
fi
manifest_inputs=("${resources[@]}" "${nisi_inputs[@]}" Info.plist "${swift_files[@]#"$input_dir/"}" JevKeychain.swift "${legal_files[@]}" package-release.sh freeze_build_inputs.py preview-pilot/fleet-workers.json)
for resource in "${manifest_inputs[@]}"; do
    if ! cmp -s "$rechecked_dir/$resource" "$input_dir/$resource"; then
        echo "Release input changed during the build: $resource" >&2
        exit 1
    fi
done
if [[ "$source_dirty" == 0 && -n "$(git -C "$project_dir" status --porcelain --untracked-files=normal)" ]]; then
    echo "Source became dirty during the build." >&2
    exit 1
fi

dmg_sha256="$(shasum -a 256 "$stage_dmg" | awk '{print $1}')"
install_sha256="$(shasum -a 256 "$stage_dir/INSTALL.txt" | awk '{print $1}')"
mcp_sha256="$(shasum -a 256 "$stage_app/Contents/MacOS/agiw-orchestrator" | awk '{print $1}')"
/usr/bin/python3 - "$stage_dir/manifest.json" "$input_dir" "$source_commit" "$source_dirty" "$script_sha256" \
    "$version" "$build" "$bundle_id" "$arch" "$xcode_version" "$sdk_version" "$swiftc_version" \
    "$cargo_version" "$rustc_version" "$mcp_sha256" "$dmg_sha256" "$install_sha256" "$monitor_server" "$stage_app" \
    "${manifest_inputs[@]}" <<'PY'
import hashlib
import json
import os
import sys
from pathlib import Path

(out, frozen, commit, dirty, script_hash, version, build, bundle_id, arch,
 xcode_version, sdk_version, swiftc_version, cargo_version, rustc_version,
 mcp_sha256, dmg_hash, install_hash, monitor_server, app, *inputs) = sys.argv[1:]
frozen = Path(frozen)
pending = [frozen / 'rust']
candidates = []
while pending:
    with os.scandir(pending.pop()) as entries:
        for entry in entries:
            path = Path(entry.path)
            if entry.is_dir(follow_symlinks=False):
                pending.append(path)
            else:
                candidates.append(path)
inputs.extend(str(path.relative_to(frozen)) for path in candidates if path.is_file())
# The manifest records exact relative inputs. The caller passes source files by
# name so no owner's absolute path is written into the distributable metadata.
record = {
    'kind': 'agiw.monitor.release-candidate.v1',
    'sourceCommit': commit,
    'sourceDirty': dirty == '1',
    'releaseScriptSha256': script_hash,
    'version': version,
    'build': build,
    'bundleId': bundle_id,
    'architecture': arch,
    'monitorServer': monitor_server,
    'xcodeVersion': xcode_version,
    'macosSdkVersion': sdk_version,
    'swiftcVersion': swiftc_version,
    'cargoVersion': cargo_version,
    'rustcVersion': rustc_version,
    'mcpServer': {
        'path': 'Inference Monitor.app/Contents/MacOS/agiw-orchestrator',
        'sha256': mcp_sha256,
    },
    'dmgSha256BeforeNotarization': dmg_hash,
    'candidateStatus': 'signed_unnotarized',
    'installationNoteSha256': install_hash,
    'legalFiles': {
        name: [name, f'Inference Monitor.app/Contents/Resources/Legal/{name}']
        for name in ('LICENSE', 'NOTICE')
    },
    'inputSha256': {
        name: hashlib.sha256((frozen / name).read_bytes()).hexdigest()
        for name in inputs
    },
}
if monitor_server == 'rust':
    record['rustBinarySha256'] = {
        str(path.relative_to(app)): hashlib.sha256(path.read_bytes()).hexdigest()
        for path in (Path(app) / 'Contents/Resources/bin').iterdir()
    }
Path(out).write_text(json.dumps(record, indent=2, sort_keys=True) + '\n')
PY
rollback_copy() {
    if [[ -n "$2" && ! -e "$pending/$1" && "$(stat -f '%d:%i' "$1" 2>/dev/null)" == "$2" ]]; then
        rm -f -- "$1"
    fi
}
cleanup_output() {
    rollback_copy "$dmg" "$dmg_id" || true
    rollback_copy "$manifest" "$manifest_id" || true
    rm -f -- "$pending/$dmg" "$pending/$manifest" || true
    rmdir "$pending" || true
    cleanup
}
publish_copy() {
    if [[ -e "$1" || -L "$1" ]]; then
        echo "Release output already exists: $1" >&2
        return 1
    fi
    mv -n "$pending/$1" .
    if [[ -e "$pending/$1" ]]; then
        echo "Could not publish release output: $1" >&2
        return 1
    fi
}
cd -P -- "$output_dir"
if [[ -L "$output_dir" || "$(stat -f '%d:%i' .)" != "$output_id" ]]; then
    echo "Release output directory changed during the build." >&2
    exit 2
fi
dmg="${release_dmg##*/}"
manifest="${release_manifest##*/}"
pending=".$release_name.pending"
dmg_id=""
manifest_id=""
mkdir -m 700 "$pending"
trap cleanup_output EXIT
trap 'exit 1' HUP INT TERM
cp "$stage_dmg" "$pending/$dmg"
cp "$stage_dir/manifest.json" "$pending/$manifest"
cmp "$stage_dmg" "$pending/$dmg"
cmp "$stage_dir/manifest.json" "$pending/$manifest"
dmg_id="$(stat -f '%d:%i' "$pending/$dmg")"
manifest_id="$(stat -f '%d:%i' "$pending/$manifest")"
publish_copy "$manifest"
publish_copy "$dmg"
if [[ "$(stat -f '%d:%i' "$manifest")" != "$manifest_id" || "$(stat -f '%d:%i' "$dmg")" != "$dmg_id" ]]; then
    echo "Release output changed during publication." >&2
    exit 1
fi
rmdir "$pending"
trap cleanup EXIT
echo "Built timestamped, signed release candidate: $release_dmg"
echo "SHA-256 before notarization: $dmg_sha256"
echo "Notarization, staple, clean-Mac assessment, and publication remain pending."
