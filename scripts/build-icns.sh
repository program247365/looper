#!/usr/bin/env bash
# Rebuild assets/macos/Looper.icns from the SVG sources. Dev-only (needs
# rsvg-convert: `brew install librsvg`); the .icns is committed so CI and
# Homebrew never need it.
#
# looper-icon.svg is the full mark (dot ribbon with amplitude stacks).
# looper-icon-small.svg is the same curve as one thick stroke, used for the
# 16px and 32px slots — Raycast's Now Playing badge renders the icon at that
# size, where the dots would blur into nothing.

set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SRC="$ROOT/assets/macos"
SET="$(mktemp -d)/Looper.iconset"
mkdir -p "$SET"

render() { # <px> <svg> <name>
  rsvg-convert -w "$1" -h "$1" "$SRC/$2" -o "$SET/$3.png"
}

render 16   looper-icon-small.svg icon_16x16
render 32   looper-icon-small.svg icon_16x16@2x
render 32   looper-icon-small.svg icon_32x32
render 64   looper-icon.svg       icon_32x32@2x
render 128  looper-icon.svg       icon_128x128
render 256  looper-icon.svg       icon_128x128@2x
render 256  looper-icon.svg       icon_256x256
render 512  looper-icon.svg       icon_256x256@2x
render 512  looper-icon.svg       icon_512x512
render 1024 looper-icon.svg       icon_512x512@2x

iconutil -c icns "$SET" -o "$SRC/Looper.icns"
echo "$SRC/Looper.icns"
