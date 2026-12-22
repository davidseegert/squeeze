#!/bin/bash
# Rebuilds rust/packaging/AppIcon.icns from rust/packaging/AppIcon.svg.
# Needs librsvg (brew install librsvg) plus macOS's iconutil.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
SVG="$ROOT/packaging/AppIcon.svg"
ICNS="$ROOT/packaging/AppIcon.icns"

if ! command -v rsvg-convert >/dev/null 2>&1; then
    echo "rsvg-convert not found — install it with: brew install librsvg" >&2
    exit 1
fi

WORK="$(mktemp -d "${TMPDIR:-/tmp}/squeeze-icon.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
ICONSET="$WORK/AppIcon.iconset"
mkdir -p "$ICONSET"

for size in 16 32 128 256 512; do
    rsvg-convert -w "$size" -h "$size" "$SVG" -o "$ICONSET/icon_${size}x${size}.png"
    rsvg-convert -w "$((size * 2))" -h "$((size * 2))" "$SVG" -o "$ICONSET/icon_${size}x${size}@2x.png"
done

iconutil -c icns "$ICONSET" -o "$ICNS"
echo "Wrote $ICNS"
