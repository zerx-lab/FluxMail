#!/usr/bin/env bash
# Render FluxMail.icon (Icon Composer, Liquid Glass) into the PNGs nsh.json "icon" names.
# NSH derives every platform format from them (icns, ico, Assets.car, mipmaps, favicons).
# Requires Xcode 26+ (ictool), ImageMagick (magick), rsvg-convert (librsvg).
set -euo pipefail
cd "$(dirname "$0")"

ICT="${ICTOOL:-/Applications/Xcode.app/Contents/Applications/Icon Composer.app/Contents/Executables/ictool}"
SRC=FluxMail.icon
OUT=icon
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
mkdir -p "$OUT/android" "$OUT/windows"

# Full-height background from icon.json.
TOP='#277AFF'
BOTTOM='#2516B4'

render() { # platform size output
  "$ICT" "$SRC" --export-image --output-file "$3" \
    --platform "$1" --rendition Default --width "$2" --height "$2" --scale 1 >/dev/null
}

# macOS: the squircle on the macOS grid (824px tile centered on a 1024px transparent canvas).
render macOS 824 "$TMP/tile.png"
magick "$TMP/tile.png" -background none -gravity center -extent 1024x1024 -depth 8 "$OUT/macos.png"

# Windows, Linux, Web: the squircle filling the canvas; corners stay transparent.
render iOS 1024 "$TMP/square.png"
magick "$TMP/square.png" -depth 8 "$OUT/square.png"

# iOS: the system masks the icon itself and requires it opaque, so the squircle sits on
# the icon's own fill and the alpha channel goes.
magick -size 1024x1024 "gradient:$TOP-$BOTTOM" "$TMP/fill.png"
magick "$TMP/fill.png" "$TMP/square.png" -compose over -composite -alpha off -depth 8 "$OUT/ios.png"

# Windows .ico for `cargo run` (src/main.rs); `nsh run` and `nsh package` make their own.
magick "$OUT/square.png" -define icon:auto-resize=256,64,48,32,24,16 "$OUT/windows/FluxMail.ico"

# Android adaptive icon. Layers are 108dp; the launcher shows the inner 72dp, so the
# 1024px icon canvas maps to the central 2/3 of each layer and the artwork stays inside
# the 66dp safe circle.
LAYER=1024
ART=$((LAYER * 2 / 3))
# Extend the visible gradient with its end colors into the launcher's bleed.
magick -size "${LAYER}x${ART}" "gradient:$TOP-$BOTTOM" \
  -gravity south -background "$TOP" -extent "${LAYER}x$(((LAYER + ART) / 2))" \
  -gravity north -background "$BOTTOM" -extent "${LAYER}x${LAYER}" -depth 8 "$OUT/android/background.png"
for name in returns fold wing; do
  rsvg-convert -w "$ART" -h "$ART" "$SRC/Assets/$name.svg" -o "$TMP/$name.png"
done
magick "$TMP/returns.png" "$TMP/fold.png" "$TMP/wing.png" -background none -layers merge \
  -gravity center -extent "${LAYER}x${LAYER}" "PNG32:$OUT/android/foreground.png"
# The folded M reads as one silhouette without the shading.
magick "$OUT/android/foreground.png" -fill white -colorize 100 "PNG32:$OUT/android/monochrome.png"

echo "icons written to $(pwd)/$OUT"
