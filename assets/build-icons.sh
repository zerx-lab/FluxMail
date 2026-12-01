#!/usr/bin/env bash
# Render FluxMail.icon (Icon Composer, Liquid Glass) into per-platform icon files.
# Requires Xcode 26+ (ictool), ImageMagick (magick), iconutil.
set -euo pipefail
cd "$(dirname "$0")"

ICT="${ICTOOL:-/Applications/Xcode.app/Contents/Applications/Icon Composer.app/Contents/Executables/ictool}"
SRC=FluxMail.icon
OUT=icon
rm -rf "$OUT" && mkdir -p "$OUT"/{macos,android,web,windows,linux}

render() { # platform rendition size output
  "$ICT" "$SRC" --export-image --output-file "$4" \
    --platform "$1" --rendition "$2" --width "$3" --height "$3" --scale 1 >/dev/null
}

# Master renders. ictool draws the squircle full-bleed; desktop icons follow the
# macOS grid (824px tile centered on a 1024px transparent canvas) so they match
# neighbouring icons in the Dock / taskbar. iOS render is the full-bleed square.
for pair in Default:logo Dark:logo-dark; do
  render macOS "${pair%%:*}" 824 "$OUT/tile.png"
  magick "$OUT/tile.png" -background none -gravity center -extent 1024x1024 "$OUT/${pair##*:}.png"
done
rm "$OUT/tile.png"
render iOS Default 1024 "$OUT/logo-square.png"

# macOS .icns (non-Xcode builds); Xcode builds use FluxMail.icon directly.
SET="$OUT/macos/FluxMail.iconset"
mkdir -p "$SET"
for s in 16 32 128 256 512; do
  magick "$OUT/logo.png" -resize ${s}x${s} "$SET/icon_${s}x${s}.png"
  magick "$OUT/logo.png" -resize $((s * 2))x$((s * 2)) "$SET/icon_${s}x${s}@2x.png"
done
iconutil -c icns "$SET" -o "$OUT/macos/FluxMail.icns"
rm -rf "$SET"

# Windows .ico and Linux hicolor PNG.
magick "$OUT/logo.png" -define icon:auto-resize=256,128,64,48,32,24,16 "$OUT/windows/FluxMail.ico"
magick "$OUT/logo.png" -resize 512x512 "$OUT/linux/fluxmail.png"

# Android legacy launcher icons; the launcher applies its own mask to the square render.
for pair in mdpi:48 hdpi:72 xhdpi:96 xxhdpi:144 xxxhdpi:192; do
  d=${pair%%:*} s=${pair##*:}
  mkdir -p "$OUT/android/mipmap-$d"
  magick "$OUT/logo-square.png" -resize ${s}x${s} "$OUT/android/mipmap-$d/ic_launcher.png"
done
magick "$OUT/logo-square.png" -resize 512x512 "$OUT/android/play-store.png"

# Web.
magick "$OUT/logo.png" -resize 180x180 "$OUT/web/apple-touch-icon.png"
magick "$OUT/logo.png" -resize 192x192 "$OUT/web/icon-192.png"
magick "$OUT/logo.png" -resize 512x512 "$OUT/web/icon-512.png"
magick "$OUT/logo.png" -define icon:auto-resize=48,32,16 "$OUT/web/favicon.ico"

echo "icons written to $(pwd)/$OUT"
