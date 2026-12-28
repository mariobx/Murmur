#!/usr/bin/env bash
set -euo pipefail
artifacts="${1:-target/desktop/artifacts}"
tmp="$(mktemp -d)"
trap 'rm -rf -- "$tmp"' EXIT
mkdir "$tmp/Portable Murmur" "$tmp/Debian Murmur"
tar -xzf "$artifacts"/*.tar.gz --strip-components=1 -C "$tmp/Portable Murmur"
if command -v dpkg-deb >/dev/null; then
    dpkg-deb -x "$artifacts"/*.deb "$tmp/Debian Murmur"
else
    bsdtar -xOf "$artifacts"/*.deb data.tar.gz | tar -xz -C "$tmp/Debian Murmur"
fi
for prefix in "$tmp/Portable Murmur" "$tmp/Debian Murmur/usr"; do
    test -s "$prefix/share/icons/hicolor/256x256/apps/murmur.png"
    grep -qx 'Exec=murmur' "$prefix/share/applications/murmur.desktop"
    cmp LICENSE "$prefix/share/doc/murmur/LICENSE"
    python3 packaging/smoke.py "$prefix/bin"
done
