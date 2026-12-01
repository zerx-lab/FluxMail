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
rm -rf "$OUT" && mkdir -p "$OUT/android" "$OUT/windows"

# icon.json's fill: a vertical gradient that reaches its end color at 70% of the height.
TOP='#7DD3FC'
BOTTOM='#0EA5E9'
gradient() { # side output
  local ramp=$(($1 * 7 / 10))
  magick -size "${1}x${ramp}" "gradient:$TOP-$BOTTOM" \
    -background "$BOTTOM" -gravity north -extent "${1}x${1}" -depth 8 "$2"
}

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
gradient 1024 "$TMP/fill.png"
magick "$TMP/fill.png" "$TMP/square.png" -compose over -composite -alpha off -depth 8 "$OUT/ios.png"

# Windows .ico for `cargo run` (src/main.rs); `nsh run` and `nsh package` make their own.
magick "$OUT/square.png" -define icon:auto-resize=256,64,48,32,24,16 "$OUT/windows/FluxMail.ico"

# Android adaptive icon. Layers are 108dp; the launcher shows the inner 72dp, so the
# 1024px icon canvas maps to the central 2/3 of each layer and the artwork stays inside
# the 66dp safe circle.
LAYER=1024
ART=$((LAYER * 2 / 3))
gradient "$LAYER" "$OUT/android/background.png"
layer() { # svg output
  rsvg-convert -w "$ART" -h "$ART" "$SRC/Assets/$1" -o "$TMP/art.png"
  magick "$TMP/art.png" -background none -gravity center -extent "${LAYER}x${LAYER}" "PNG32:$2"
}
for name in streaks envelope flap spark; do layer "$name.svg" "$TMP/$name.png"; done
# Bottom to top, as Icon Composer stacks its groups (the first listed is the topmost).
magick "$TMP/streaks.png" "$TMP/envelope.png" -compose over -composite \
  "$TMP/flap.png" -compose over -composite \
  "$TMP/spark.png" -compose over -composite -depth 8 "PNG32:$OUT/android/foreground.png"
# Monochrome: one color, so the flap is cut out of the envelope to stay visible.
magick "$TMP/envelope.png" "$TMP/flap.png" -compose dst-out -composite \
  "$TMP/streaks.png" -compose over -composite \
  "$TMP/spark.png" -compose over -composite \
  -fill white -colorize 100 -depth 8 "PNG32:$OUT/android/monochrome.png"

echo "icons written to $(pwd)/$OUT"
