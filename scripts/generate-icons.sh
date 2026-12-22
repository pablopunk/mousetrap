#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP_ICON_NAME="AppIcon"
ICON_SOURCE="$ROOT/assets/${APP_ICON_NAME}.iconset"
OUTPUT_ICNS="${1:-$ROOT/assets/${APP_ICON_NAME}.icns}"
OUTPUT_PNG="$ROOT/assets/${APP_ICON_NAME}.png"

if [[ ! -d "$ICON_SOURCE" ]]; then
  echo "Iconset source not found: $ICON_SOURCE" >&2
  exit 1
fi

mkdir -p "$(dirname "$OUTPUT_ICNS")" "$(dirname "$OUTPUT_PNG")"
rm -f "$OUTPUT_ICNS" "$OUTPUT_PNG"

echo "Iconset source: $ICON_SOURCE"
iconutil --convert icns "$ICON_SOURCE" --output "$OUTPUT_ICNS"
cp "$ICON_SOURCE/icon_256x256.png" "$OUTPUT_PNG"

echo "Done. Generated:"
echo "- $OUTPUT_ICNS"
echo "- $OUTPUT_PNG"
