#!/usr/bin/env bash
# Print a HUD-free landmark view as a classic transparent 256px map preview.
# ImageMagick is only needed when authoring the PNG, never when building a pack.
set -euo pipefail
if [[ $# != 2 ]]; then
    echo "Usage: $0 landmark.png levelshots/mapname.png" >&2
    exit 2
fi

im=convert
if command -v magick >/dev/null; then
    im=magick
fi

# One hand-drawn paper outline for the whole set. The small nicks and off-square
# aperture should survive at menu size. Keep the outside transparent.
paper='polygon 4,9 7,6 31,5 42,6 76,6 83,7 88,5 132,6 147,5 166,6
    204,5 210,6 207,11 213,4 235,3 242,9 243,50 245,82 245,106
    242,108 246,109 247,165 249,235 247,242 224,243 218,242 191,244
    149,244 139,246 92,246 64,248 28,248 10,250 6,243 5,201
    6,190 3,188 4,175 6,172 5,135 4,113 5,82 4,50'
aperture='polygon 9,11 237,9 244,237 11,245'

# Apply grain at final resolution so that shrinking the source cannot erase it.
MAGICK_THREAD_LIMIT=1 "$im" -size 256x256 xc:none \
    -stroke '#191919aa' -strokewidth 1.5 -fill '#dedede' -draw "$paper" \
    \( "$1" -alpha off -resize '244x244^' -gravity center -background black -extent 256x256 \
       -colorspace Gray \
       -seed 84 -attenuate 0.52 +noise Gaussian -colorspace sRGB \
       \( -size 256x256 xc:none -stroke none -fill white -draw "$aperture" \) \
       -compose CopyOpacity -composite \) \
    -compose Over -composite -strip "PNG32:$2"
