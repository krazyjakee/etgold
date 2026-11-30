#!/usr/bin/env bash
# Reproducible Website Gallery Screenshot Capture Script.
#
# Captures matching 16:9 screenshots of ETGold (--preset etgold by default) and the stock
# ET:Legacy client (etl.x86_64) from the version-controlled viewpoint manifest
# `scripts/gallery/viewpoints.tsv` (defaulting to the first neutral spectator camera
# `info_player_intermission` for each of the 6 stock W:ET maps, plus any custom places),
# converts them to web-optimized WebP assets + `gallery.json`, and writes a side-by-side
# review contact sheet.
#
# MANUAL / GPU-REQUIRED: both clients need a display (X11/Wayland) and a Vulkan/OpenGL GPU.
# Every run uses isolated temporary fs_homepaths (never touches ~/.etgold or ~/.etlegacy).
#
# Usage:
#   scripts/gallery/capture_gallery.sh [OPTIONS]
#
# Options:
#   --out DIR               Output directory for raw captures, web assets, and review sheet
#                           (default: target/gallery)
#   --site-dir DIR          Copy finished `*.webp` and `gallery.json` to DIR/assets/gallery/
#   --viewpoints FILE       Viewpoints manifest TSV (default: scripts/gallery/viewpoints.tsv)
#   --only ID[,ID...]       Capture only the listed viewpoint IDs (e.g. oasis,battery)
#   --preset NAME           ETGold preset: etgold | classic (default: etgold)
#   --width W               Capture width in pixels (default: 1920)
#   --height H              Capture height in pixels (default: 1080)
#   --fov DEG               Horizontal 4:3 FOV (`cg_fov`, default: 90)
#   --refresh-viewpoints    Re-extract `spectator` rows from stock BSPs before capturing
#   --skip-etlegacy         Skip ET:Legacy reference captures (ETGold-only)
#   --no-build              Reuse existing etgold-client and ab_diff binaries
#   -h, --help              Show this help text
#
# Environment overrides:
#   ETGOLD_ET_DIR               Path to W:ET / ET:Legacy install (default: ~/etlegacy)
#   ETGOLD_ETL                  Path to etl.x86_64 binary (default: $ETGOLD_ET_DIR/etl.x86_64)
#   ETGOLD_GALLERY_MOD          ET:Legacy fs_game mod (default: legacy)
#   ETGOLD_GALLERY_PROFILE      Cargo build profile flag (default: --release)
#   ETGOLD_GALLERY_TIMEOUT      Per-capture timeout in seconds (default: 180)
#   ETGOLD_GALLERY_SETTLE       ET:Legacy wait frames after setviewpos (default: 150)
#   ETGOLD_GALLERY_FRAMES       ETGold minimum frames after ready (default: 24)
#   ETGOLD_GALLERY_QUALITY      Full-size WebP quality 1-100 (default: 86)
#   ETGOLD_GALLERY_THUMB_W      Thumbnail width in pixels (default: 640)
#   ETGOLD_KEEP_HOMEPATH        If non-empty, keep temporary fs_homepath directories
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
ET_DIR="${ETGOLD_ET_DIR:-$HOME/etlegacy}"
ETL="${ETGOLD_ETL:-$ET_DIR/etl.x86_64}"
MOD="${ETGOLD_GALLERY_MOD:-legacy}"
CARGO_PROFILE="${ETGOLD_GALLERY_PROFILE:---release}"
TIMEOUT="${ETGOLD_GALLERY_TIMEOUT:-180}"
SETTLE_FRAMES="${ETGOLD_GALLERY_SETTLE:-150}"
ETGOLD_MIN_FRAMES="${ETGOLD_GALLERY_FRAMES:-24}"
WEBP_QUALITY="${ETGOLD_GALLERY_QUALITY:-86}"
THUMB_W="${ETGOLD_GALLERY_THUMB_W:-640}"

# Stock ET:Legacy renderer1 defaults for authentic reference captures.
ETL_GAMMA="${ETGOLD_GALLERY_ETL_GAMMA:-1.3}"
ETL_INTENSITY="${ETGOLD_GALLERY_ETL_INTENSITY:-1}"
ETL_MAP_OVERBRIGHT="${ETGOLD_GALLERY_ETL_MAP_OVERBRIGHT:-2}"
# GT_WOLF (2) never auto-opens the campaign limbo panel on first snapshot.
ETL_GAMETYPE="${ETGOLD_GALLERY_ETL_GAMETYPE:-2}"

OUT="$ROOT_DIR/target/gallery"
SITE_DIR=""
VIEWPOINTS="$ROOT_DIR/scripts/gallery/viewpoints.tsv"
ONLY=""
PRESET="etgold"
WIDTH="1920"
HEIGHT="1080"
FOV="90"
REFRESH_VIEWPOINTS=0
SKIP_ETLEGACY=0
NO_BUILD=0

die() { echo "ERROR: $*" >&2; exit 1; }

usage() {
  sed -n '2,39p' "$0" | sed 's/^# \{0,1\}//'
}

while (($# > 0)); do
  case "$1" in
    --out) OUT="$2"; shift 2 ;;
    --site-dir) SITE_DIR="$2"; shift 2 ;;
    --viewpoints) VIEWPOINTS="$2"; shift 2 ;;
    --only) ONLY="$2"; shift 2 ;;
    --preset) PRESET="$2"; shift 2 ;;
    --width) WIDTH="$2"; shift 2 ;;
    --height) HEIGHT="$2"; shift 2 ;;
    --fov) FOV="$2"; shift 2 ;;
    --refresh-viewpoints) REFRESH_VIEWPOINTS=1; shift ;;
    --skip-etlegacy) SKIP_ETLEGACY=1; shift ;;
    --no-build) NO_BUILD=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown option: $1 (try --help)" ;;
  esac
done

[[ -f "$VIEWPOINTS" ]] || die "viewpoints file not found: $VIEWPOINTS"
[[ -f "$ET_DIR/etmain/pak0.pk3" ]] || die "pak0.pk3 missing under $ET_DIR/etmain (set ETGOLD_ET_DIR)"
[[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]] || die "no display: GPU rendering requires DISPLAY or WAYLAND_DISPLAY"
if (( SKIP_ETLEGACY == 0 )); then
  [[ -x "$ETL" ]] || die "ET:Legacy binary not found at $ETL (set ETGOLD_ETL or pass --skip-etlegacy)"
fi
command -v python3 >/dev/null 2>&1 || die "python3 is required"

mkdir -p "$OUT/raw/etgold" "$OUT/raw/etlegacy" "$OUT/logs" "$OUT/web"
cd "$ROOT_DIR"

PROFILE_DIR=$([[ "$CARGO_PROFILE" == "--release" ]] && echo release || echo debug)
TARGET_DIR="${CARGO_TARGET_DIR:-$(cargo metadata --format-version 1 --no-deps 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])' 2>/dev/null || echo "$ROOT_DIR/target")}"
BIN_DIR="$TARGET_DIR/$PROFILE_DIR"
ETGOLD_BIN="$BIN_DIR/etgold-client"
AB_DIFF_BIN="$BIN_DIR/examples/ab_diff"

if (( NO_BUILD == 0 )); then
  echo "==> Building etgold-client and ab_diff ($PROFILE_DIR)"
  cargo build -q $CARGO_PROFILE -p etgold-client --bin etgold-client --example ab_diff
fi
[[ -x "$ETGOLD_BIN" ]] || die "etgold-client binary not found at $ETGOLD_BIN"
[[ -x "$AB_DIFF_BIN" ]] || die "ab_diff binary not found at $AB_DIFF_BIN"

BUILDER="$ROOT_DIR/scripts/gallery/build_gallery_assets.py"

# Optionally refresh `spectator` rows in viewpoints.tsv directly from the stock BSPs.
if (( REFRESH_VIEWPOINTS == 1 )); then
  echo "==> Extracting neutral spectator viewpoints from stock BSPs"
  SPECTATOR_MAPS="$(awk -F'\t' '!/^[[:space:]]*#/ && NF >= 9 && $5 == "spectator" { print $2 }' "$VIEWPOINTS" | awk '!seen[$0]++' | paste -sd, -)"
  if [[ -n "$SPECTATOR_MAPS" ]]; then
    EXTRACTED="$OUT/extracted_spectator.tsv"
    "$AB_DIFF_BIN" viewpoints --et-dir "$ET_DIR" --maps "$SPECTATOR_MAPS" --per-map 1 --neutral-spectator >"$EXTRACTED"
    python3 "$BUILDER" --viewpoints "$VIEWPOINTS" --refresh-from "$EXTRACTED"
  fi
fi

# Resolve selected viewpoints (deriving cam_look from pitch/yaw when `-`).
RESOLVED="$OUT/resolved_viewpoints.tsv"
python3 "$BUILDER" --viewpoints "$VIEWPOINTS" --only "$ONLY" --emit-resolved >"$RESOLVED"
[[ -s "$RESOLVED" ]] || die "no viewpoints matched"

# Isolated temporary homepaths so neither ~/.etgold nor ~/.etlegacy is ever touched.
TMP_ROOT="$(mktemp -d -t etgold-gallery-XXXXXX)"
cleanup() {
  if [[ -z "${ETGOLD_KEEP_HOMEPATH:-}" ]]; then
    rm -rf "$TMP_ROOT"
  fi
}
trap cleanup EXIT

FAILURES=0

# 1. Capture ETGold screenshots (fresh isolated homepath per viewpoint so cvars cannot leak).
echo "==> Capturing ETGold (--preset $PRESET, ${WIDTH}x${HEIGHT}, fov=${FOV})"
while IFS=$'\t' read -r shot_id map pos look _pitch _yaw; do
  [[ -z "$shot_id" ]] && continue
  run_home="$TMP_ROOT/etgold_$shot_id"
  mkdir -p "$run_home"
  png="$OUT/raw/etgold/${shot_id}.png"
  log="$OUT/logs/etgold_${shot_id}.log"
  rm -f "$png"

  echo "  -> etgold [$shot_id] map=$map pos=$pos"
  if ! timeout --signal=TERM --kill-after=10 "$TIMEOUT" "$ETGOLD_BIN" \
      --et-dir "$ET_DIR" \
      --map "$map" \
      --preset "$PRESET" \
      --width "$WIDTH" \
      --height "$HEIGHT" \
      --screenshot "$png" \
      --screenshot-frames "$ETGOLD_MIN_FRAMES" \
      --cam-pos "$pos" \
      --cam-look "$look" \
      +set fs_homepath "$run_home" \
      +set s_volume 0 \
      +set cg_draw2D 0 \
      +set cg_drawGun 0 \
      +set cg_drawCrosshair 0 \
      +set cg_drawFPS 0 \
      +set cg_fov "$FOV" \
      +set con_notifytime 0 \
      +set con_numNotifies 0 \
      >"$log" 2>&1 || [[ ! -s "$png" ]]; then
    echo "FAIL: ETGold capture failed for $shot_id (see $log)" >&2
    FAILURES=$((FAILURES + 1))
    continue
  fi
  if ! "$AB_DIFF_BIN" assert-not-blank "$png" --max-clear-frac 0.90 >>"$log" 2>&1; then
    echo "FAIL: ETGold screenshot looks blank for $shot_id (see $log)" >&2
    FAILURES=$((FAILURES + 1))
  fi
done <"$RESOLVED"

# 2. Capture stock ET:Legacy screenshots at identical camera pose and FOV.
if (( SKIP_ETLEGACY == 0 )); then
  echo "==> Capturing ET:Legacy (${WIDTH}x${HEIGHT}, fov=${FOV})"
  etl_home="$TMP_ROOT/etlegacy"
  mkdir -p "$etl_home/$MOD"

  for map in $(awk -F'\t' '{ print $2 }' "$RESOLVED" | awk '!seen[$0]++'); do
    cfg="$etl_home/$MOD/etgold_gallery_${map}.cfg"
    {
      echo "set r_fullscreen 0; set r_noborder 1; set r_mode -1; set r_customwidth $WIDTH; set r_customheight $HEIGHT"
      echo "set cg_fov $FOV; set cg_draw2D 0; set cg_drawGun 0; set cg_drawCrosshair 0; set cg_crosshairSize 0; set cg_drawFPS 0; set cg_lagometer 0"
      echo "set con_notifytime 0; set con_numNotifies 0; set com_maxfps 60; set s_volume 0; set r_gamma $ETL_GAMMA"
      awk -F'\t' -v map="$map" -v settle="$SETTLE_FRAMES" '
        $2 == map {
          split($3, p, ",");
          printf "setviewpos %s %s %s %s %s 0 1\n", p[1], p[2], p[3], $5, $6;
          printf "wait %d\n", settle;
          printf "screenshotJPEG gallery_%s\n", $1;
          printf "wait 30\n";
        }' "$RESOLVED"
      echo "quit"
    } >"$cfg"

    echo "  -> etl.x86_64 map=$map"
    log="$OUT/logs/etlegacy_${map}.log"
    timeout --signal=TERM --kill-after=10 300 \
      "$ETL" \
        +set fs_basepath "$ET_DIR" \
        +set fs_homepath "$etl_home" \
        +set fs_game "$MOD" \
        +set sv_pure 0 \
        +set g_gametype "$ETL_GAMETYPE" \
        +set r_intensity "$ETL_INTENSITY" \
        +set r_mapOverBrightBits "$ETL_MAP_OVERBRIGHT" \
        +set r_overBrightBits 0 \
        +devmap "$map" \
        +wait 400 \
        +exec "etgold_gallery_${map}.cfg" \
        >"$log" 2>&1 || echo "WARN: etl.x86_64 exited non-zero for $map (see $log)" >&2
  done

  while IFS= read -r -d '' shot; do
    base="$(basename "$shot" .jpg)"
    id="${base#gallery_}"
    cp "$shot" "$OUT/raw/etlegacy/${id}.jpg"
  done < <(find "$etl_home" -type f -name 'gallery_*.jpg' -print0)
fi

# 3. Convert to WebP (full + thumbnails), write gallery.json, and build review contact sheet.
echo "==> Building web-optimized gallery assets"
BUILD_ARGS=(
  --viewpoints "$VIEWPOINTS"
  --etgold-dir "$OUT/raw/etgold"
  --out-dir "$OUT/web"
  --preset "$PRESET"
  --full-width "$WIDTH"
  --full-height "$HEIGHT"
  --thumb-width "$THUMB_W"
  --quality "$WEBP_QUALITY"
  --review-sheet "$OUT/review_sheet.png"
)
if [[ -n "$ONLY" ]]; then
  BUILD_ARGS+=(--only "$ONLY")
fi
if (( SKIP_ETLEGACY == 0 )); then
  BUILD_ARGS+=(--etlegacy-dir "$OUT/raw/etlegacy")
fi
if ! python3 "$BUILDER" "${BUILD_ARGS[@]}"; then
  FAILURES=$((FAILURES + 1))
fi

# 4. Optionally sync web assets directly into a gh-pages checkout.
if [[ -n "$SITE_DIR" ]]; then
  DEST="$SITE_DIR/assets/gallery"
  echo "==> Syncing web assets into $DEST"
  mkdir -p "$DEST"
  if [[ -z "$ONLY" ]]; then
    # Clean stale gallery webp files when regenerating the full gallery.
    rm -f "$DEST"/*.webp
  fi
  cp "$OUT/web"/*.webp "$OUT/web/gallery.json" "$DEST/"
fi

if (( FAILURES > 0 )); then
  die "gallery capture completed with $FAILURES failure(s) (see $OUT/logs)"
fi

echo "PASS: Gallery assets ready in $OUT/web (review sheet: $OUT/review_sheet.png)"
