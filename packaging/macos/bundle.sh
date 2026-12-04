#!/usr/bin/env bash
# Usage: packaging/macos/bundle.sh <path/to/ps5dl-gui binary> <output dir> [version]
# Builds <output dir>/ps5dl.app and signs it ad hoc (or with $MACOS_SIGN_IDENTITY).
set -euo pipefail
BIN="$1"; OUT="$2"; VERSION="${3:-$(grep -m1 '^version' "$(dirname "$0")/../../Cargo.toml" | cut -d'"' -f2)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
APP="$OUT/ps5dl.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/ps5dl-gui"
sed "s/__VERSION__/$VERSION/g" "$HERE/Info.plist" > "$APP/Contents/Info.plist"
[ -f "$HERE/ps5dl.icns" ] && cp "$HERE/ps5dl.icns" "$APP/Contents/Resources/ps5dl.icns"
codesign --force --deep --options runtime --timestamp=none -s "${MACOS_SIGN_IDENTITY:--}" "$APP"
echo "$APP"
