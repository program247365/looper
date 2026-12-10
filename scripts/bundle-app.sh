#!/usr/bin/env bash
# Wrap a built looper binary in Looper.app and ad-hoc sign it.
# Usage: bundle-app.sh <looper-binary> <output-dir> <version>
#
# Why a bundle: macOS reports a Now Playing client by its code-signing
# identifier, and Raycast's Now Playing widget only shows clients running from
# inside an app bundle. A bare binary shows up as "looper-<hash>" and is
# dropped. The process must exec from Contents/MacOS — a symlink to it is not
# enough, so callers put a wrapper script (not a symlink) on PATH.

set -euo pipefail

if [[ $# -ne 3 ]]; then
  echo "usage: $0 <looper-binary> <output-dir> <version>" >&2
  exit 2
fi

BIN="$1"
OUT="$2"
VERSION="$3"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP="$OUT/Looper.app"

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$ROOT/assets/macos/Info.plist" "$APP/Contents/Info.plist"
/usr/libexec/PlistBuddy \
  -c "Set :CFBundleShortVersionString $VERSION" \
  -c "Set :CFBundleVersion $VERSION" \
  "$APP/Contents/Info.plist"
cp "$ROOT/assets/macos/Looper.icns" "$APP/Contents/Resources/Looper.icns"
install -m 755 "$BIN" "$APP/Contents/MacOS/looper"
codesign --force --sign - "$APP"

echo "$APP"
