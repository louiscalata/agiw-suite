#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")"
work="$(mktemp -d "$TMPDIR/monitor-check.XXXXXXXX")"
trap 'rm -r "$work"' EXIT
developer="$(xcode-select -p)"
export PATH="$developer/Toolchains/XcodeDefault.xctoolchain/usr/bin:$PATH"
export SDKROOT="$developer/Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk"
export CLANG_MODULE_CACHE_PATH="$work/modules"
flags=(-j 2 -target arm64-apple-macosx13.0 -warnings-as-errors -module-cache-path "$work/modules" "$@")
swiftc -version
swiftc "${flags[@]}" -typecheck Core/*.swift App/*.swift Screens/*.swift
echo "PASS app typecheck arm64-apple-macosx13.0 -warnings-as-errors"
for test in Tests/*Tests.swift; do
    name="$(basename "$test" .swift)"
    swiftc "${flags[@]}" -whole-module-optimization -parse-as-library Core/*.swift Tests/Support.swift "$test" -o "$work/$name"
    "$work/$name"
    echo "PASS $name"
done
