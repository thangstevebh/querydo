#!/bin/sh
# Renders apps/desktop/assets/icon/querydo.svg into the app icon (querydo.icns), the picture of
# About (about.png) and the icons of the .deb (hicolor/), all committed so packaging needs only
# the tools of macOS.
# Needs resvg (`brew install resvg`).
set -eu

cd "$(dirname "$0")/../apps/desktop/assets/icon"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

set="$work/querydo.iconset"
mkdir "$set"
for size in 16 32 128 256 512; do
    resvg -w "$size" -h "$size" querydo.svg "$set/icon_${size}x${size}.png"
    resvg -w $((size * 2)) -h $((size * 2)) querydo.svg "$set/icon_${size}x${size}@2x.png"
done
iconutil -c icns -o querydo.icns "$set"
# 64 pt in About, drawn at 2x.
resvg -w 128 -h 128 querydo.svg about.png
# The icons of the .deb, in the sizes of the hicolor theme beside the scalable one.
for size in 16 24 32 48 64 128 256 512; do
    mkdir -p "hicolor/${size}x${size}"
    resvg -w "$size" -h "$size" querydo.svg "hicolor/${size}x${size}/querydo.png"
done
