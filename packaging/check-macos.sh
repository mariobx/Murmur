#!/usr/bin/env bash
set -euo pipefail
artifacts="${1:-target/desktop/artifacts}"
mount="$(mktemp -d)/Murmur Test"
hdiutil attach -readonly -nobrowse -mountpoint "$mount" "$artifacts"/*.dmg
trap 'hdiutil detach "$mount" && rmdir "$(dirname "$mount")"' EXIT
app="$mount/Murmur.app"
plutil -lint "$app/Contents/Info.plist"
test "$(plutil -extract CFBundleExecutable raw "$app/Contents/Info.plist")" = murmur
test -s "$app/Contents/Resources/Murmur.icns"
cmp LICENSE "$app/Contents/Resources/LICENSE"
codesign --verify --deep --strict "$app"
python3 packaging/smoke.py "$app/Contents/MacOS"
