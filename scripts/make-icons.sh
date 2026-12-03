#!/bin/sh
# Renders the icon and builds packaging/macos/AppIcon.icns and the Linux PNG.
set -eu
cd "$(dirname "$0")/.."
work=$(mktemp -d)
swift packaging/render-icon.swift "$work/icon-1024.png"
mkdir -p "$work/AppIcon.iconset"
for size in 16 32 128 256 512; do
  sips -z $size $size "$work/icon-1024.png" --out "$work/AppIcon.iconset/icon_${size}x${size}.png" >/dev/null
  double=$((size * 2))
  sips -z $double $double "$work/icon-1024.png" --out "$work/AppIcon.iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$work/AppIcon.iconset" -o packaging/macos/AppIcon.icns
sips -z 512 512 "$work/icon-1024.png" --out packaging/linux/shokai.png >/dev/null
rm -rf "$work"
echo "Built packaging/macos/AppIcon.icns and packaging/linux/shokai.png"
