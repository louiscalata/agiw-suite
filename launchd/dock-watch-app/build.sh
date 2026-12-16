#!/bin/zsh
# Build "AGIW Dock Watch.app" into OUT_DIR (default: current folder) and ad-hoc sign it.
# No Team ID, no keychain. Rebuilding changes the signature, so Full Disk Access must be granted again.
set -eu
here=${0:A:h}; out=${1:-$PWD}; app="$out/AGIW Dock Watch.app"
rm -rf "$app"; mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$here/Info.plist" "$app/Contents/Info.plist"
cp "$here/../../dock_watch.py" "$app/Contents/Resources/dock_watch.py"
/usr/bin/clang -O2 -Wall -Wextra -o "$app/Contents/MacOS/AGIW Dock Watch" "$here/launcher.c"
/usr/bin/codesign --force --sign - --identifier io.github.louiscalata.agiw.dock-watch "$app"
/usr/bin/codesign --verify --strict "$app"
echo "$app"
