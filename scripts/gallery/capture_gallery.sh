#!/usr/bin/env bash
# Thin wrapper over `scripts/scene.sh` + `scenes/gallery/gallery.toml` (#46).
#
# Captures ETGold gallery stills via `scripts/scene.sh` (one deterministic launch per preset),
# optionally captures matching ET:Legacy (`etl.x86_64`) reference stills in an isolated temp
# homepath, converts them to WebP + `gallery.json` via `scripts/gallery/build_gallery_assets.py`,
# and optionally syncs into a `--site-dir` checkout.
#
# Usage: scripts/gallery/capture_gallery.sh [OPTIONS]
# Options:
#   --out DIR              Output directory (default: target/gallery)
#   --site-dir DIR         Copy finished *.webp and gallery.json to DIR/assets/gallery/
#   --viewpoints FILE      Viewpoints manifest TSV (default: scripts/gallery/viewpoints.tsv)
#   --only ID[,ID...]      Capture only listed viewpoint IDs (e.g. oasis,battery)
#   --preset NAME          ETGold preset: etgold | classic (default: etgold)
#   --presets LIST         Comma-separated presets (e.g. classic,etgold)
#   --compare-presets      Shorthand for --presets classic,etgold
#   --hd-pack PATH         Mount HD texture pack .pk3 (or dir) into isolated temp home
#   --pbr-dir PATH         Mount cosmetic PBR sidecar dir into isolated temp <home>/etgold_pbr
#   --visual-lab           Enable Visual Lab master switch (r_expEnabled 1)
#   --cvar KEY=VAL         Repeatable extra cvar passthrough (+set KEY VAL)
#   --width W / --height H Capture resolution (default: 1920x1080)
#   --fov DEG              Horizontal 4:3 FOV (default: 90)
#   --headless / --display Forward display mode to scripts/scene.sh
#   --skip-etlegacy        Skip ET:Legacy reference captures
#   --bin PATH             Forward prebuilt binary path to scripts/scene.sh
#   --debug / --release    Build profile for scripts/scene.sh (default: --release)
#   -h, --help             Show this help text
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
ET_DIR="${ETGOLD_ET_DIR:-$HOME/etlegacy}"
ETL="${ETGOLD_ETL:-$ET_DIR/etl.x86_64}"
MOD="${ETGOLD_GALLERY_MOD:-legacy}"
TIMEOUT="${ETGOLD_GALLERY_TIMEOUT:-600}"
WEBP_QUALITY="${ETGOLD_GALLERY_QUALITY:-86}"
THUMB_W="${ETGOLD_GALLERY_THUMB_W:-640}"
ETL_GAMMA="${ETGOLD_GALLERY_ETL_GAMMA:-1.3}"
ETL_INTENSITY="${ETGOLD_GALLERY_ETL_INTENSITY:-1}"
ETL_MAP_OVERBRIGHT="${ETGOLD_GALLERY_ETL_MAP_OVERBRIGHT:-2}"
ETL_GAMETYPE="${ETGOLD_GALLERY_ETL_GAMETYPE:-2}"
ETL_SETTLE="${ETGOLD_GALLERY_SETTLE:-150}"

OUT="$ROOT_DIR/target/gallery"
SITE_DIR=""
VIEWPOINTS="$ROOT_DIR/scripts/gallery/viewpoints.tsv"
ONLY=""
PRESET="etgold"
PRESETS_RAW=""
HD_PACK=""
PBR_DIR=""
VISUAL_LAB=0
EXTRA_CVARS=()
WIDTH="1920"
HEIGHT="1080"
FOV="90"
SKIP_ETLEGACY=0
PROFILE_FLAG="--release"
BIN_FLAG=()
DISPLAY_FLAG=()

die() { echo "ERROR: $*" >&2; exit 1; }
usage() { awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "$0"; }

while (($# > 0)); do
  case "$1" in
    --out) OUT="$2"; shift 2 ;;
    --site-dir) SITE_DIR="$2"; shift 2 ;;
    --viewpoints) VIEWPOINTS="$2"; shift 2 ;;
    --only) ONLY="$2"; shift 2 ;;
    --preset) PRESET="$2"; shift 2 ;;
    --presets) PRESETS_RAW="$2"; shift 2 ;;
    --compare-presets) PRESETS_RAW="classic,etgold"; shift ;;
    --hd-pack) HD_PACK="$2"; shift 2 ;;
    --pbr-dir) PBR_DIR="$2"; shift 2 ;;
    --visual-lab) VISUAL_LAB=1; shift ;;
    --cvar) [[ "$2" == *=* ]] || die "--cvar expects KEY=VAL"; EXTRA_CVARS+=("$2"); shift 2 ;;
    --width) WIDTH="$2"; shift 2 ;;
    --height) HEIGHT="$2"; shift 2 ;;
    --fov) FOV="$2"; shift 2 ;;
    --headless) DISPLAY_FLAG=(--headless); shift ;;
    --display) DISPLAY_FLAG=(--display); shift ;;
    --skip-etlegacy) SKIP_ETLEGACY=1; shift ;;
    --bin) BIN_FLAG=(--bin "$2"); PROFILE_FLAG=""; shift 2 ;;
    --debug) PROFILE_FLAG="--debug"; BIN_FLAG=(); shift ;;
    --release) PROFILE_FLAG="--release"; BIN_FLAG=(); shift ;;
    --offline|--no-build) shift ;; # accepted for backwards compatibility
    -h|--help) usage; exit 0 ;;
    *) die "unknown option: $1 (try --help)" ;;
  esac
done

[[ -f "$VIEWPOINTS" ]] || die "viewpoints file not found: $VIEWPOINTS"
command -v python3 >/dev/null 2>&1 || die "python3 is required"

PRESETS=()
if [[ -n "$PRESETS_RAW" ]]; then
  IFS=',' read -r -a PRESETS <<<"$PRESETS_RAW"
  PRESET="${PRESETS[${#PRESETS[@]}-1]}"
  for p in "${PRESETS[@]}"; do
    [[ "${p,,}" != "classic" && "${p,,}" != "competitive" ]] && { PRESET="$p"; break; }
  done
else
  PRESETS=("$PRESET")
fi

HAS_CLASSIC_COMPARE=0
if (( ${#PRESETS[@]} > 1 )); then
  for p in "${PRESETS[@]}"; do
    [[ "${p,,}" == "classic" || "${p,,}" == "competitive" ]] && HAS_CLASSIC_COMPARE=1
  done
fi

TMP_ROOT="$(mktemp -d -t etgold-gallery-XXXXXX)"
cleanup() {
  if [[ -z "${ETGOLD_KEEP_HOMEPATH:-}" ]]; then
    rm -rf "$TMP_ROOT"
  fi
}
trap cleanup EXIT

mkdir -p "$OUT/raw/etgold" "$OUT/raw/etlegacy" "$OUT/logs" "$OUT/web"
(( HAS_CLASSIC_COMPARE == 1 )) && mkdir -p "$OUT/raw/etgold_classic"

BUILDER="$ROOT_DIR/scripts/gallery/build_gallery_assets.py"
RESOLVED="$OUT/resolved_viewpoints.tsv"
python3 "$BUILDER" --viewpoints "$VIEWPOINTS" --only "$ONLY" --emit-resolved >"$RESOLVED"
[[ -s "$RESOLVED" ]] || die "no viewpoints matched"

# Use the checked-in gallery.toml directly when capturing the full stock manifest; otherwise
# synthesize a filtered temporary scene file from the resolved viewpoints.
SCENE_FILE="$ROOT_DIR/scenes/gallery/gallery.toml"
if [[ -n "$ONLY" || "$VIEWPOINTS" != "$ROOT_DIR/scripts/gallery/viewpoints.tsv" ]]; then
  SCENE_FILE="$TMP_ROOT/gallery_filtered.toml"
  python3 -I - "$RESOLVED" "$SCENE_FILE" "$WIDTH" "$HEIGHT" "$FOV" <<'PY'
import sys
from pathlib import Path

resolved, out_path = Path(sys.argv[1]), Path(sys.argv[2])
width, height, fov = int(sys.argv[3]), int(sys.argv[4]), float(sys.argv[5])
lines = [
    'preset = "etgold"',
    f"width = {width}",
    f"height = {height}",
    (
        "cvars = { cg_draw2D = 0, cg_drawGun = 0, cg_drawCrosshair = 0, cg_drawFPS = 0, "
        f"cg_specHelp = 0, cg_fov = {fov:g}, s_volume = 0, con_notifytime = 0, con_numNotifies = 0 }}"
    ),
    "",
    "[settle]",
    "frames = 60",
    "",
    "[time]",
    "fixed_step_ms = 16",
    "start_ms = 12000",
    "seed = 7",
    "",
]
for raw in resolved.read_text(encoding="utf-8").splitlines():
    if not raw.strip():
        continue
    shot_id, map_name, pos_s, look_s, _p, _y = raw.split("\t")
    px, py, pz = [float(v) for v in pos_s.split(",")]
    lx, ly, lz = [float(v) for v in look_s.split(",")]
    lines += [
        "[[shot]]",
        f'name = "{shot_id}"',
        f'map = "{map_name}"',
        f"pos = [{px}, {py}, {pz}]",
        f"look = [{lx}, {ly}, {lz}]",
        f"fov = {fov:g}",
        "",
    ]
out_path.write_text("\n".join(lines), encoding="utf-8")
PY
fi

# 1. Capture ETGold presets via scripts/scene.sh.
for p in "${PRESETS[@]}"; do
  p_lc="${p,,}"
  seed_home="$TMP_ROOT/seed_${p_lc}"
  mkdir -p "$seed_home"
  if [[ -n "$HD_PACK" && ( $HAS_CLASSIC_COMPARE -eq 0 || ( "$p_lc" != "classic" && "$p_lc" != "competitive" ) ) ]]; then
    pk3="$HD_PACK"
    [[ -d "$pk3" ]] && pk3="$(find "$pk3" -maxdepth 2 -type f -name '*.pk3' | head -n 1 || true)"
    [[ -f "$pk3" ]] || die "HD pack .pk3 not found: $HD_PACK"
    mkdir -p "$seed_home/etgold-packs/etgold-hd/installed"
    ln -s "$(cd "$(dirname "$pk3")" && pwd)/$(basename "$pk3")" \
      "$seed_home/etgold-packs/etgold-hd/installed/z_etgold_hd_v1.pk3"
    : >"$seed_home/etgold-packs/etgold-hd/enabled"
  fi
  if [[ -n "$PBR_DIR" ]]; then
    [[ -d "$PBR_DIR" ]] || die "--pbr-dir not found: $PBR_DIR"
    ln -s "$(cd "$PBR_DIR" && pwd)" "$seed_home/etgold_pbr"
  fi

  dest="$OUT/raw/etgold"
  if (( HAS_CLASSIC_COMPARE == 1 )) && [[ "$p_lc" == "classic" || "$p_lc" == "competitive" ]]; then
    dest="$OUT/raw/etgold_classic"
  fi

  SCENE_ARGS=("$SCENE_FILE" --out "$dest" --timeout "$TIMEOUT" --sheet)
  [[ -n "$PROFILE_FLAG" ]] && SCENE_ARGS+=("$PROFILE_FLAG")
  (( ${#BIN_FLAG[@]} > 0 )) && SCENE_ARGS+=("${BIN_FLAG[@]}")
  (( ${#DISPLAY_FLAG[@]} > 0 )) && SCENE_ARGS+=("${DISPLAY_FLAG[@]}")

  CLIENT_EXTRA=(--preset "$p" --width "$WIDTH" --height "$HEIGHT" +set cg_fov "$FOV")
  if (( VISUAL_LAB == 1 )) || [[ -n "$PBR_DIR" ]]; then
    CLIENT_EXTRA+=(+set r_expEnabled 1)
  fi
  [[ -n "$PBR_DIR" ]] && CLIENT_EXTRA+=(+set r_expPbrSidecars 1)
  for kv in "${EXTRA_CVARS[@]+"${EXTRA_CVARS[@]}"}"; do
    CLIENT_EXTRA+=(+set "${kv%%=*}" "${kv#*=}")
  done

  ETGOLD_SCENE_SEED_HOME="$seed_home" \
    "$ROOT_DIR/scripts/scene.sh" "${SCENE_ARGS[@]}" -- "${CLIENT_EXTRA[@]}"
done

# 2. Optional stock ET:Legacy reference stills using an isolated fs_homepath.
if (( SKIP_ETLEGACY == 0 )) && [[ -x "$ETL" ]]; then
  etl_home="$TMP_ROOT/etlegacy"
  mkdir -p "$etl_home/$MOD"
  for map in $(awk -F'\t' '{ print $2 }' "$RESOLVED" | awk '!seen[$0]++'); do
    cfg="$etl_home/$MOD/etgold_gallery_${map}.cfg"
    {
      echo "set r_fullscreen 0; set r_noborder 1; set r_mode -1; set r_customwidth $WIDTH; set r_customheight $HEIGHT"
      echo "set cg_fov $FOV; set cg_draw2D 0; set cg_drawGun 0; set cg_drawCrosshair 0; set cg_drawFPS 0"
      echo "set con_notifytime 0; set con_numNotifies 0; set com_maxfps 60; set s_volume 0; set r_gamma $ETL_GAMMA"
      awk -F'\t' -v map="$map" -v settle="$ETL_SETTLE" '
        $2 == map {
          split($3, p, ",");
          printf "setviewpos %s %s %s %s %s 0 1\n", p[1], p[2], p[3], $5, $6;
          printf "wait %d\n", settle;
          printf "screenshotJPEG gallery_%s\n", $1;
          printf "wait 30\n";
        }' "$RESOLVED"
      echo "quit"
    } >"$cfg"
    timeout --signal=TERM --kill-after=10 300 \
      "$ETL" +set fs_basepath "$ET_DIR" +set fs_homepath "$etl_home" +set fs_game "$MOD" \
        +set sv_pure 0 +set g_gametype "$ETL_GAMETYPE" \
        +set r_intensity "$ETL_INTENSITY" +set r_mapOverBrightBits "$ETL_MAP_OVERBRIGHT" \
        +set r_overBrightBits 0 +devmap "$map" +wait 400 +exec "etgold_gallery_${map}.cfg" \
        >"$OUT/logs/etlegacy_${map}.log" 2>&1 || echo "WARN: etl exited non-zero for $map" >&2
  done
  find "$etl_home" -type f -name 'gallery_*.jpg' -exec sh -c 'for f; do b=$(basename "$f" .jpg); cp "$f" "$0/${b#gallery_}.jpg"; done' "$OUT/raw/etlegacy" {} +
elif (( SKIP_ETLEGACY == 0 )); then
  echo "WARN: ET:Legacy binary not found at $ETL; building ETGold-only gallery" >&2
  SKIP_ETLEGACY=1
fi

# 3. Build WebP assets, gallery.json, and review sheet.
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
(( HAS_CLASSIC_COMPARE == 1 )) && BUILD_ARGS+=(--classic-dir "$OUT/raw/etgold_classic")
[[ -n "$ONLY" ]] && BUILD_ARGS+=(--only "$ONLY")
(( SKIP_ETLEGACY == 0 )) && BUILD_ARGS+=(--etlegacy-dir "$OUT/raw/etlegacy")
python3 "$BUILDER" "${BUILD_ARGS[@]}"

if [[ -n "$SITE_DIR" ]]; then
  DEST="$SITE_DIR/assets/gallery"
  mkdir -p "$DEST"
  [[ -z "$ONLY" ]] && rm -f "$DEST"/*.webp
  cp "$OUT/web"/*.webp "$OUT/web/gallery.json" "$DEST/"
  if [[ -f "$SITE_DIR/index.html" && -f "$ROOT_DIR/scripts/gallery/stamp_site_hashes.py" ]]; then
    python3 "$ROOT_DIR/scripts/gallery/stamp_site_hashes.py" "$SITE_DIR"
  fi
fi

echo "PASS: Gallery assets ready in $OUT/web (review sheet: $OUT/review_sheet.png)"
